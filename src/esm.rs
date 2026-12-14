use crate::{Runtime, js_string, origin, throw_error};
use std::collections::HashMap;
use url::Url;
use v8::{Global, Local, PinScope, Value};

type ModuleKey = (String, Option<String>);

struct CachedModule {
    module: Global<v8::Module>,
    descriptor: Global<v8::Object>,
    synthetic_exports: Vec<String>,
}

#[derive(Default)]
pub struct Modules {
    bridge: Option<Global<v8::Function>>,
    entry: Option<String>,
    cache: HashMap<ModuleKey, CachedModule>,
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
    let undefined = v8::undefined(scope).into();
    let attributes = v8::Object::new(scope);
    let module = load(scope, filename, undefined, attributes, None)?;
    evaluate(scope, module)
}

pub fn run_eval<'s>(
    scope: &mut PinScope<'s, '_>,
    filename: &str,
    code: &str,
) -> Option<Local<'s, v8::Promise>> {
    let module = compile_module(scope, filename, code)?;
    let descriptor = v8::Object::new(scope);
    let format = js_string(scope, "module");
    set(scope, descriptor, "format", format)?;
    let cached = CachedModule {
        module: Global::new(scope, module),
        descriptor: Global::new(scope, descriptor),
        synthetic_exports: Vec::new(),
    };
    let modules = &mut scope.get_slot_mut::<Runtime>()?.modules;
    modules.entry = Some(filename.into());
    modules.cache.insert((filename.into(), None), cached);
    evaluate(scope, module)
}

pub fn is_module(scope: &mut PinScope<'_, '_>, name: &str) -> Option<bool> {
    Some(bridge(scope, "isModule", name, None)?.is_true())
}
pub fn detect_module(
    scope: &mut PinScope<'_, '_>,
    name: &str,
    source: Local<v8::String>,
) -> Option<bool> {
    v8::tc_scope!(let scope, scope);
    let origin = origin(scope, name, true)?;
    let mut source = v8::script_compiler::Source::new(source, Some(&origin));
    Some(v8::script_compiler::compile_module(scope, &mut source).is_some())
}

fn bridge<'s>(
    scope: &mut PinScope<'s, '_>,
    op: &str,
    arg: &str,
    referrer: Option<&str>,
) -> Option<Local<'s, Value>> {
    let nil = v8::undefined(scope).into();
    let from = referrer.map_or(nil, |from| js_string(scope, from));
    bridge_value(scope, op, arg, from)
}

fn bridge_value<'s>(
    scope: &mut PinScope<'s, '_>,
    op: &str,
    arg: &str,
    from: Local<'s, Value>,
) -> Option<Local<'s, Value>> {
    let hook = Local::new(scope, scope.get_slot::<Runtime>()?.modules.bridge.as_ref()?);
    let nil = v8::undefined(scope).into();
    let op = js_string(scope, op);
    let arg = js_string(scope, arg);
    hook.call(scope, nil, &[op, arg, from])
}

fn set<'s>(
    scope: &PinScope<'s, '_>,
    object: Local<'s, v8::Object>,
    key: &str,
    value: Local<'s, Value>,
) -> Option<bool> {
    let key = v8::String::new(scope, key)?;
    object.create_data_property(scope, key.into(), value)
}

fn get<'s>(
    scope: &PinScope<'s, '_>,
    object: Local<'s, v8::Object>,
    key: &str,
) -> Option<Local<'s, Value>> {
    let key = v8::String::new(scope, key)?;
    object.get(scope, key.into())
}

fn attributes_object<'s>(
    scope: &PinScope<'s, '_>,
    attributes: Local<'s, v8::FixedArray>,
    stride: usize,
) -> Option<Local<'s, v8::Object>> {
    let object = v8::Object::new(scope);
    for index in (0..attributes.length()).step_by(stride) {
        let key = Local::<v8::Value>::try_from(attributes.get(scope, index)?).ok()?;
        let value = Local::<v8::Value>::try_from(attributes.get(scope, index + 1)?).ok()?;
        object.create_data_property(scope, key.try_into().ok()?, value)?;
    }
    Some(object)
}

fn resolve<'s>(
    scope: &mut PinScope<'s, '_>,
    specifier: Local<'s, Value>,
    referrer: &str,
    attributes: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Module>> {
    let specifier = specifier.to_rust_string_lossy(scope);
    let context = v8::Object::new(scope);
    let referrer = js_string(scope, referrer);
    set(scope, context, "referrer", referrer)?;
    set(scope, context, "attributes", attributes.into())?;
    let resolved = Local::<v8::Object>::try_from(bridge_value(
        scope,
        "resolveImport",
        &specifier,
        context.into(),
    )?)
    .ok()?;
    let name = get(scope, resolved, "id")?.to_rust_string_lossy(scope);
    let format = get(scope, resolved, "format")?;
    let attributes = Local::<v8::Object>::try_from(get(scope, resolved, "attributes")?).ok()?;
    load(scope, &name, format, attributes, None)
}

