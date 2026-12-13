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

pub struct WorkerControl {
    terminated: AtomicBool,
    handle: Mutex<Option<v8::IsolateHandle>>,
    pub(crate) env: Vec<(String, String)>,
}

impl WorkerControl {
    fn new(env: Vec<(String, String)>) -> Self {
        Self {
            terminated: AtomicBool::new(false),
            handle: Mutex::new(None),
            env,
        }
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
        "start" => {
            let source = string(scope, args.get(2))?;
            let is_eval = args.get(3).is_true();
            let provided_exec_argv = if let Ok(array) = Local::<v8::Array>::try_from(args.get(4)) {
                let mut flags = Vec::new();
                for index in 0..array.length() {
                    let flag = array.get_index(scope, index)?;
                    flags.push(string(scope, flag)?);
                }
                Some(flags)
            } else {
                None
            };
            let mut env = Vec::new();
            let entries = Local::<v8::Array>::try_from(args.get(5)).ok()?;
            for index in 0..entries.length() {
                let entry = entries.get_index(scope, index)?;
                let entry = Local::<v8::Array>::try_from(entry).ok()?;
                let key = entry.get_index(scope, 0)?;
                let value = entry.get_index(scope, 1)?;
                env.push((string(scope, key)?, string(scope, value)?));
            }
            let thread_id = NEXT_THREAD_ID.fetch_add(1, Ordering::Relaxed);
            let (abort_on_uncaught, expose_internals, exec_argv, controls) = {
                let runtime = scope.get_slot::<Runtime>()?;
                (
                    runtime.abort_on_uncaught_exception,
                    runtime.expose_internals,
                    provided_exec_argv.unwrap_or_else(|| runtime.exec_argv.clone()),
                    runtime.workers.controls.clone(),
                )
            };
            let exec_path = std::env::current_exe()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();

            let (argv, eval_code) = if is_eval {
                (vec![exec_path], Some(source))
            } else {
                let path = std::path::absolute(&source)
                    .and_then(|p| crate::canonical_path(&p))
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or(source);
                (vec![exec_path, path], None)
            };

            let control = Arc::new(WorkerControl::new(env));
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
