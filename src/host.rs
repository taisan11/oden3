use crate::{Runtime, js_string, origin, subprocess, throw_error};
use std::{
    fs,
    io::{self, Write},
    path::Path,
    sync::mpsc,
    time::Duration,
};
use v8::{Global, Local, PinScope, Value};

enum FileOp {
    Read(String),
    Write(String, Vec<u8>),
}

type FileResult = Result<Option<Vec<u8>>, (String, io::Error)>;

impl FileOp {
    fn run(self) -> FileResult {
        match self {
            Self::Read(path) => fs::read(&path).map(Some).map_err(|err| (path, err)),
            Self::Write(path, bytes) => fs::write(&path, bytes)
                .map(|()| None)
                .map_err(|err| (path, err)),
        }
    }
}

pub struct Completion(Global<v8::PromiseResolver>, FileResult);
type Task = (usize, FileOp);
type Worker = (mpsc::Sender<Task>, mpsc::Receiver<(usize, FileResult)>);

#[derive(Default)]
pub struct AsyncIo {
    worker: Option<Worker>,
    promises: std::collections::HashMap<usize, Global<v8::PromiseResolver>>,
    next_id: usize,
}

impl AsyncIo {
    fn submit(&mut self, resolver: Global<v8::PromiseResolver>, op: FileOp) -> io::Result<()> {
        if self.worker.is_none() {
            let (send, tasks) = mpsc::channel::<Task>();
            let (results, receive) = mpsc::channel();
            std::thread::Builder::new()
                .name("oden3-fs".into())
                .spawn(move || {
                    for (id, op) in tasks {
                        if results.send((id, op.run())).is_err() {
                            break;
                        }
                    }
                })?;
            self.worker = Some((send, receive));
        }
        let id = self.next_id;
        self.next_id += 1;
        self.worker
            .as_ref()
            .unwrap()
            .0
            .send((id, op))
            .map_err(io::Error::other)?;
        self.promises.insert(id, resolver);
        Ok(())
    }

    pub fn is_pending(&self) -> bool {
        !self.promises.is_empty()
    }

    pub fn ready(&mut self) -> Option<Completion> {
        let (id, result) = self.worker.as_ref()?.1.try_recv().ok()?;
        self.promises
            .remove(&id)
            .map(|resolver| Completion(resolver, result))
    }

    pub fn wait(&mut self, timeout: Option<Duration>) -> Option<Completion> {
        let receiver = &self.worker.as_ref()?.1;
        let (id, result) = match timeout {
            Some(duration) => receiver.recv_timeout(duration).ok()?,
            None => receiver.recv().ok()?,
        };
        self.promises
            .remove(&id)
            .map(|resolver| Completion(resolver, result))
    }
}

pub fn complete(
    scope: &mut PinScope<'_, '_>,
    Completion(resolver, result): Completion,
) -> Option<()> {
    let resolver = Local::new(scope, resolver);
    match result {
        Ok(bytes) => {
            let value = result_value(scope, bytes)?;
            resolver.resolve(scope, value)
        }
        Err((path, error)) => {
            let error = file_error(scope, &path, error);
            resolver.reject(scope, error)
        }
    }?;
    Some(())
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut returned: v8::ReturnValue<'_, Value>,
) {
    if let Some(value) = invoke(scope, &args) {
        returned.set(value);
    }
}

