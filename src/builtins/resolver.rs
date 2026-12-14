use crate::{canonical_path, host::file_error, js_string};
use std::{
    fs,
    path::{Component, Path, PathBuf},
};
use v8::{Local, PinScope, Value};

const EXTENSIONS: [&str; 3] = [".js", ".json", ".node"];

fn absolute(dir: &Path, request: &str) -> PathBuf {
    let joined = dir.join(request);
    let mut path = PathBuf::new();
    for part in joined.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                path.pop();
            }
            part => path.push(part),
        }
    }
    path
}

fn file(path: &Path, extensions: &[&str]) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_owned());
    }
    extensions.iter().find_map(|&ext| {
        let mut name = path.as_os_str().to_owned();
        name.push(ext);
        let path = PathBuf::from(name);
        path.is_file().then_some(path)
    })
}

fn index(dir: &Path, extensions: &[&str]) -> Option<PathBuf> {
    extensions.iter().find_map(|ext| {
        let path = dir.join(format!("index{ext}"));
        path.is_file().then_some(path)
    })
}

fn property<'s>(
    scope: &mut PinScope<'s, '_>,
    value: Local<'s, Value>,
    name: &str,
) -> Option<Local<'s, Value>> {
    if !value.is_object() {
        return Some(v8::undefined(scope).into());
    }
    let key = v8::String::new(scope, name)?;
    let object = value.to_object(scope)?;
    if object.has_own_property(scope, key.into())? {
        object.get(scope, key.into())
    } else {
        Some(v8::undefined(scope).into())
    }
}

fn string(scope: &mut PinScope<'_, '_>, value: Local<Value>) -> Option<String> {
    Some(
        Local::<v8::String>::try_from(value)
            .ok()?
            .to_rust_string_lossy(scope),
    )
}

fn manifest<'s>(scope: &mut PinScope<'s, '_>, dir: &Path) -> Option<Local<'s, Value>> {
    let path = dir.join("package.json");
    if !path.is_file() {
        return Some(v8::undefined(scope).into());
    }
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) => {
            let error = file_error(scope, &path.to_string_lossy(), error);
            scope.throw_exception(error);
            return None;
        }
    };
    let text = String::from_utf8_lossy(&bytes);
    let source = js_string(scope, text.strip_prefix('\u{feff}').unwrap_or(&text));
    v8::tc_scope!(let caught, scope);
    match v8::json::parse(caught, source.try_into().ok()?) {
        Some(value) => Some(value),
        None => {
            if let Some(exception) = caught.exception()
                && let Some(object) = exception.to_object(caught)
            {
                let key = js_string(caught, "message");
                if let Some(message) = object.get(caught, key)
                    && let Some(message) = string(caught, message)
                {
                    let message = js_string(caught, &format!("{}: {message}", path.display()));
                    object.set(caught, key, message);
                }
            }
            caught.rethrow();
            None
        }
    }
}

fn package_scope<'s, 'a>(
    scope: &mut PinScope<'s, '_>,
    dir: &'a Path,
) -> Option<Option<(&'a Path, Local<'s, Value>)>> {
    for dir in dir.ancestors() {
        if dir.ends_with("node_modules") {
            break;
        }
        let pkg = manifest(scope, dir)?;
        if !pkg.is_undefined() {
            return Some(Some((dir, pkg)));
        }
    }
    Some(None)
}

fn directory<'s>(
    scope: &mut PinScope<'s, '_>,
    dir: &Path,
    pkg: Local<'s, Value>,
    extensions: &[&str],
) -> Option<Option<PathBuf>> {
    if !dir.is_dir() {
        return Some(None);
    }
    let main = property(scope, pkg, "main")?;
    if let Some(main) = string(scope, main).filter(|main| !main.is_empty()) {
        let target = absolute(dir, &main);
        if let Some(found) = file(&target, extensions).or_else(|| index(&target, extensions)) {
            return Some(Some(found));
        }
    }
    Some(index(dir, extensions))
}

fn candidate(scope: &mut PinScope<'_, '_>, path: &Path, trailing: bool) -> Option<Option<PathBuf>> {
    if !trailing && let Some(found) = file(path, &EXTENSIONS) {
        return Some(Some(found));
    }
    let pkg = manifest(scope, path)?;
    directory(scope, path, pkg, &EXTENSIONS)
}

fn unsafe_segments(path: &str) -> bool {
    path.contains(['%', '\\'])
        || path
            .split('/')
            .any(|part| matches!(part, "." | "..") || part.eq_ignore_ascii_case("node_modules"))
}

