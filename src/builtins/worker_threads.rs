use crate::{Runtime, host::string, js_string};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
};
use v8::{Global, Local, PinScope, Value};

static NEXT_THREAD_ID: AtomicU32 = AtomicU32::new(1);

type Chunks = tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>;

fn eval_as_module(exec_argv: &[String]) -> bool {
    let mut input_type = None;
    let mut args = exec_argv.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "--input-type" => input_type = args.next(),
            "-e"
            | "--eval"
            | "-pe"
            | "-r"
            | "--require"
            | "--env-file"
            | "--env-file-if-exists"
            | "--title"
            | "--redirect-warnings"
            | "--max-old-space-size"
            | "--max-semi-space-size" => {
                args.next();
            }
            _ => {
                if let Some(value) = arg.strip_prefix("--input-type=") {
                    input_type = Some(value);
                }
            }
        }
    }
    input_type == Some("module")
}

pub struct WorkerControl {
    terminated: AtomicBool,
    handle: Mutex<Option<v8::IsolateHandle>>,
    stdout: Mutex<Option<tokio::sync::mpsc::UnboundedSender<Vec<u8>>>>,
    preserve_symlinks: Option<bool>,
}

impl WorkerControl {
    fn new(preserve_symlinks: Option<bool>) -> Self {
        Self {
            terminated: AtomicBool::new(false),
            handle: Mutex::new(None),
            stdout: Mutex::new(None),
            preserve_symlinks,
        }
    }

    pub fn write_stdout(&self, bytes: &[u8]) -> bool {
        self.stdout
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|sender| sender.send(bytes.to_vec()).is_ok())
    }

    pub fn set_handle(&self, handle: v8::IsolateHandle) {
        let mut slot = self.handle.lock().unwrap();
        if self.terminated.load(Ordering::Acquire) {
            handle.terminate_execution();
        }
        *slot = Some(handle);
    }

    pub fn is_terminated(&self) -> bool {
        self.terminated.load(Ordering::Acquire)
    }

    pub fn terminate(&self) {
        self.terminated.store(true, Ordering::Release);
        if let Some(handle) = self.handle.lock().unwrap().as_ref() {
            handle.terminate_execution();
        }
    }
}

#[derive(Default)]
pub struct Workers {
    controls: Arc<Mutex<HashMap<u32, Arc<WorkerControl>>>>,
    stdout: HashMap<u32, Arc<tokio::sync::Mutex<Chunks>>>,
}

