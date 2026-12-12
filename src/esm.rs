use crate::{Runtime, js_string, origin, throw_error};
use std::{collections::HashMap, fs, path::Path};
use url::Url;
use v8::{Global, Local, PinScope, Value};

#[derive(Default)]
pub struct Modules {
    bridge: Option<Global<v8::Function>>,
    entry: Option<String>,
    cache: HashMap<String, Global<v8::Module>>,
    builtin_exports: HashMap<String, Vec<String>>,
}

pub fn install(scope: &mut PinScope<'_, '_>, bridge: Local<v8::Function>) {
    let bridge = Global::new(scope, bridge);
    scope.get_slot_mut::<Runtime>().unwrap().modules.bridge = Some(bridge);
}

pub fn run_entry<'s>(
    scope: &mut PinScope<'s, '_>,
    filename: &str,
) -> Option<Local<'s, v8::Promise>> {
    scope.get_slot_mut::<Runtime>()?.modules.entry = Some(filename.into());
    let module = load(scope, filename)?;
    evaluate(scope, module)
}

pub fn is_module(scope: &mut PinScope<'_, '_>, name: &str) -> Option<bool> {
    Some(bridge(scope, "isModule", name, None)?.is_true())
}

fn bridge<'s>(
    scope: &mut PinScope<'s, '_>,
    op: &str,
    arg: &str,
    referrer: Option<&str>,
) -> Option<Local<'s, Value>> {
    let hook = Local::new(scope, scope.get_slot::<Runtime>()?.modules.bridge.as_ref()?);
    let nil = v8::undefined(scope).into();
    let op = js_string(scope, op);
    let arg = js_string(scope, arg);
    let from = referrer.map_or(nil, |from| js_string(scope, from));
    hook.call(scope, nil, &[op, arg, from])
}

fn resolve<'s>(
    scope: &mut PinScope<'s, '_>,
    specifier: Local<'s, Value>,
    referrer: &str,
    attributes: bool,
) -> Option<Local<'s, v8::Module>> {
    if attributes {
        throw_error(scope, "Import attributes are not supported");
        return None;
    }
    let specifier = specifier.to_rust_string_lossy(scope);
    let name =
        bridge(scope, "resolveImport", &specifier, Some(referrer))?.to_rust_string_lossy(scope);
    if name.ends_with(".json") {
        throw_error(
            scope,
            "JSON modules are not supported by import; use CommonJS require",
        );
        return None;
    }
    load(scope, &name)
}

fn load<'s>(scope: &mut PinScope<'s, '_>, name: &str) -> Option<Local<'s, v8::Module>> {
    if let Some(module) = scope.get_slot::<Runtime>()?.modules.cache.get(name) {
        return Some(Local::new(scope, module));
    }

    let module = if !name.starts_with("node:") && is_module(scope, name)? {
        let code = match fs::read(name) {
            Ok(bytes) => bytes,
            Err(error) => {
                throw_error(scope, &format!("Could not read {name}: {error}"));
                return None;
            }
        };
        let text = String::from_utf8_lossy(&code);
        let text = text.trim_start_matches('\u{feff}');
        let code = v8::String::new(scope, text)?;
        let origin = origin(scope, name, true)?;
        let mut source = v8::script_compiler::Source::new(code, Some(&origin));
        v8::script_compiler::compile_module(scope, &mut source)?
    } else {
        let mut export_names = vec![v8::String::new(scope, "default")?];
        if let Some(builtin) = name.strip_prefix("node:") {
            let keys =
                Local::<v8::Array>::try_from(bridge(scope, "builtinExports", builtin, None)?)
                    .ok()?;
            let mut names = Vec::new();
            for i in 0..keys.length() {
                let key = Local::<v8::String>::try_from(keys.get_index(scope, i)?).ok()?;
                if key.to_rust_string_lossy(scope) != "default" {
                    names.push(key.to_rust_string_lossy(scope));
                    export_names.push(key);
                }
            }
            scope
                .get_slot_mut::<Runtime>()?
                .modules
                .builtin_exports
                .insert(name.into(), names);
        }
        let module_name = v8::String::new(scope, name)?;
        v8::Module::create_synthetic_module(scope, module_name, &export_names, evaluate_synthetic)
    };
    let global = Global::new(scope, module);
    scope
        .get_slot_mut::<Runtime>()?
        .modules
        .cache
        .insert(name.into(), global);
    Some(module)
}

