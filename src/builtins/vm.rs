use crate::{Runtime, host::string, js_string};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        mpsc::{self, RecvTimeoutError},
    },
    time::Duration,
};
use v8::{Global, Local, PinScope, Value};

#[derive(Default)]
pub struct Vm {
    scripts: HashMap<u32, Global<v8::UnboundScript>>,
    contexts: HashMap<u32, Global<v8::Context>>,
    next_id: u32,
    next_ctx_id: u32,
}

fn parse_timeout<'s>(scope: &mut PinScope<'s, '_>, val: Local<'s, Value>) -> Option<u64> {
    if val.is_undefined() || val.is_null() {
        return None;
    }
    let ms = val.number_value(scope)?;
    if ms.is_finite() && ms > 0.0 {
        Some(ms as u64)
    } else {
        None
    }
}

fn run_with_timeout<'s, F>(
    scope: &mut PinScope<'s, '_>,
    timeout_ms: Option<u64>,
    f: F,
) -> Option<Local<'s, Value>>
where
    F: FnOnce(&mut PinScope<'s, '_>) -> Option<Local<'s, Value>>,
{
    let Some(ms) = timeout_ms else {
        return f(scope);
    };
    let handle = scope.thread_safe_handle();
    let (done_tx, done_rx) = mpsc::channel::<()>();
    // (finished, timed_out) guarded by a mutex so terminate_execution() can never fire after return.
    let state = Arc::new(Mutex::new((false, false)));
    let state_bg = state.clone();
    std::thread::spawn(move || {
        if matches!(
            done_rx.recv_timeout(Duration::from_millis(ms)),
            Err(RecvTimeoutError::Timeout)
        ) {
            let mut guard = state_bg.lock().unwrap();
            if !guard.0 {
                guard.1 = true;
                handle.terminate_execution();
            }
        }
    });
    let result = f(scope);
    let timed_out = {
        let mut guard = state.lock().unwrap();
        guard.0 = true;
        guard.1
    };
    let _ = done_tx.send(());
    if timed_out {
        scope.cancel_terminate_execution();
        let msg = v8::String::new(scope, &format!("Script execution timed out after {ms}ms"))?;
        let err = v8::Exception::error(scope, msg);
        if let Ok(obj) = Local::<v8::Object>::try_from(err) {
            let code_key = js_string(scope, "code");
            let code_val = js_string(scope, "ERR_SCRIPT_EXECUTION_TIMEOUT");
            obj.set(scope, code_key, code_val);
        }
        scope.throw_exception(err);
        return None;
    }
    result
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let op = string(scope, args.get(1))?;
    match op.as_str() {
        "compile" => {
            let code = args.get(2).to_string(scope)?;
            let filename = if args.get(3).is_string() {
                string(scope, args.get(3))?
            } else {
                "evalmachine.<anonymous>".into()
            };
            let line_offset = args.get(4).int32_value(scope).unwrap_or(0);
            let column_offset = args.get(5).int32_value(scope).unwrap_or(0);
            let name = v8::String::new(scope, &filename)?;
            let origin = v8::ScriptOrigin::new(
                scope,
                name.into(),
                line_offset,
                column_offset,
                false,
                0,
                None,
                false,
                false,
                false,
                None,
            );
            let script = v8::Script::compile(scope, code, Some(&origin))?;
            let unbound = script.get_unbound_script(scope);
            let global = Global::new(scope, unbound);
            let vm = &mut scope.get_slot_mut::<Runtime>()?.vm;
            let id = vm.next_id;
            vm.next_id = id.wrapping_add(1);
            vm.scripts.insert(id, global);
            Some(v8::Integer::new_from_unsigned(scope, id).into())
        }
        "createContext" => {
            let new_ctx = v8::Context::new(scope, Default::default());
            let token = scope.get_current_context().get_security_token(scope);
            new_ctx.set_security_token(token);
            let global_ctx = Global::new(scope, new_ctx);
            let vm = &mut scope.get_slot_mut::<Runtime>()?.vm;
            let ctx_id = vm.next_ctx_id;
            vm.next_ctx_id = ctx_id.wrapping_add(1);
            vm.contexts.insert(ctx_id, global_ctx);
            Some(v8::Integer::new_from_unsigned(scope, ctx_id).into())
        }
        "destroyContext" => {
            let ctx_id = args.get(2).uint32_value(scope)?;
            scope.get_slot_mut::<Runtime>()?.vm.contexts.remove(&ctx_id);
            Some(v8::undefined(scope).into())
        }
        "run" => {
            let id = args.get(2).uint32_value(scope)?;
            let timeout_ms = parse_timeout(scope, args.get(3));
            let unbound = scope.get_slot::<Runtime>()?.vm.scripts.get(&id)?.clone();
            run_with_timeout(scope, timeout_ms, |scope| {
                let unbound = Local::new(scope, unbound);
                let script = unbound.bind_to_current_context(scope);
                script.run(scope)
            })
        }
        "runInContext" => {
            let id = args.get(2).uint32_value(scope)?;
            let ctx_id = args.get(3).uint32_value(scope)?;
            let sandbox = Local::<v8::Object>::try_from(args.get(4)).ok();
            let timeout_ms = parse_timeout(scope, args.get(5));
            let (unbound, global_ctx) = {
                let vm = &scope.get_slot::<Runtime>()?.vm;
                (
                    vm.scripts.get(&id)?.clone(),
                    vm.contexts.get(&ctx_id)?.clone(),
                )
            };
            let ctx = Local::new(scope, global_ctx);
            let ctx_global = ctx.global(scope);
            run_with_timeout(scope, timeout_ms, |scope| {
                if let Some(sandbox) = sandbox
                    && let Some(keys) =
                        sandbox.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
                {
                    for i in 0..keys.length() {
                        if let Some(key) = keys.get_index(scope, i)
                            && let Some(val) = sandbox.get(scope, key)
                        {
                            ctx_global.set(scope, key, val);
                        }
                    }
                }
                let result = {
                    let ctx_scope = &mut v8::ContextScope::new(scope, ctx);
                    let unbound = Local::new(ctx_scope, unbound);
                    let script = unbound.bind_to_current_context(ctx_scope);
                    script.run(ctx_scope)
                };
                if result.is_some()
                    && let Some(sandbox) = sandbox
                    && let Some(keys) = ctx_global
                        .get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
                {
                    for i in 0..keys.length() {
                        if let Some(key) = keys.get_index(scope, i) {
                            let Some(val) = ctx_global.get(scope, key) else {
                                return None;
                            };
                            sandbox.set(scope, key, val);
                        }
                    }
                }
                result
            })
        }
        _ => Some(crate::throw_error(scope, "Unknown vm operation")),
    }
}
