use crate::{Runtime, host::string, js_string};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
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

fn run_with_timeout<'s>(
    scope: &mut PinScope<'s, '_>,
    script: Local<'s, v8::Script>,
    timeout_ms: Option<u64>,
) -> Option<Local<'s, Value>> {
    let Some(ms) = timeout_ms else {
        return script.run(scope);
    };
    let handle = scope.thread_safe_handle();
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let timed_out = Arc::new(AtomicBool::new(false));
    let timed_out_bg = timed_out.clone();
    std::thread::spawn(move || {
        if matches!(
            done_rx.recv_timeout(Duration::from_millis(ms)),
            Err(RecvTimeoutError::Timeout)
        ) {
            timed_out_bg.store(true, Ordering::Release);
            handle.terminate_execution();
        }
    });
    let result = script.run(scope);
    let _ = done_tx.send(());
    if timed_out.load(Ordering::Acquire) {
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
        "run" => {
            let id = args.get(2).uint32_value(scope)?;
            let timeout_ms = parse_timeout(scope, args.get(3));
            let unbound = scope.get_slot::<Runtime>()?.vm.scripts.get(&id)?.clone();
            let unbound = Local::new(scope, unbound);
            let script = unbound.bind_to_current_context(scope);
            run_with_timeout(scope, script, timeout_ms)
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
                run_with_timeout(ctx_scope, script, timeout_ms)
            };
            if let Some(sandbox) = sandbox
                && let Some(keys) =
                    ctx_global.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
            {
                for i in 0..keys.length() {
                    if let Some(key) = keys.get_index(scope, i)
                        && let Some(val) = ctx_global.get(scope, key)
                    {
                        sandbox.set(scope, key, val);
                    }
                }
            }
            result
        }
        _ => Some(crate::throw_error(scope, "Unknown vm operation")),
    }
}
