use std::{
    io::{self, Read, Write},
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
    thread,
    time::{Duration, Instant},
};

pub struct Process {
    child: Child,
    stdout: Option<Receiver<Vec<u8>>>,
    stderr: Option<Receiver<Vec<u8>>>,
    stdin: Option<Sender<Vec<u8>>>,
}

pub struct Update {
    pub status: Option<ExitStatus>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub done: bool,
}

pub enum StdioConfig {
    Pipe,
    Inherit,
    Ignore,
    File(std::fs::File),
}

pub struct Options {
    pub file: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub env: Vec<(String, String)>,
    pub stdio: [StdioConfig; 3],
    pub argv0: Option<String>,
    #[cfg(windows)]
    pub cmd_shell: bool,
}

fn reader(mut pipe: impl Read + Send + 'static) -> Receiver<Vec<u8>> {
    let (send, receive) = mpsc::sync_channel(8);
    thread::spawn(move || {
        let mut chunk = [0; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    if send.send(chunk[..n].to_vec()).is_err() {
                        break;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    });
    receive
}

fn drain(pipe: &mut Option<Receiver<Vec<u8>>>) -> Vec<u8> {
    let mut data = Vec::new();
    if let Some(receive) = pipe {
        for _ in 0..8 {
            match receive.try_recv() {
                Ok(chunk) => data.extend(chunk),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    *pipe = None;
                    break;
                }
            }
        }
    }
    data
}

impl Process {
    pub fn start(options: Options) -> io::Result<Self> {
        let mut command = Command::new(&options.file);
        #[cfg(windows)]
        if options.cmd_shell {
            use std::os::windows::process::CommandExt;
            let (expression, flags) = options.args.split_last().unwrap();
            command.args(flags).raw_arg(format!("\"{expression}\""));
        } else {
            command.args(&options.args);
        }
        #[cfg(not(windows))]
        command.args(&options.args);
        command.env_clear().envs(options.env.iter().cloned());
        if let Some(cwd) = &options.cwd {
            command.current_dir(cwd);
        }
        if let Some(argv0) = &options.argv0 {
            #[cfg(unix)]
            std::os::unix::process::CommandExt::arg0(&mut command, argv0);
            #[cfg(not(unix))]
            let _ = argv0;
        }
        let [stdin, stdout, stderr] = options.stdio.map(|mode| match mode {
            StdioConfig::Pipe => Stdio::piped(),
            StdioConfig::Inherit => Stdio::inherit(),
            StdioConfig::Ignore => Stdio::null(),
            StdioConfig::File(file) => Stdio::from(file),
        });
        let mut child = command.stdin(stdin).stdout(stdout).stderr(stderr).spawn()?;
        let stdout = child.stdout.take().map(reader);
        let stderr = child.stderr.take().map(reader);
        let stdin = child.stdin.take().map(|mut pipe| {
            let (send, receive) = mpsc::channel::<Vec<u8>>();
            thread::spawn(move || {
                for data in receive {
                    if pipe.write_all(&data).is_err() {
                        break;
                    }
                }
            });
            send
        });
        Ok(Self {
            child,
            stdout,
            stderr,
            stdin,
        })
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn write(&mut self, data: Vec<u8>, end: bool) -> bool {
        let written = self
            .stdin
            .as_ref()
            .is_some_and(|stdin| data.is_empty() || stdin.send(data).is_ok());
        if end {
            self.stdin = None;
        }
        written
    }

    pub fn kill(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None)) && self.child.kill().is_ok()
    }

    pub fn signal(&mut self, signal: i32) -> bool {
        #[cfg(unix)]
        {
            matches!(self.child.try_wait(), Ok(None))
                // SAFETY: only signal our own unreaped child.
                && unsafe { libc::kill(self.child.id() as i32, signal) == 0 }
        }
        #[cfg(not(unix))]
        {
            match signal {
                0 => matches!(self.child.try_wait(), Ok(None)),
                1 | 2 | 9 | 15 => self.kill(),
                _ => false,
            }
        }
    }

    pub fn discard_output(&mut self) {
        self.stdout = None;
        self.stderr = None;
    }

    pub fn poll(&mut self, read_stdout: bool, read_stderr: bool) -> io::Result<Update> {
        let status = self.child.try_wait()?;
        let stdout = if read_stdout {
            drain(&mut self.stdout)
        } else {
            Vec::new()
        };
        let stderr = if read_stderr {
            drain(&mut self.stderr)
        } else {
            Vec::new()
        };
        Ok(Update {
            status,
            stdout,
            stderr,
            done: status.is_some() && self.stdout.is_none() && self.stderr.is_none(),
        })
    }

    pub fn collect(
        &mut self,
        input: Vec<u8>,
        timeout: u64,
        max_buffer: usize,
    ) -> io::Result<(Update, Option<&'static str>)> {
        self.write(input, true);
        let start = Instant::now();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        loop {
            let update = self.poll(true, true)?;
            let overflow = [&mut stdout, &mut stderr]
                .into_iter()
                .zip([&update.stdout, &update.stderr])
                .fold(false, |overflow, (buffer, data)| {
                    let count = data.len().min(max_buffer - buffer.len());
                    buffer.extend_from_slice(&data[..count]);
                    overflow || count < data.len()
                });
            let error = if overflow {
                Some("ENOBUFS")
            } else if !update.done
                && timeout != 0
                && start.elapsed() >= Duration::from_millis(timeout)
            {
                Some("ETIMEDOUT")
            } else {
                None
            };
            if error.is_some() || update.done {
                let status = if error.is_some() {
                    self.kill();
                    Some(self.child.wait()?)
                } else {
                    update.status
                };
                return Ok((
                    Update {
                        status,
                        stdout,
                        stderr,
                        done: true,
                    },
                    error,
                ));
            }
            thread::sleep(Duration::from_millis(1));
        }
    }
}

pub fn signal(status: ExitStatus) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        let number = status.signal()?;
        Some(match number {
            libc::SIGHUP => "SIGHUP".into(),
            libc::SIGINT => "SIGINT".into(),
            libc::SIGQUIT => "SIGQUIT".into(),
            libc::SIGILL => "SIGILL".into(),
            libc::SIGTRAP => "SIGTRAP".into(),
            libc::SIGABRT => "SIGABRT".into(),
            libc::SIGBUS => "SIGBUS".into(),
            libc::SIGFPE => "SIGFPE".into(),
            libc::SIGKILL => "SIGKILL".into(),
            libc::SIGSEGV => "SIGSEGV".into(),
            libc::SIGPIPE => "SIGPIPE".into(),
            libc::SIGALRM => "SIGALRM".into(),
            libc::SIGTERM => "SIGTERM".into(),
            _ => number.to_string(),
        })
    }
    #[cfg(not(unix))]
    {
        let _ = status;
        None
    }
}