fn load<'s>(
    scope: &mut PinScope<'s, '_>,
    name: &str,
    format: Local<'s, Value>,
    attributes: Local<'s, v8::Object>,
    from_require: Option<Local<'s, v8::Object>>,
) -> Option<Local<'s, v8::Module>> {
    let type_key = v8::String::new(scope, "type")?;
    let import_type = if attributes.has_own_property(scope, type_key.into())? {
        let value = attributes.get(scope, type_key.into())?;
        value.is_string().then(|| value.to_rust_string_lossy(scope))
    } else {
        None
    };
    let key = (name.into(), import_type);
    if let Some(cached) = scope.get_slot::<Runtime>()?.modules.cache.get(&key) {
        let module = Local::new(scope, &cached.module);
        if from_require.is_none() {
            let descriptor = Local::new(scope, &cached.descriptor);
            let context = v8::Object::new(scope);
            set(scope, context, "format", get(scope, descriptor, "format")?)?;
            set(scope, context, "attributes", attributes.into())?;
            bridge_value(scope, "validateImport", name, context.into())?;
        }
        return Some(module);
    }

    let descriptor = if let Some(descriptor) = from_require {
        descriptor
    } else {
        let context = v8::Object::new(scope);
        set(scope, context, "format", format)?;
        set(scope, context, "attributes", attributes.into())?;
        Local::<v8::Object>::try_from(bridge_value(scope, "loadImport", name, context.into())?)
            .ok()?
    };
    let kind = get(scope, descriptor, "format")?.to_rust_string_lossy(scope);
    let mut synthetic_exports = Vec::new();
    let module = if kind == "module" {
        let original = get(scope, descriptor, "source")?;
        let text = original.to_rust_string_lossy(scope);
        let text = text.trim_start_matches('\u{feff}');
        let text = if text.starts_with("#!") {
            text.find(['\r', '\n']).map_or("", |end| &text[end..])
        } else {
            text
        };
        let code = v8::String::new(scope, text)?;
        let origin = origin(scope, name, true)?;
        let mut source = v8::script_compiler::Source::new(code, Some(&origin));
        let module = v8::script_compiler::compile_module(scope, &mut source)?;
        let script = module.get_unbound_module_script(scope);
        let reference = script.get_source_mapping_url(scope);
        if reference.is_string() {
            let alias = script.get_source_url(scope);
            let context = v8::Array::new_with_elements(scope, &[original, reference, alias]);
            bridge_value(scope, "cacheModuleSourceMap", name, context.into())?;
        }
        module
    } else {
        let mut export_names = vec![v8::String::new(scope, "default")?];
        let keys = match kind.as_str() {
            "builtin" => Some(bridge(
                scope,
                "builtinExports",
                name.strip_prefix("node:")?,
                None,
            )?),
            "commonjs" => Some(bridge_value(
                scope,
                "commonJSExports",
                name,
                descriptor.into(),
            )?),
            _ => None,
        };
        if let Some(keys) = keys {
            let keys = Local::<v8::Array>::try_from(keys).ok()?;
            for i in 0..keys.length() {
                let key = Local::<v8::String>::try_from(keys.get_index(scope, i)?).ok()?;
                if key.to_rust_string_lossy(scope) != "default" {
                    synthetic_exports.push(key.to_rust_string_lossy(scope));
                    export_names.push(key);
                }
            }
        }
        let module_name = v8::String::new(scope, name)?;
        v8::Module::create_synthetic_module(scope, module_name, &export_names, evaluate_synthetic)
    };
    let cached = CachedModule {
        module: Global::new(scope, module),
        descriptor: Global::new(scope, descriptor),
        synthetic_exports,
    };
    scope
        .get_slot_mut::<Runtime>()?
        .modules
        .cache
        .insert(key, cached);
    Some(module)
}

fn compile_module<'s>(
    scope: &mut PinScope<'s, '_>,
    filename: &str,
    code: &str,
) -> Option<Local<'s, v8::Module>> {
    let code = v8::String::new(scope, code)?;
    let origin = origin(scope, filename, true)?;
    let mut source = v8::script_compiler::Source::new(code, Some(&origin));
    v8::script_compiler::compile_module(scope, &mut source)
}

fn cached_module<'a>(
    scope: &'a PinScope<'_, '_>,
    module: Local<v8::Module>,
) -> Option<(&'a str, &'a CachedModule)> {
    scope
        .get_slot::<Runtime>()?
        .modules
        .cache
        .iter()
        .find(|(_, cached)| module == cached.module)
        .map(|((name, _), cached)| (name.as_str(), cached))
}

pub extern "C" fn initialize_import_meta<'s>(
    context: Local<'s, v8::Context>,
    module: Local<'s, v8::Module>,
    meta: Local<'s, v8::Object>,
) {
    v8::callback_scope!(unsafe scope, context);
    if let Some(filename) = cached_module(scope, module).map(|(name, _)| name.to_owned()) {
        populate_import_meta(scope, meta, &filename);
    }
}

