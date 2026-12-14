use crate::{Runtime, host::string};
use std::{io::Read, sync::Arc};
use v8::{Global, Local, PinScope, Value};

type Finish<T> =
    for<'a> fn(&mut PinScope<'a, '_>, T) -> Option<Result<Local<'a, Value>, Local<'a, Value>>>;

type StdinRequests = std::sync::mpsc::Sender<tokio::sync::oneshot::Sender<Vec<u8>>>;

#[derive(Default)]
pub struct ProcessIo {
    #[cfg(unix)]
    signals: std::collections::HashMap<i32, Arc<tokio::sync::Mutex<tokio::signal::unix::Signal>>>,
    #[cfg(unix)]
    reset: std::collections::HashMap<i32, libc::sigaction>,
    stdin: Option<Arc<std::sync::Mutex<StdinRequests>>>,
    stdin_job: Option<usize>,
}

#[cfg(unix)]
fn stdin_can_ref() -> bool {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: fstat initializes the output on success.
    if unsafe { libc::fstat(0, stat.as_mut_ptr()) } != 0 {
        return false;
    }
    let kind = unsafe { stat.assume_init() }.st_mode & libc::S_IFMT;
    matches!(kind, libc::S_IFIFO | libc::S_IFSOCK)
        || std::io::IsTerminal::is_terminal(&std::io::stdin())
}

#[cfg(windows)]
fn stdin_can_ref() -> bool {
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileType(handle: std::os::windows::io::RawHandle) -> u32;
    }
    // SAFETY: GetFileType only queries the borrowed stdin handle.
    let pipe = unsafe { GetFileType(std::io::stdin().as_raw_handle()) } == 3;
    pipe || std::io::IsTerminal::is_terminal(&std::io::stdin())
}

#[cfg(unix)]
const KEEP_DISPOSITION: [i32; 4] = [libc::SIGCHLD, libc::SIGWINCH, libc::SIGURG, libc::SIGCONT];

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let op = string(scope, args.get(1))?;
    match op.as_str() {
        "stdinCanRef" => Some(v8::Boolean::new(scope, stdin_can_ref()).into()),
        #[cfg(unix)]
        "signalWatch" => {
            let signal = args.get(2).int32_value(scope)?;
            let runtime = scope.get_slot_mut::<Runtime>()?;
            if runtime.process_io.signals.contains_key(&signal) {
                if let Some(action) = runtime.process_io.reset.remove(&signal) {
                    // SAFETY: reinstalls the handler saved by `signalReset`.
                    unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) };
                }
                return Some(v8::undefined(scope).into());
            }
            let handle = runtime.io.handle();
            let _guard = handle.enter();
            let kind = tokio::signal::unix::SignalKind::from_raw(signal);
            match std::panic::catch_unwind(|| tokio::signal::unix::signal(kind)) {
                Ok(Ok(stream)) => {
                    runtime
                        .process_io
                        .signals
                        .insert(signal, Arc::new(tokio::sync::Mutex::new(stream)));
                    Some(v8::undefined(scope).into())
                }
                _ => {
                    let error = crate::host::coded_error(
                        scope,
                        "uv_signal_start EINVAL",
                        &[("code", "EINVAL"), ("syscall", "uv_signal_start")],
                    )?;
                    scope.throw_exception(error);
                    None
                }
            }
        }
        #[cfg(unix)]
        "signalWait" => {
            let signal = args.get(2).int32_value(scope)?;
            let stream = scope
                .get_slot::<Runtime>()?
                .process_io
                .signals
                .get(&signal)
                .cloned()?;
            let resolver = v8::PromiseResolver::new(scope)?;
            let promise = resolver.get_promise(scope);
            let global = Global::new(scope, resolver);
            let finish: Finish<()> = |scope, ()| Some(Ok(v8::undefined(scope).into()));
            scope.get_slot_mut::<Runtime>()?.io.submit_with_ref(
                global,
                false,
                async move {
                    stream.lock().await.recv().await;
                },
                finish,
            );
            Some(promise.into())
        }
        #[cfg(unix)]
        "signalReset" => {
            let signal = args.get(2).int32_value(scope)?;
            let runtime = scope.get_slot_mut::<Runtime>()?;
            if !KEEP_DISPOSITION.contains(&signal)
                && runtime.process_io.signals.contains_key(&signal)
                && !runtime.process_io.reset.contains_key(&signal)
            {
                // SAFETY: zeroed sigaction with SIG_DFL is a valid default disposition.
                unsafe {
                    let mut default: libc::sigaction = std::mem::zeroed();
                    default.sa_sigaction = libc::SIG_DFL;
                    let mut previous: libc::sigaction = std::mem::zeroed();
                    if libc::sigaction(signal, &default, &mut previous) == 0 {
                        runtime.process_io.reset.insert(signal, previous);
                    }
                }
            }
            Some(v8::undefined(scope).into())
        }
        #[cfg(unix)]
        "signalDefault" => {
            let signal = args.get(2).int32_value(scope)?;
            if !KEEP_DISPOSITION.contains(&signal) {
                // SAFETY: restoring the default disposition and re-raising terminates the process.
                unsafe {
                    libc::signal(signal, libc::SIG_DFL);
                    libc::raise(signal);
                }
            }
            Some(v8::undefined(scope).into())
        }
        "stdinRead" => {
            let runtime = scope.get_slot_mut::<Runtime>()?;
            let reader = runtime
                .process_io
                .stdin
                .get_or_insert_with(|| {
                    let (sender, requests) =
                        std::sync::mpsc::channel::<tokio::sync::oneshot::Sender<Vec<u8>>>();
                    std::thread::spawn(move || {
                        let mut stdin = std::io::stdin();
                        let mut buffer = vec![0; 65536];
                        for reply in requests {
                            let count = loop {
                                match stdin.read(&mut buffer) {
                                    Err(error)
                                        if error.kind() == std::io::ErrorKind::Interrupted => {}
                                    result => break result.unwrap_or(0),
                                }
                            };
                            let _ = reply.send(buffer[..count].to_vec());
                            if count == 0 {
                                break;
                            }
                        }
                    });
                    Arc::new(std::sync::Mutex::new(sender))
                })
                .clone();
            let (reply, chunk) = tokio::sync::oneshot::channel();
            if reader.lock().unwrap().send(reply).is_err() {
                return Some(v8::null(scope).into());
            }
            let resolver = v8::PromiseResolver::new(scope)?;
            let promise = resolver.get_promise(scope);
            let global = Global::new(scope, resolver);
            let finish: Finish<Vec<u8>> =
                |scope, bytes| Some(Ok(crate::host::byte_array(scope, bytes)?));
            let refed = args.get(2).is_true();
            let runtime = scope.get_slot_mut::<Runtime>()?;
            let id = runtime.io.submit_with_ref(
                global,
                refed,
                async move { chunk.await.unwrap_or_default() },
                finish,
            );
            runtime.process_io.stdin_job = Some(id);
            Some(promise.into())
        }
        "stdinRef" => {
            let refed = args.get(2).is_true();
            let runtime = scope.get_slot_mut::<Runtime>()?;
            if let Some(id) = runtime.process_io.stdin_job {
                runtime.io.set_ref(id, refed);
            }
            Some(v8::undefined(scope).into())
        }
        _ => Some(crate::throw_error(scope, "Unknown process I/O operation")),
    }
}