fn invoke<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let op = string(scope, args.get(0))?;
    let value = args.get(1);
    let result = match op.as_str() {
        "buffer" => return crate::builtins::buffer::dispatch(scope, args),
        "path" => return crate::builtins::path::dispatch(scope, args),
        "querystring" => return crate::builtins::querystring::dispatch(scope, args),
        "resolveModule" => return crate::builtins::resolver::dispatch(scope, args),
        "timer" => return crate::builtins::timers::dispatch(scope, args),
        "url" => return crate::builtins::url::dispatch(scope, args),
        "util" => return crate::builtins::util::dispatch(scope, args),
        "uptime" => {
            let elapsed = scope.get_slot::<Runtime>()?.start.elapsed();
            v8::Number::new(scope, elapsed.as_secs_f64()).into()
        }
        "hrtime" => {
            let elapsed = scope.get_slot::<Runtime>()?.start.elapsed();
            let mut seconds = elapsed.as_secs() as f64;
            let mut nanos = f64::from(elapsed.subsec_nanos());
            if let Ok(time) = Local::<v8::Object>::try_from(value) {
                seconds -= time.get_index(scope, 0)?.number_value(scope)?;
                nanos -= time.get_index(scope, 1)?.number_value(scope)?;
                if nanos < 0.0 {
                    seconds -= 1.0;
                    nanos += 1_000_000_000.0;
                }
            }
            let parts = [seconds, nanos].map(|part| v8::Number::new(scope, part).into());
            v8::Array::new_with_elements(scope, &parts).into()
        }
        "clockNs" => {
            let elapsed = scope.get_slot::<Runtime>()?.start.elapsed().as_nanos();
            v8::BigInt::new_from_u64(scope, elapsed as u64).into()
        }
        "fsRequestCount" => {
            let count = scope.get_slot::<Runtime>()?.io.promises.len();
            v8::Integer::new_from_unsigned(scope, count as u32).into()
        }
        "exit" => std::process::exit(value.int32_value(scope)?.rem_euclid(256)),
        "pid" => v8::Integer::new_from_unsigned(scope, std::process::id()).into(),
        "ppid" => {
            let status = fs::read_to_string("/proc/self/status").ok();
            match status
                .as_deref()
                .and_then(|status| status.lines().find_map(|line| line.strip_prefix("PPid:")))
                .and_then(|pid| pid.trim().parse::<u32>().ok())
            {
                Some(pid) => v8::Integer::new_from_unsigned(scope, pid).into(),
                None => v8::undefined(scope).into(),
            }
        }
        "argv0" => js_string(scope, &std::env::args_os().next()?.to_string_lossy()),
        "childShell" => {
            let mut command = crate::builtins::code_units(scope, value.try_into().ok()?);
            let argv = Local::<v8::Array>::try_from(args.get(2)).ok()?;
            for i in 0..argv.length() {
                command.push(u16::from(b' '));
                let arg = argv.get_index(scope, i)?;
                if !arg.is_undefined() {
                    let arg = arg.to_string(scope)?;
                    command.extend(crate::builtins::code_units(scope, arg));
                }
            }
            let prefix: &[_] = if args.get(4).is_true() {
                &["/d", "/s", "/c"]
            } else {
                &["-c"]
            };
            let mut argv: Vec<_> = prefix.iter().map(|arg| js_string(scope, arg)).collect();
            argv.push(crate::builtins::js_units(scope, &command)?);
            let argv = v8::Array::new_with_elements(scope, &argv).into();
            v8::Array::new_with_elements(scope, &[args.get(3), argv]).into()
        }
        "childStart" | "childSync" => {
            let options = child_options(scope, value)?;
            let mut child = match subprocess::Process::start(&options) {
                Ok(child) => child,
                Err(err) => {
                    let error = file_error(scope, &options.file, err);
                    return Some(scope.throw_exception(error));
                }
            };
            let pid = child.pid();
            if op == "childStart" {
                let runtime = scope.get_slot_mut::<Runtime>()?;
                let id = runtime.next_child_id;
                runtime.next_child_id = id.wrapping_add(1);
                runtime.children.insert(id, child);
                let fields =
                    [id, pid].map(|value| v8::Integer::new_from_unsigned(scope, value).into());
                v8::Array::new_with_elements(scope, &fields).into()
            } else {
                let input = bytes(scope, args.get(2))?;
                let timeout = args.get(3).number_value(scope)? as u64;
                let max_buffer = args.get(4).number_value(scope)? as usize;
                match child.collect(input, timeout, max_buffer) {
                    Ok((update, error)) => child_update(scope, update, Some(pid), error)?,
                    Err(err) => {
                        let error = file_error(scope, &options.file, err);
                        scope.throw_exception(error)
                    }
                }
            }
        }
        "childKill" | "childWrite" | "childPoll" => {
            let id = value.uint32_value(scope)?;
            if op == "childKill" {
                let discard = args.get(2).is_true();
                let child = scope.get_slot_mut::<Runtime>()?.children.get_mut(&id)?;
                let killed = child.kill();
                if discard {
                    child.discard_output();
                }
                v8::Boolean::new(scope, killed).into()
            } else if op == "childWrite" {
                let data = bytes(scope, args.get(2))?;
                let end = args.get(3).is_true();
                let child = scope.get_slot_mut::<Runtime>()?.children.get_mut(&id)?;
                let written = child.write(data, end);
                v8::Boolean::new(scope, written).into()
            } else {
                let runtime = scope.get_slot_mut::<Runtime>()?;
                let update = runtime.children.get_mut(&id)?.poll();
                if !matches!(&update, Ok(update) if !update.done) {
                    runtime.children.remove(&id);
                }
                match update {
                    Ok(update) => child_update(scope, update, None, None)?,
                    Err(error) => throw_error(scope, &error.to_string()),
                }
            }
        }
        "cwd" => match std::env::current_dir() {
            Ok(path) => js_string(scope, &path.to_string_lossy()),
            Err(err) => throw_error(scope, &err.to_string()),
        },
        "platform" => js_string(
            scope,
            match std::env::consts::OS {
                "macos" => "darwin",
                "windows" => "win32",
                other => other,
            },
        ),
        "osType" => js_string(
            scope,
            match std::env::consts::OS {
                "linux" => "Linux",
                "macos" => "Darwin",
                "windows" => "Windows_NT",
                other => other,
            },
        ),
        "osEol" => js_string(scope, if cfg!(windows) { "\r\n" } else { "\n" }),
        "arch" => js_string(
            scope,
            match std::env::consts::ARCH {
                "x86_64" => "x64",
                "aarch64" => "arm64",
                "x86" => "ia32",
                other => other,
            },
        ),
        "hostname" => {
            let hostname = fs::read_to_string("/proc/sys/kernel/hostname")
                .or_else(|_| std::env::var("HOSTNAME"))
                .unwrap_or_default();
            js_string(scope, hostname.trim_end())
        }
        "home" => js_string(scope, &std::env::var("HOME").unwrap_or_default()),
        "tmpdir" => js_string(scope, &std::env::temp_dir().to_string_lossy()),
        "parallelism" => {
            let count = std::thread::available_parallelism().map_or(1, usize::from);
            v8::Number::new(scope, count as f64).into()
        }
        "env" => {
            let entries: Vec<_> = std::env::vars_os()
                .map(|(key, value)| {
                    let key = js_string(scope, &key.to_string_lossy());
                    let value = js_string(scope, &value.to_string_lossy());
                    v8::Array::new_with_elements(scope, &[key, value]).into()
                })
                .collect();
            v8::Array::new_with_elements(scope, &entries).into()
        }
        "stdout" | "stderr" => {
            let bytes = bytes(scope, value)?;
            let result = if op == "stdout" {
                let mut output = io::stdout().lock();
                output.write_all(&bytes).and_then(|()| output.flush())
            } else {
                let mut output = io::stderr().lock();
                output.write_all(&bytes).and_then(|()| output.flush())
            };
            match result {
                Ok(()) => v8::Boolean::new(scope, true).into(),
                Err(error) => throw_error(scope, &error.to_string()),
            }
        }
        "decode" => {
            let data = bytes(scope, value)?;
            js_string(scope, &String::from_utf8_lossy(&data))
        }
        "compile" => {
            let filename = string(scope, value)?;
            let code = args.get(2).to_string(scope)?;
            compile_commonjs(scope, &filename, code)?
        }
        "kind" => {
            let path = string(scope, value)?;
            let kind = fs::metadata(path).map_or(0, |meta| {
                if meta.is_file() {
                    1
                } else if meta.is_dir() {
                    2
                } else {
                    0
                }
            });
            v8::Integer::new(scope, kind).into()
        }
        "exists" => {
            let path = string(scope, value)?;
            v8::Boolean::new(scope, Path::new(&path).exists()).into()
        }
        "read" | "write" | "readAsync" | "writeAsync" | "mkdir" | "readdir" | "stat" => {
            let path = string(scope, value)?;
            if matches!(op.as_str(), "readAsync" | "writeAsync") {
                let file_op = if op == "readAsync" {
                    FileOp::Read(path.clone())
                } else {
                    FileOp::Write(path.clone(), bytes(scope, args.get(2))?)
                };
                let resolver = v8::PromiseResolver::new(scope)?;
                let global = Global::new(scope, resolver);
                if let Err(error) = scope.get_slot_mut::<Runtime>()?.io.submit(global, file_op) {
                    let error = file_error(scope, &path, error);
                    resolver.reject(scope, error)?;
                }
                return Some(resolver.get_promise(scope).into());
            }
            let result = match op.as_str() {
                "read" => fs::read(&path).map(|bytes| byte_array(scope, bytes)),
                "write" => fs::write(&path, bytes(scope, args.get(2))?).map(|()| None),
                "mkdir" => {
                    let recursive = args.get(2).is_true();
                    let first = if recursive {
                        first_missing_dir(&path)
                    } else {
                        None
                    };
                    let result = if recursive {
                        fs::create_dir_all(&path)
                    } else {
                        fs::create_dir(&path)
                    };
                    result.map(|()| first.map(|first| js_string(scope, &first)))
                }
                "readdir" => fs::read_dir(&path)
                    .and_then(|entries| {
                        entries
                            .map(|entry| entry.map(|entry| entry.file_name()))
                            .collect::<io::Result<Vec<_>>>()
                    })
                    .map(|mut names| {
                        names.sort_unstable();
                        let names: Vec<_> = names
                            .iter()
                            .map(|name| js_string(scope, &name.to_string_lossy()))
                            .collect();
                        Some(v8::Array::new_with_elements(scope, &names).into())
                    }),
                "stat" => fs::metadata(&path).map(|metadata| {
                    let fields = [
                        v8::Number::new(scope, metadata.len() as f64).into(),
                        v8::Boolean::new(scope, metadata.is_file()).into(),
                        v8::Boolean::new(scope, metadata.is_dir()).into(),
                        v8::Number::new(scope, modified_ms(&metadata)).into(),
                    ];
                    Some(v8::Array::new_with_elements(scope, &fields).into())
                }),
                _ => unreachable!(),
            };
            match result {
                Ok(value) => value.unwrap_or_else(|| v8::undefined(scope).into()),
                Err(error) => {
                    let error = file_error(scope, &path, error);
                    scope.throw_exception(error)
                }
            }
        }
        _ => throw_error(scope, "Unknown host operation"),
    };
    Some(result)
}