fn populate_import_meta<'s>(
    scope: &mut PinScope<'s, '_>,
    meta: Local<'s, v8::Object>,
    filename: &str,
) -> Option<()> {
    let url = Url::from_file_path(filename)
        .or_else(|()| Url::parse(filename).map_err(|_| ()))
        .ok()?;
    let path = url.to_file_path().ok();
    let is_main = scope.get_slot::<Runtime>()?.modules.entry.as_deref() == Some(filename);
    let filename = js_string(scope, filename);
    let url = js_string(scope, url.as_str());
    let main = v8::Boolean::new(scope, is_main).into();
    let resolve = v8::Function::builder(resolve_import_meta)
        .data(filename)
        .length(1)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)?;
    resolve.set_name(v8::String::new(scope, "resolve")?);
    for (key, value) in [("url", url), ("resolve", resolve.into()), ("main", main)] {
        let key = v8::String::new(scope, key)?;
        meta.create_data_property(scope, key.into(), value)?;
    }
    if let Some(path) = path {
        let filename = js_string(scope, &path.to_string_lossy());
        set(scope, meta, "filename", filename)?;
        if let Some(parent) = path.parent() {
            let dirname = js_string(scope, &parent.to_string_lossy());
            set(scope, meta, "dirname", dirname)?;
        }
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
            .or_else(|()| Url::parse(&filename).map_err(|_| ()))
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
    let filename = cached_module(scope, referrer)?.0.to_owned();
    let attributes = attributes_object(scope, attributes, 3)?;
    resolve(scope, specifier.into(), &filename, attributes)
}

fn evaluate_synthetic<'s>(
    context: Local<'s, v8::Context>,
    module: Local<'s, v8::Module>,
) -> Option<Local<'s, Value>> {
    v8::callback_scope!(unsafe scope, context);
    let (name, cached) = cached_module(scope, module)?;
    let name = name.to_owned();
    let descriptor = Local::new(scope, &cached.descriptor);
    let keys = cached.synthetic_exports.clone();
    let kind = get(scope, descriptor, "format")?.to_rust_string_lossy(scope);
    let value = if kind == "builtin" {
        bridge(scope, "importBuiltin", name.strip_prefix("node:")?, None)?
    } else {
        bridge_value(scope, "importSynthetic", &name, descriptor.into())?
    };
    for key in keys {
        let export = if kind == "builtin" {
            get(scope, Local::<v8::Object>::try_from(value).ok()?, &key)?
        } else {
            bridge_value(scope, "commonJSExport", &key, value)?
        };
        let key = v8::String::new(scope, &key)?;
        module.set_synthetic_module_export(scope, key, export)?;
    }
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
    instantiate(scope, module)?;
    Local::<v8::Promise>::try_from(module.evaluate(scope)?).ok()
}

fn instantiate(scope: &mut PinScope<'_, '_>, module: Local<v8::Module>) -> Option<()> {
    if module.get_status() == v8::ModuleStatus::Uninstantiated
        && !module.instantiate_module(scope, resolve_static)?
    {
        throw_error(scope, "Could not instantiate module");
        return None;
    }
    Some(())
}

pub fn require_module<'s>(
    scope: &mut PinScope<'s, '_>,
    name: &str,
    descriptor: Local<'s, v8::Object>,
) -> Option<Local<'s, Value>> {
    let format = v8::undefined(scope).into();
    let attributes = v8::Object::new(scope);
    let module = load(scope, name, format, attributes, Some(descriptor))?;
    instantiate(scope, module)?;
    match module.get_status() {
        v8::ModuleStatus::Errored => {
            scope.throw_exception(module.get_exception());
            return None;
        }
        v8::ModuleStatus::Instantiating | v8::ModuleStatus::Evaluating => {
            bridge(
                scope,
                "requireModuleError",
                "ERR_REQUIRE_CYCLE_MODULE",
                Some(name),
            )?;
            return None;
        }
        _ => {}
    }
    if module.is_graph_async() {
        bridge(
            scope,
            "requireModuleError",
            "ERR_REQUIRE_ASYNC_MODULE",
            Some(name),
        )?;
        return None;
    }
    if module.get_status() == v8::ModuleStatus::Instantiated {
        let promise = evaluate(scope, module)?;
        if promise.state() == v8::PromiseState::Rejected {
            promise.mark_as_handled();
            scope.throw_exception(promise.result(scope));
            return None;
        }
    }
    Some(module.get_module_namespace())
}

pub fn dynamic_import<'s>(
    scope: &mut PinScope<'s, '_>,
    _options: Local<'s, v8::Data>,
    referrer: Local<'s, Value>,
    specifier: Local<'s, v8::String>,
    attributes: Local<'s, v8::FixedArray>,
) -> Option<Local<'s, v8::Promise>> {
    let attributes = attributes_object(scope, attributes, 2)?;
    let args =
        v8::Array::new_with_elements(scope, &[referrer, specifier.into(), attributes.into()]);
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
    let attributes = Local::<v8::Object>::try_from(values.get_index(scope, 2).unwrap()).unwrap();
    if let Some(promise) = import_namespace(scope, specifier, &referrer, attributes) {
        result.set(promise.into());
    }
}

fn import_namespace<'s>(
    scope: &mut PinScope<'s, '_>,
    specifier: Local<'s, Value>,
    referrer: &str,
    attributes: Local<'s, v8::Object>,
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