fn keys(scope: &mut PinScope<'_, '_>, object: Local<v8::Object>) -> Option<Vec<String>> {
    let keys = object.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())?;
    (0..keys.length())
        .map(|i| {
            let key = keys.get_index(scope, i)?;
            Some(key.to_string(scope)?.to_rust_string_lossy(scope))
        })
        .collect()
}

enum Target {
    Path(PathBuf),
    Null,
    Unmatched,
    Invalid(String),
}

fn target<'s>(
    scope: &mut PinScope<'s, '_>,
    value: Local<'s, Value>,
    dir: &Path,
    conditions: &[String],
    star: Option<&str>,
    depth: usize,
) -> Option<Target> {
    if depth >= if cfg!(windows) { 128 } else { 512 } {
        let message = js_string(scope, "Maximum call stack size exceeded");
        let error = v8::Exception::range_error(scope, message.try_into().ok()?);
        scope.throw_exception(error);
        return None;
    }
    if value.is_null() {
        return Some(Target::Null);
    }
    if let Some(value) = string(scope, value) {
        let filename = star.map_or_else(|| value.clone(), |star| value.replace('*', star));
        return Some(
            if value.starts_with("./") && !unsafe_segments(&filename[2..]) {
                Target::Path(dir.join(filename[2..].trim_start_matches('/')))
            } else {
                Target::Invalid(format!(
                    "Invalid exports target {value} in {}",
                    dir.display()
                ))
            },
        );
    }
    if let Ok(array) = Local::<v8::Array>::try_from(value) {
        let mut last = Target::Null;
        for i in 0..array.length() {
            let value = array.get_index(scope, i)?;
            match target(scope, value, dir, conditions, star, depth + 1)? {
                next @ Target::Path(_) => return Some(next),
                Target::Unmatched => {}
                next => last = next,
            }
        }
        return Some(last);
    }
    if let Ok(object) = Local::<v8::Object>::try_from(value) {
        for key in keys(scope, object)? {
            if key == "default" || conditions.contains(&key) {
                let value = property(scope, value, &key)?;
                let found = target(scope, value, dir, conditions, star, depth + 1)?;
                if !matches!(found, Target::Unmatched) {
                    return Some(found);
                }
            }
        }
        return Some(Target::Unmatched);
    }
    Some(Target::Invalid(format!(
        "Invalid exports target in {}",
        dir.display()
    )))
}

type Failure = (&'static str, String);
type Resolution = Result<Option<PathBuf>, Failure>;

fn exports<'s>(
    scope: &mut PinScope<'s, '_>,
    value: Local<'s, Value>,
    dir: &Path,
    subpath: &str,
    mode: &str,
    conditions: &[String],
) -> Option<Resolution> {
    let mut selected = None;
    let mut star = None;
    let keys = if value.is_object() && !value.is_array() {
        keys(scope, value.try_into().ok()?)?
    } else {
        Vec::new()
    };
    if keys.iter().any(|key| key.starts_with('.')) {
        if keys.iter().any(|key| !key.starts_with('.')) {
            return Some(Err((
                "ERR_INVALID_PACKAGE_CONFIG",
                format!(
                    "Cannot mix exports subpaths and conditions in {}",
                    dir.display()
                ),
            )));
        }
        if !subpath.contains('*') && keys.iter().any(|key| key == subpath) {
            selected = Some(property(scope, value, subpath)?);
        } else {
            let mut patterns: Vec<_> = keys
                .iter()
                .filter_map(|key| {
                    let (prefix, suffix) = key.split_once('*')?;
                    (!suffix.contains('*')).then_some((key, prefix, suffix))
                })
                .collect();
            patterns.sort_by_key(|(key, prefix, _)| {
                std::cmp::Reverse((prefix.encode_utf16().count(), key.encode_utf16().count()))
            });
            for (key, prefix, suffix) in patterns {
                if let Some(middle) = subpath
                    .strip_prefix(prefix)
                    .and_then(|s| s.strip_suffix(suffix))
                    .filter(|s| !s.is_empty())
                {
                    star = Some(middle);
                    selected = Some(property(scope, value, key)?);
                    break;
                }
            }
        }
    } else if subpath == "." {
        selected = Some(value);
    }
    Some(
        match selected
            .map(|value| target(scope, value, dir, conditions, star, 0))
            .unwrap_or(Some(Target::Unmatched))?
        {
            Target::Path(path) if path.is_file() => Ok(Some(path)),
            Target::Path(path) => Err((
                not_found(mode),
                format!("Cannot find exported module {}", path.display()),
            )),
            Target::Invalid(message) => Err(("ERR_INVALID_PACKAGE_TARGET", message)),
            _ => Err((
                "ERR_PACKAGE_PATH_NOT_EXPORTED",
                format!(
                    "Package subpath {subpath} is not exported by {}",
                    dir.display()
                ),
            )),
        },
    )
}