fn child_options(scope: &mut PinScope<'_, '_>, value: Local<Value>) -> Option<subprocess::Options> {
    let array = Local::<v8::Array>::try_from(value).ok()?;
    let file = array.get_index(scope, 0)?;
    let file = string(scope, file)?;
    let args = Local::<v8::Array>::try_from(array.get_index(scope, 1)?).ok()?;
    let args = (0..args.length())
        .map(|i| {
            let value = args.get_index(scope, i)?;
            string(scope, value)
        })
        .collect::<Option<Vec<_>>>()?;
    let cwd = array.get_index(scope, 2)?;
    let cwd = if cwd.is_null() {
        None
    } else {
        Some(string(scope, cwd)?)
    };
    let env = Local::<v8::Array>::try_from(array.get_index(scope, 3)?).ok()?;
    let env = (0..env.length())
        .map(|i| {
            let pair = Local::<v8::Array>::try_from(env.get_index(scope, i)?).ok()?;
            let key = pair.get_index(scope, 0)?;
            let value = pair.get_index(scope, 1)?;
            Some((string(scope, key)?, string(scope, value)?))
        })
        .collect::<Option<Vec<_>>>()?;
    let stdio = Local::<v8::Array>::try_from(array.get_index(scope, 4)?).ok()?;
    let stdio = [0, 1, 2].map(|i| {
        let value = stdio.get_index(scope, i)?;
        string(scope, value)
    });
    let [Some(stdin), Some(stdout), Some(stderr)] = stdio else {
        return None;
    };
    let argv0 = array.get_index(scope, 5)?;
    let argv0 = if argv0.is_null() {
        None
    } else {
        Some(string(scope, argv0)?)
    };
    Some(subprocess::Options {
        file,
        args,
        cwd,
        env,
        stdio: [stdin, stdout, stderr],
        argv0,
    })
}