fn module_name(scope: &PinScope<'_, '_>, module: Local<v8::Module>) -> Option<String> {
    scope
        .get_slot::<Runtime>()?
        .modules
        .cache
        .iter()
        .find(|(_, handle)| module == **handle)
        .map(|(name, _)| name.clone())
}

pub extern "C" fn initialize_import_meta<'s>(
    context: Local<'s, v8::Context>,
    module: Local<'s, v8::Module>,
    meta: Local<'s, v8::Object>,
) {
    v8::callback_scope!(unsafe scope, context);
    if let Some(filename) = module_name(scope, module) {
        populate_import_meta(scope, meta, &filename);
    }
}

fn populate_import_meta<'s>(
    scope: &mut PinScope<'s, '_>,
    meta: Local<'s, v8::Object>,
    filename: &str,
) -> Option<()> {
    let url = Url::from_file_path(filename).ok()?;
    let dirname = Path::new(filename).parent()?.to_string_lossy();
    let is_main = scope.get_slot::<Runtime>()?.modules.entry.as_deref() == Some(filename);
    let filename = js_string(scope, filename);
    let url = js_string(scope, url.as_str());
    let dirname = js_string(scope, &dirname);
    let main = v8::Boolean::new(scope, is_main).into();
    let resolve = v8::Function::builder(resolve_import_meta)
        .data(filename)
        .length(1)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)?;
    resolve.set_name(v8::String::new(scope, "resolve")?);
    for (key, value) in [
        ("url", url),
        ("resolve", resolve.into()),
        ("filename", filename),
        ("dirname", dirname),
        ("main", main),
    ] {
        let key = v8::String::new(scope, key)?;
        meta.create_data_property(scope, key.into(), value)?;
    }
    Some(())
}

fn resolve_import_meta<'s>(
    scope: &mut PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut result: v8::ReturnValue<'_, Value>,
) {
    let Some(specifier) = args.get(0).to_string(scope) else {
        return;
    };
    let specifier = specifier.to_rust_string_lossy(scope);
    if let Ok(url) = Url::parse(&specifier) {
        result.set(js_string(scope, url.as_str()));
        return;
    }
    let filename = args.data().to_rust_string_lossy(scope);
    if specifier.starts_with('/') || specifier.starts_with("./") || specifier.starts_with("../") {
        if let Some(url) = Url::from_file_path(&filename)
            .ok()
            .and_then(|base| base.join(&specifier).ok())
        {
            result.set(js_string(scope, url.as_str()));
        } else {
            let message = v8::String::new(scope, "Invalid module specifier URL").unwrap();
            let error = v8::Exception::type_error(scope, message);
            scope.throw_exception(error);
        }
        return;
    }
    if let Some(name) = bridge(scope, "resolveImportMeta", &specifier, Some(&filename)) {
        let name = name.to_rust_string_lossy(scope);
        if name.starts_with("node:") {
            result.set(js_string(scope, &name));
        } else if let Ok(url) = Url::from_file_path(&name) {
            result.set(js_string(scope, url.as_str()));
        }
    }
}

fn resolve_static<'s>(
    context: Local<'s, v8::Context>,
    specifier: Local<'s, v8::String>,
    attributes: Local<'s, v8::FixedArray>,
    referrer: Local<'s, v8::Module>,
) -> Option<Local<'s, v8::Module>> {
    v8::callback_scope!(unsafe scope, context);
    let filename = module_name(scope, referrer)?;
    resolve(scope, specifier.into(), &filename, attributes.length() != 0)
}