fn imports(
    scope: &mut PinScope<'_, '_>,
    request: &str,
    dir: &Path,
    mode: &str,
    conditions: &[String],
) -> Option<Resolution> {
    let missing = || {
        Err((
            "ERR_PACKAGE_IMPORT_NOT_DEFINED",
            format!(
                "Package import specifier '{request}' is not defined from {}",
                dir.display()
            ),
        ))
    };
    if request == "#" || request.starts_with("#/") {
        return Some(Err((
            "ERR_INVALID_MODULE_SPECIFIER",
            format!("Invalid module specifier '{request}'"),
        )));
    }
    let Some((root, pkg)) = package_scope(scope, dir)? else {
        return Some(missing());
    };
    let aliases = property(scope, pkg, "imports")?;
    let Ok(object) = Local::<v8::Object>::try_from(aliases) else {
        return Some(missing());
    };
    let keys = keys(scope, object)?;
    let (key, wildcard) = if !request.contains('*') && keys.iter().any(|key| key == request) {
        (request, None)
    } else {
        let selected = keys
            .iter()
            .filter_map(|key| {
                let (prefix, suffix) = key.split_once('*')?;
                if suffix.contains('*') {
                    return None;
                }
                let middle = request.strip_prefix(prefix)?.strip_suffix(suffix)?;
                (!middle.is_empty()).then_some((
                    key.as_str(),
                    middle,
                    prefix.encode_utf16().count(),
                    key.encode_utf16().count(),
                ))
            })
            .max_by_key(|(_, _, prefix, total)| (*prefix, *total));
        let Some((key, middle, _, _)) = selected else {
            return Some(missing());
        };
        (key, Some(middle))
    };
    let selected = property(scope, aliases, key)?;
    Some(
        match target(scope, selected, root, conditions, wildcard, 0)? {
            Target::Path(path) if path.is_file() => Ok(Some(path)),
            Target::Path(path) => Err((
                not_found(mode),
                format!("Cannot find imported module {}", path.display()),
            )),
            Target::Invalid(message) => Err(("ERR_INVALID_PACKAGE_TARGET", message)),
            Target::Null | Target::Unmatched => missing(),
        },
    )
}

fn module_paths(dir: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    dir.ancestors()
        .filter(|dir| !dir.ends_with("node_modules"))
        .map(|dir| dir.join("node_modules"))
}

fn not_found(mode: &str) -> &'static str {
    if mode == "import" {
        "ERR_MODULE_NOT_FOUND"
    } else {
        "MODULE_NOT_FOUND"
    }
}