impl Drop for Workers {
    fn drop(&mut self) {
        let controls: Vec<_> = self.controls.lock().unwrap().values().cloned().collect();
        for control in controls {
            control.terminate();
        }
    }
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let op = string(scope, args.get(1))?;
    match op.as_str() {
        "isMainThread" => {
            let is_main = scope.get_slot::<Runtime>()?.is_main_thread;
            Some(v8::Boolean::new(scope, is_main).into())
        }
        "threadId" => {
            let id = scope.get_slot::<Runtime>()?.thread_id;
            Some(v8::Integer::new_from_unsigned(scope, id).into())
        }
        "preserveSymlinks" => {
            let preserve = scope
                .get_slot::<Runtime>()?
                .worker_control
                .as_ref()
                .and_then(|control| control.preserve_symlinks);
            Some(match preserve {
                Some(preserve) => v8::Boolean::new(scope, preserve).into(),
                None => v8::undefined(scope).into(),
            })
        }
        "start" => {
            let source = string(scope, args.get(2))?;
            let is_eval = args.get(3).is_true();
            let explicit_exec_argv = match v8::Local::<v8::Array>::try_from(args.get(4)) {
                Ok(array) => {
                    let mut flags = Vec::new();
                    for index in 0..array.length() {
                        let item = array.get_index(scope, index)?;
                        let flag = string(scope, item)?;
                        if flag != "--" {
                            flags.push(flag);
                        }
                    }
                    Some(flags)
                }
                Err(_) => None,
            };
            let capture_stdout = args.get(5).is_true();
            let preserve_symlinks = args.get(6);
            let preserve_symlinks = preserve_symlinks
                .is_boolean()
                .then(|| preserve_symlinks.is_true());
            let thread_id = NEXT_THREAD_ID.fetch_add(1, Ordering::Relaxed);
            let (abort_on_uncaught, expose_internals, exec_argv, controls) = {
                let runtime = scope.get_slot::<Runtime>()?;
                (
                    runtime.abort_on_uncaught_exception,
                    runtime.expose_internals,
                    explicit_exec_argv.unwrap_or_else(|| runtime.exec_argv.clone()),
                    runtime.workers.controls.clone(),
                )
            };
            let exec_path = std::env::current_exe()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();

            let (argv, eval_code) = if is_eval {
                let eval = if eval_as_module(&exec_argv) {
                    crate::Eval::Module(source)
                } else {
                    crate::Eval::CommonJs(source)
                };
                (vec![exec_path], Some(eval))
            } else {
                let path = std::path::absolute(&source)
                    .and_then(|p| crate::canonical_path(&p))
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or(source);
                (vec![exec_path, path], None)
            };

            let control = Arc::new(WorkerControl::new(preserve_symlinks));
            if capture_stdout {
                let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
                *control.stdout.lock().unwrap() = Some(sender);
                scope
                    .get_slot_mut::<Runtime>()?
                    .workers
                    .stdout
                    .insert(thread_id, Arc::new(tokio::sync::Mutex::new(receiver)));
            }
            controls.lock().unwrap().insert(thread_id, control.clone());

            let resolver = v8::PromiseResolver::new(scope)?;
            let promise = resolver.get_promise(scope);
            let global = Global::new(scope, resolver);

            scope.get_slot_mut::<Runtime>()?.io.submit(
                global,
                async move {
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    let worker_control = control.clone();
                    std::thread::spawn(move || {
                        let stdout_control = worker_control.clone();
                        let result = crate::run_isolate(
                            argv,
                            eval_code,
                            abort_on_uncaught,
                            expose_internals,
                            exec_argv,
                            false,
                            thread_id,
                            Some(worker_control),
                        );
                        stdout_control.stdout.lock().unwrap().take();
                        let _ = tx.send(result);
                    });
                    let result = rx
                        .await
                        .unwrap_or((1, Some("Worker thread panicked".into())));
                    controls.lock().unwrap().remove(&thread_id);
                    result
                },
                |scope, (code, error)| {
                    let code_val: Local<Value> = v8::Integer::new(scope, i32::from(code)).into();
                    let err_val: Local<Value> = match error {
                        Some(msg) => js_string(scope, &msg),
                        None => v8::null(scope).into(),
                    };
                    Some(Ok(v8::Array::new_with_elements(
                        scope,
                        &[code_val, err_val],
                    )
                    .into()))
                },
            );

            let id_val: Local<Value> = v8::Integer::new_from_unsigned(scope, thread_id).into();
            Some(v8::Array::new_with_elements(scope, &[id_val, promise.into()]).into())
        }
        "stdoutRead" => {
            let thread_id = args.get(2).uint32_value(scope)?;
            let runtime = scope.get_slot::<Runtime>()?;
            let Some(receiver) = runtime.workers.stdout.get(&thread_id).cloned() else {
                return Some(v8::null(scope).into());
            };
            let resolver = v8::PromiseResolver::new(scope)?;
            let promise = resolver.get_promise(scope);
            let global = Global::new(scope, resolver);
            scope.get_slot_mut::<Runtime>()?.io.submit(
                global,
                async move { (thread_id, receiver.lock().await.recv().await) },
                |scope, (thread_id, chunk)| match chunk {
                    Some(bytes) => Some(Ok(crate::host::byte_array(scope, bytes)?)),
                    None => {
                        scope
                            .get_slot_mut::<Runtime>()?
                            .workers
                            .stdout
                            .remove(&thread_id);
                        Some(Ok(v8::null(scope).into()))
                    }
                },
            );
            Some(promise.into())
        }
        "terminate" => {
            let thread_id = args.get(2).uint32_value(scope)?;
            if let Some(control) = scope
                .get_slot::<Runtime>()?
                .workers
                .controls
                .lock()
                .unwrap()
                .get(&thread_id)
                .cloned()
            {
                control.terminate();
            }
            Some(v8::undefined(scope).into())
        }
        _ => Some(crate::throw_error(
            scope,
            "Unknown worker_threads operation",
        )),
    }
}
