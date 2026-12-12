use crate::{Runtime, host::string};
use std::collections::HashMap;
use v8::{Global, Local, PinScope, Value};

#[derive(Default)]
pub struct Vm {
    scripts: HashMap<u32, Global<v8::UnboundScript>>,
    next_id: u32,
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
        "run" => {
            let id = args.get(2).uint32_value(scope)?;
            let unbound = scope.get_slot::<Runtime>()?.vm.scripts.get(&id)?.clone();
            let unbound = Local::new(scope, unbound);
            let script = unbound.bind_to_current_context(scope);
            script.run(scope)
        }
        "runInNewContext" => {
            let id = args.get(2).uint32_value(scope)?;
            let sandbox = Local::<v8::Object>::try_from(args.get(3)).ok();
            let unbound = scope.get_slot::<Runtime>()?.vm.scripts.get(&id)?.clone();
            let new_ctx = v8::Context::new(scope, Default::default());
            let new_global = new_ctx.global(scope);
            if let Some(sandbox) = sandbox
                && let Some(keys) =
                    sandbox.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
            {
                for i in 0..keys.length() {
                    if let Some(key) = keys.get_index(scope, i)
                        && let Some(val) = sandbox.get(scope, key)
                    {
                        new_global.set(scope, key, val);
                    }
                }
            }
            let result = {
                let ctx_scope = &mut v8::ContextScope::new(scope, new_ctx);
                let unbound = Local::new(ctx_scope, unbound);
                let script = unbound.bind_to_current_context(ctx_scope);
                script.run(ctx_scope)
            };
            if let Some(sandbox) = sandbox
                && let Some(keys) =
                    new_global.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
            {
                for i in 0..keys.length() {
                    if let Some(key) = keys.get_index(scope, i)
                        && let Some(val) = new_global.get(scope, key)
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