fn relative(request: &str) -> bool {
    request.starts_with("./")
        || request.starts_with("../")
        || matches!(request, "." | "..")
        || (cfg!(windows) && (request.starts_with(r".\") || request.starts_with(r"..\")))
}

fn trailing_directory(request: &str) -> bool {
    let mut components = request.rsplit(|ch| ch == '/' || (cfg!(windows) && ch == '\\'));
    matches!(components.next(), Some("" | "." | ".."))
}

fn package(
    scope: &mut PinScope<'_, '_>,
    request: &str,
    dir: &Path,
    mode: &str,
    conditions: &[String],
    globals: Vec<PathBuf>,
    explicit_paths: bool,
) -> Option<Resolution> {
    let mut split = request.splitn(if request.starts_with('@') { 3 } else { 2 }, '/');
    let first = split.next()?;
    let valid =
        |part: &str| !part.is_empty() && !part.starts_with('.') && !part.contains(['%', '\\']);
    if !valid(first) {
        return Some(Ok(None));
    }
    let name = if request.starts_with('@') {
        let Some(second) = split.next().filter(|part| valid(part)) else {
            return Some(Ok(None));
        };
        format!("{first}/{second}")
    } else {
        first.to_owned()
    };
    let subpath = split.next();
    if subpath.is_some_and(unsafe_segments) {
        return Some(Ok(None));
    }
    let subpath_key = subpath.map_or_else(|| ".".into(), |subpath| format!("./{subpath}"));
    if let Some((dir, pkg)) = package_scope(scope, dir)? {
        let pkg_name = property(scope, pkg, "name")?;
        let value = property(scope, pkg, "exports")?;
        if !value.is_null_or_undefined() && string(scope, pkg_name).as_deref() == Some(&name) {
            return exports(scope, value, dir, &subpath_key, mode, conditions);
        }
    }
    for root in module_paths(dir).filter(|_| !explicit_paths).chain(globals) {
        let folder = root.join(&name);
        let pkg = manifest(scope, &folder)?;
        let value = property(scope, pkg, "exports")?;
        if !value.is_null_or_undefined() {
            return exports(scope, value, &folder, &subpath_key, mode, conditions);
        }
        let found = if mode == "require" {
            candidate(scope, &root.join(request), trailing_directory(request))?
        } else if let Some(subpath) = subpath {
            let path = folder.join(subpath.trim_start_matches('/'));
            path.is_file().then_some(path)
        } else {
            directory(scope, &folder, pkg, &EXTENSIONS[..2])?
        };
        if found.is_some() {
            return Some(Ok(found));
        }
    }
    Some(Ok(None))
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let mode = string(scope, args.get(1))?;
    let input = string(scope, args.get(2))?;
    let path = Path::new(&input);
    match mode.as_str() {
        "type" | "format" => {
            let format = if input.ends_with(".mjs") || input.ends_with(".mts") {
                Some("module")
            } else if input.ends_with(".cjs") || input.ends_with(".cts") {
                Some("commonjs")
            } else if (input.ends_with(".js") || input.ends_with(".ts"))
                && let Some((_, pkg)) =
                    package_scope(scope, path.parent().unwrap_or(Path::new(".")))?
            {
                let kind = property(scope, pkg, "type")?;
                match string(scope, kind).as_deref() {
                    Some("module") => Some("module"),
                    Some("commonjs") => Some("commonjs"),
                    _ => None,
                }
            } else {
                None
            };
            return Some(if mode == "type" {
                v8::Boolean::new(scope, format == Some("module")).into()
            } else {
                match format {
                    Some(kind) => js_string(scope, kind),
                    None => v8::undefined(scope).into(),
                }
            });
        }
        "paths" => {
            let dir = absolute(&std::env::current_dir().ok()?, &input);
            let roots: Vec<_> = module_paths(&dir)
                .map(|path| js_string(scope, &path.to_string_lossy()))
                .collect();
            return Some(v8::Array::new_with_elements(scope, &roots).into());
        }
        "relative" => return Some(v8::Boolean::new(scope, relative(&input)).into()),
        _ => {}
    }
    let from = string(scope, args.get(3))?;
    let dir = if mode == "import" {
        Path::new(&from).parent()?
    } else {
        Path::new(&from)
    };
    let globals = if let Ok(globals) = Local::<v8::Array>::try_from(args.get(4)) {
        let cwd = std::env::current_dir().ok();
        (0..globals.length())
            .map(|i| {
                let value = globals.get_index(scope, i)?;
                let root = string(scope, value)?;
                Some(absolute(cwd.as_deref().unwrap_or(Path::new(".")), &root))
            })
            .collect::<Option<_>>()?
    } else {
        Vec::new()
    };
    let resolved =
        if path.is_absolute() || (relative(&input) && (mode == "require" || input.contains('/'))) {
            let path = absolute(dir, &input);
            Ok(if mode == "require" {
                candidate(scope, &path, trailing_directory(&input))?
            } else {
                (path.is_file() && !input.ends_with('/')).then_some(path)
            })
        } else {
            let conditions = if let Ok(array) = Local::<v8::Array>::try_from(args.get(5)) {
                (0..array.length())
                    .filter_map(|i| string(scope, array.get_index(scope, i)?))
                    .collect()
            } else {
                vec!["node".into(), mode.clone()]
            };
            if input.starts_with('#') {
                imports(scope, &input, dir, &mode, &conditions)?
            } else {
                package(
                    scope,
                    &input,
                    dir,
                    &mode,
                    &conditions,
                    globals,
                    args.get(7).is_true(),
                )?
            }
        };
    let (code, message) = match resolved {
        Ok(Some(path)) => {
            if args.get(6).is_true() {
                return Some(js_string(scope, &path.to_string_lossy()));
            }
            return match canonical_path(&path) {
                Ok(path) => Some(js_string(scope, &path.to_string_lossy())),
                Err(error) => {
                    let error = file_error(scope, &path.to_string_lossy(), error);
                    scope.throw_exception(error);
                    None
                }
            };
        }
        Ok(None) => (
            not_found(&mode),
            format!(
                "Cannot {} module '{input}' from '{from}'",
                if mode == "import" { "import" } else { "find" }
            ),
        ),
        Err(failure) => failure,
    };
    let code = js_string(scope, code);
    let message = js_string(scope, &message);
    Some(v8::Array::new_with_elements(scope, &[code, message]).into())
}
