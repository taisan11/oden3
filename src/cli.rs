use std::{
    env,
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};
use v8::Local;

pub fn run_package_script(name: Option<&str>, mut args: impl Iterator<Item = OsString>) -> u8 {
    let mut script = name.filter(|name| !name.is_empty()).map(OsString::from);
    if name != Some("") {
        for arg in args.by_ref() {
            if arg == "--" {
                break;
            }
            if arg == "--no-warnings" {
                continue;
            }
            if script.is_some() {
                eprintln!("Unexpected argument {arg:?}; pass script arguments after --");
                return 1;
            }
            script = Some(arg);
        }
    }
    match run(script.as_deref(), args) {
        Ok(status) => status,
        Err(message) => {
            eprintln!("{message}");
            1
        }
    }
}

fn run(name: Option<&std::ffi::OsStr>, args: impl Iterator<Item = OsString>) -> Result<u8, String> {
    let cwd = env::current_dir().map_err(|error| error.to_string())?;
    let (package, source) = find_package(&cwd)?;
    let scripts = package_scripts(&source)
        .ok_or_else(|| format!("Invalid package configuration for {}", package.display()))?;
    let Some(name) = name else {
        print_scripts(&scripts);
        return Ok(9);
    };
    let name = name.to_string_lossy();
    let Some((_, script)) = scripts.iter().find(|(key, _)| key == &name) else {
        eprintln!("Missing script: \"{name}\" for {}\n", package.display());
        print_scripts(&scripts);
        return Ok(1);
    };

    let mut path: Vec<PathBuf> = cwd
        .ancestors()
        .map(|dir| dir.join("node_modules").join(".bin"))
        .filter(|dir| dir.is_dir())
        .collect();
    if let Some(inherited) = env::var_os("PATH") {
        path.extend(env::split_paths(&inherited));
    }
    let path = env::join_paths(path).map_err(|error| error.to_string())?;
    let mut command = shell(script, args)?;
    command
        .current_dir(package.parent().unwrap())
        .env("PATH", path)
        .env("NODE_RUN_SCRIPT_NAME", name.as_ref())
        .env("NODE_RUN_PACKAGE_JSON_PATH", &package);
    execute(command).map_err(|error| error.to_string())
}

fn execute(mut command: Command) -> io::Result<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(command.exec())
    }
    #[cfg(windows)]
    {
        let status = command.status()?;
        Ok(status.code().unwrap_or(1) as u8)
    }
}

fn find_package(cwd: &Path) -> Result<(PathBuf, String), String> {
    for directory in cwd.ancestors() {
        let package = directory.join("package.json");
        match fs::read_to_string(&package) {
            Ok(source) => return Ok((package, source)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("{}: {error}", package.display())),
        }
    }
    Err(format!("Can't find package.json for {}", cwd.display()))
}

fn package_scripts(source: &str) -> Option<Vec<(String, String)>> {
    let mut isolate = v8::Isolate::new(Default::default());
    v8::scope!(let scope, &mut isolate);
    let context = v8::Context::new(scope, Default::default());
    let scope = &mut v8::ContextScope::new(scope, context);
    v8::tc_scope!(let scope, scope);
    let source = v8::String::new(scope, source.trim_start_matches('\u{feff}'))?;
    let package = Local::<v8::Object>::try_from(v8::json::parse(scope, source)?).ok()?;
    let key = v8::String::new(scope, "scripts")?.into();
    if !package.has_own_property(scope, key)? {
        return Some(Vec::new());
    }
    let scripts = package.get(scope, key.into())?;
    if scripts.is_array() {
        return None;
    }
    let scripts = Local::<v8::Object>::try_from(scripts).ok()?;
    let keys = scripts.get_own_property_names(scope, Default::default())?;
    let mut output = Vec::new();
    for index in 0..keys.length() {
        let key = keys.get_index(scope, index)?;
        let value = scripts.get(scope, key)?;
        if let Ok(value) = Local::<v8::String>::try_from(value) {
            output.push((
                key.to_string(scope)?.to_rust_string_lossy(scope),
                value.to_rust_string_lossy(scope),
            ));
        }
    }
    Some(output)
}

fn print_scripts(scripts: &[(String, String)]) {
    if !scripts.is_empty() {
        eprintln!("Available scripts are:");
        for (name, script) in scripts {
            eprintln!("  {name}: {script}");
        }
    }
}

#[cfg(unix)]
fn shell(script: &str, args: impl Iterator<Item = OsString>) -> Result<Command, String> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let mut line = script.as_bytes().to_vec();
    for arg in args {
        line.extend(b" '");
        for &byte in arg.as_bytes() {
            if byte == b'\'' {
                line.extend(b"'\\''");
            } else {
                line.push(byte);
            }
        }
        line.push(b'\'');
    }
    let mut command = Command::new("/bin/sh");
    command.args([OsString::from("-c"), OsString::from_vec(line)]);
    Ok(command)
}

#[cfg(windows)]
fn shell(script: &str, args: impl Iterator<Item = OsString>) -> Result<Command, String> {
    use std::os::windows::process::CommandExt;
    let mut line = OsString::from("\"");
    line.push(script);
    for arg in args {
        if arg.to_string_lossy().contains(['%', '"', '\r', '\n']) {
            return Err("Cannot safely pass argument through cmd.exe".into());
        }
        line.push(" \"");
        line.push(arg);
        line.push("\"");
    }
    line.push("\"");
    let mut command = Command::new(env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into()));
    command.args(["/d", "/v:off", "/s", "/c"]).raw_arg(line);
    Ok(command)
}