fn child_update<'s>(
    scope: &mut PinScope<'s, '_>,
    update: subprocess::Update,
    pid: Option<u32>,
    error: Option<&str>,
) -> Option<Local<'s, Value>> {
    let status = update.status.and_then(|status| status.code());
    let signal = update.status.and_then(subprocess::signal);
    let status = match status {
        Some(status) => v8::Integer::new(scope, status).into(),
        None => v8::null(scope).into(),
    };
    let signal = match signal {
        Some(signal) => js_string(scope, &signal),
        None => v8::null(scope).into(),
    };
    let stdout = byte_array(scope, update.stdout)?;
    let stderr = byte_array(scope, update.stderr)?;
    let done = v8::Boolean::new(scope, update.done).into();
    let value = if let Some(pid) = pid {
        let pid = v8::Integer::new_from_unsigned(scope, pid).into();
        let error = match error {
            Some(error) => js_string(scope, error),
            None => v8::null(scope).into(),
        };
        v8::Array::new_with_elements(scope, &[pid, status, signal, stdout, stderr, done, error])
    } else {
        v8::Array::new_with_elements(scope, &[status, signal, stdout, stderr, done])
    };
    Some(value.into())
}

fn compile_commonjs<'s>(
    scope: &mut PinScope<'s, '_>,
    filename: &str,
    code: Local<'s, v8::String>,
) -> Option<Local<'s, Value>> {
    v8::tc_scope!(let scope, scope);
    let origin = origin(scope, filename, false)?;
    let mut source = v8::script_compiler::Source::new(code, Some(&origin));
    let params = ["exports", "require", "module", "__filename", "__dirname"]
        .map(|name| v8::String::new(scope, name).unwrap());
    if let Some(function) = v8::script_compiler::compile_function(
        scope,
        &mut source,
        &params,
        &[],
        v8::script_compiler::CompileOptions::NoCompileOptions,
        v8::script_compiler::NoCacheReason::NoReason,
    ) {
        return Some(function.into());
    }
    if let (Some(message), Some(stack), Some(error)) = (
        scope.message(),
        scope.stack_trace(),
        scope
            .exception()
            .and_then(|error| Local::<v8::Object>::try_from(error).ok()),
    ) {
        let line = message.get_line_number(scope).unwrap_or(1);
        let column = message.get_start_column() + 1;
        let stack = stack.to_rust_string_lossy(scope);
        let stack = js_string(scope, &format!("{filename}:{line}:{column}\n{stack}"));
        let key = js_string(scope, "stack");
        error.set(scope, key, stack);
    }
    scope.rethrow();
    None
}

