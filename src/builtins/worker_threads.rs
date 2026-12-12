use crate::{Runtime, host::string, js_string};
use std::sync::atomic::{AtomicU32, Ordering};
use v8::{Global, Local, PinScope, Value};

static NEXT_THREAD_ID: AtomicU32 = AtomicU32::new(1);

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
            let thread_id = NEXT_THREAD_ID.fetch_add(1, Ordering::Relaxed);
            let runtime = scope.get_slot::<Runtime>()?;
            let abort_on_uncaught = runtime.abort_on_uncaught_exception;
            let expose_internals = runtime.expose_internals;
            let exec_argv = runtime.exec_argv.clone();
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

            let resolver = v8::PromiseResolver::new(scope)?;
            let promise = resolver.get_promise(scope);
            let global = Global::new(scope, resolver);

            scope.get_slot_mut::<Runtime>()?.io.submit(
                global,
                async move {
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    std::thread::spawn(move || {
                        let result = crate::run_isolate(
                            argv,
                            eval_code,
                            abort_on_uncaught,
                            expose_internals,
                            exec_argv,
                            false,
                            thread_id,
                        );
                        let _ = tx.send(result);
                    });
                    rx.await
                        .unwrap_or((1, Some("Worker thread panicked".into())))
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
        _ => Some(crate::throw_error(
            scope,
            "Unknown worker_threads operation",
        )),
    }
}
