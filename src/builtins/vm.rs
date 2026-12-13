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
        let err = crate::host::coded_error(
            scope,
            &format!("Script execution timed out after {ms}ms"),
            &[("code", "ERR_SCRIPT_EXECUTION_TIMEOUT")],
        )?;
        scope.throw_exception(err);
        return None;
    }
    result
}

fn copy_own_properties<'s>(
    scope: &mut PinScope<'s, '_>,
    from: Local<'s, v8::Object>,
    to: Local<'s, v8::Object>,
) {
    let Some(keys) = from.get_own_property_names(scope, v8::GetPropertyNamesArgs::default()) else {
        return;
    };
    let get_name: Local<v8::Name> = v8::String::new(scope, "get").unwrap().into();
    let set_name: Local<v8::Name> = v8::String::new(scope, "set").unwrap().into();
    let get_key: Local<Value> = get_name.into();
    let set_key: Local<Value> = set_name.into();
    let value_key = js_string(scope, "value");
    let writable_key = js_string(scope, "writable");
    let enumerable_key = js_string(scope, "enumerable");
    let configurable_key = js_string(scope, "configurable");
    for i in 0..keys.length() {
        let Some(key) = keys.get_index(scope, i) else {
            continue;
        };
        let Some(name) = Local::<v8::Name>::try_from(key)
            .ok()
            .or_else(|| key.to_string(scope).map(Into::into))
        else {
            continue;
        };
        v8::tc_scope!(let tc, scope);
        let Some(desc_val) = from.get_own_property_descriptor(tc, name) else {
            continue;
        };
        let Ok(desc_obj) = Local::<v8::Object>::try_from(desc_val) else {
            continue;
        };
        let has_get = desc_obj.has_own_property(tc, get_name).unwrap_or(false);
        let has_set = desc_obj.has_own_property(tc, set_name).unwrap_or(false);
        let mut prop = if has_get || has_set {
            let getter = desc_obj
                .get(tc, get_key)
                .unwrap_or_else(|| v8::undefined(tc).into());
            let setter = desc_obj
                .get(tc, set_key)
                .unwrap_or_else(|| v8::undefined(tc).into());
            v8::PropertyDescriptor::new_from_get_set(getter, setter)
        } else {
            let value = desc_obj
                .get(tc, value_key)
                .unwrap_or_else(|| v8::undefined(tc).into());
            let writable = desc_obj
                .get(tc, writable_key)
                .map(|v| v.boolean_value(tc))
                .unwrap_or(true);
            v8::PropertyDescriptor::new_from_value_writable(value, writable)
        };
        if let Some(enumerable) = desc_obj.get(tc, enumerable_key) {
            prop.set_enumerable(enumerable.boolean_value(tc));
        }
        if let Some(configurable) = desc_obj.get(tc, configurable_key) {
            prop.set_configurable(configurable.boolean_value(tc));
        }
        let _ = to.define_property(tc, name, &prop);
    }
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
            let install_wasm = Local::<v8::Function>::try_from(args.get(2)).ok()?;
            let new_ctx = v8::Context::new(scope, Default::default());
            let token = scope.get_current_context().get_security_token(scope);
            new_ctx.set_security_token(token);
            let key = js_string(scope, "WebAssembly");
            let wasm = new_ctx.global(scope).get(scope, key)?;
            let undefined = v8::undefined(scope).into();
            install_wasm.call(scope, undefined, &[wasm])?;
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
            if let Some(sandbox) = sandbox {
                copy_own_properties(scope, sandbox, ctx_global);
            }
            let (result, exception) = {
                v8::tc_scope!(let tc, scope);
                let res = run_with_timeout(tc, timeout_ms, |scope| {
                    let ctx_scope = &mut v8::ContextScope::new(scope, ctx);
                    let unbound = Local::new(ctx_scope, unbound);
                    let script = unbound.bind_to_current_context(ctx_scope);
                    script.run(ctx_scope)
                });
                let exc = tc.exception();
                (res, exc)
            };
            if let Some(sandbox) = sandbox {
                copy_own_properties(scope, ctx_global, sandbox);
            }
            if let Some(exc) = exception {
                scope.throw_exception(exc);
                return None;
            }
            result
        }
        _ => Some(crate::throw_error(scope, "Unknown vm operation")),
    }
}