fn string(scope: &mut PinScope<'_, '_>, value: Local<Value>) -> Option<String> {
    Some(value.to_string(scope)?.to_rust_string_lossy(scope))
}

fn bytes(scope: &mut PinScope<'_, '_>, value: Local<Value>) -> Option<Vec<u8>> {
    if let Ok(view) = Local::<v8::Uint8Array>::try_from(value) {
        let mut bytes = vec![0; view.byte_length()];
        view.copy_contents(&mut bytes);
        Some(bytes)
    } else {
        Some(string(scope, value)?.into_bytes())
    }
}

pub(crate) fn byte_array<'s>(
    scope: &mut PinScope<'s, '_>,
    bytes: Vec<u8>,
) -> Option<Local<'s, Value>> {
    let len = bytes.len();
    let store = v8::ArrayBuffer::new_backing_store_from_vec(bytes).make_shared();
    let buffer = v8::ArrayBuffer::with_backing_store(scope, &store);
    Some(v8::Uint8Array::new(scope, buffer, 0, len)?.into())
}

fn result_value<'s>(
    scope: &mut PinScope<'s, '_>,
    bytes: Option<Vec<u8>>,
) -> Option<Local<'s, Value>> {
    match bytes {
        Some(bytes) => byte_array(scope, bytes),
        None => Some(v8::undefined(scope).into()),
    }
}

pub(crate) fn file_error<'s>(
    scope: &mut PinScope<'s, '_>,
    path: &str,
    error: io::Error,
) -> Local<'s, Value> {
    let code = match error.kind() {
        io::ErrorKind::NotFound => "ENOENT",
        io::ErrorKind::PermissionDenied => "EACCES",
        io::ErrorKind::AlreadyExists => "EEXIST",
        io::ErrorKind::InvalidInput => "EINVAL",
        io::ErrorKind::IsADirectory => "EISDIR",
        io::ErrorKind::NotADirectory => "ENOTDIR",
        io::ErrorKind::DirectoryNotEmpty => "ENOTEMPTY",
        _ => "EIO",
    };
    let message = format!("{code}: {error}, '{path}'");
    let message = v8::String::new(scope, &message).unwrap_or_else(|| v8::String::empty(scope));
    let error = v8::Exception::error(scope, message);
    if let Ok(object) = Local::<v8::Object>::try_from(error) {
        let code_key = js_string(scope, "code");
        let code = js_string(scope, code);
        object.create_data_property(scope, code_key.try_into().unwrap(), code);
        let path_key = js_string(scope, "path");
        let path = js_string(scope, path);
        object.create_data_property(scope, path_key.try_into().unwrap(), path);
    }
    error
}

fn first_missing_dir(path: &str) -> Option<String> {
    Path::new(path)
        .ancestors()
        .take_while(|parent| !parent.as_os_str().is_empty() && !parent.exists())
        .last()
        .map(|parent| parent.to_string_lossy().into_owned())
}

fn modified_ms(metadata: &fs::Metadata) -> f64 {
    metadata.modified().map_or(f64::NAN, |time| {
        match time.duration_since(std::time::UNIX_EPOCH) {
            Ok(duration) => duration.as_secs_f64() * 1000.0,
            Err(error) => -error.duration().as_secs_f64() * 1000.0,
        }
    })
}