fn evaluate_synthetic<'s>(
    context: Local<'s, v8::Context>,
    module: Local<'s, v8::Module>,
) -> Option<Local<'s, Value>> {
    v8::callback_scope!(unsafe scope, context);
    let name = module_name(scope, module)?;
    let value = if let Some(builtin) = name.strip_prefix("node:") {
        let value = bridge(scope, "importBuiltin", builtin, None)?;
        let object = Local::<v8::Object>::try_from(value).ok()?;
        let keys = scope
            .get_slot::<Runtime>()?
            .modules
            .builtin_exports
            .get(&name)?
            .clone();
        for key in keys {
            let key = v8::String::new(scope, &key)?;
            let export = object.get(scope, key.into())?;
            module.set_synthetic_module_export(scope, key, export)?;
        }
        value
    } else {
        bridge(scope, "importCommonJS", &name, None)?
    };
    let default = v8::String::new(scope, "default")?;
    module.set_synthetic_module_export(scope, default, value)?;
    let done = v8::PromiseResolver::new(scope)?;
    done.resolve(scope, v8::undefined(scope).into())?;
    Some(done.get_promise(scope).into())
}

fn evaluate<'s>(
    scope: &mut PinScope<'s, '_>,
    module: Local<'s, v8::Module>,
) -> Option<Local<'s, v8::Promise>> {
    if module.get_status() == v8::ModuleStatus::Uninstantiated
        && !module.instantiate_module(scope, resolve_static)?
    {
        throw_error(scope, "Could not instantiate module");
        return None;
    }
    Local::<v8::Promise>::try_from(module.evaluate(scope)?).ok()
}

pub fn dynamic_import<'s>(
    scope: &mut PinScope<'s, '_>,
    _options: Local<'s, v8::Data>,
    referrer: Local<'s, Value>,
    specifier: Local<'s, v8::String>,
    attributes: Local<'s, v8::FixedArray>,
) -> Option<Local<'s, v8::Promise>> {
    let has_attributes = v8::Boolean::new(scope, attributes.length() != 0).into();
    let args = v8::Array::new_with_elements(scope, &[referrer, specifier.into(), has_attributes]);
    let load = v8::Function::builder(load_dynamic)
        .data(args.into())
        .build(scope)?;
    // Start at a microtask boundary, after the current module has left V8's synchronous evaluation state.
    let ready = v8::PromiseResolver::new(scope)?;
    ready.resolve(scope, v8::undefined(scope).into())?;
    ready.get_promise(scope).then(scope, load)
}

fn load_dynamic<'s>(
    scope: &mut PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut result: v8::ReturnValue<'_, Value>,
) {
    let values = Local::<v8::Array>::try_from(args.data()).unwrap();
    let referrer = values
        .get_index(scope, 0)
        .unwrap()
        .to_rust_string_lossy(scope);
    let specifier = values.get_index(scope, 1).unwrap();
    let attributes = values.get_index(scope, 2).unwrap().is_true();
    if let Some(promise) = import_namespace(scope, specifier, &referrer, attributes) {
        result.set(promise.into());
    }
}

fn import_namespace<'s>(
    scope: &mut PinScope<'s, '_>,
    specifier: Local<'s, Value>,
    referrer: &str,
    attributes: bool,
) -> Option<Local<'s, v8::Promise>> {
    let module = resolve(scope, specifier, referrer, attributes)?;
    let evaluated = evaluate(scope, module)?;
    let namespace = v8::Function::builder(
        |_scope: &mut PinScope<'_, '_>,
         args: v8::FunctionCallbackArguments,
         mut result: v8::ReturnValue<Value>| {
            result.set(args.data());
        },
    )
    .data(module.get_module_namespace())
    .build(scope)?;
    evaluated.then(scope, namespace)
}
