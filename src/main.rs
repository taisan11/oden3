macro_rules! runtime_js {
    ($file:literal) => {
        include_str!(concat!(env!("OUT_DIR"), "/runtime-js/", $file))
    };
}

mod array_buffer_memory;
mod async_jobs;
mod builtins;
mod cli;
mod dotenv;
mod esm;
mod host;
mod host_resources;
#[cfg(unix)]
mod posix_process;
mod subprocess;
mod typescript;

use std::{
    path::{Path, PathBuf, Prefix},
    process::ExitCode,
    time::{Duration, Instant},
};
use v8::{Global, Local, PinScope, Value};

fn canonical_path(path: &Path) -> std::io::Result<PathBuf> {
    path.canonicalize().map(display_path)
}

fn display_path(path: PathBuf) -> PathBuf {
    if cfg!(windows)
        && let Some(std::path::Component::Prefix(prefix)) = path.components().next()
    {
        let text = path.to_string_lossy();
        return match prefix.kind() {
            Prefix::VerbatimDisk(_) => PathBuf::from(&text[4..]),
            Prefix::VerbatimUNC(_, _) => {
                let rest = &text[8..];
                if rest.matches('\\').count() == 1 {
                    PathBuf::from(format!(r"\\{rest}\"))
                } else {
                    PathBuf::from(format!(r"\\{rest}"))
                }
            }
            _ => path,
        };
    }
    path
}

struct CliOptions {
    abort_on_uncaught_exception: bool,
    expose_internals: bool,
    eval_code: Option<String>,
    eval_module: bool,
    print_eval: bool,
    v8_flags: Vec<String>,
    exec_argv: Vec<String>,
    script: Option<std::ffi::OsString>,
    rest: Vec<std::ffi::OsString>,
    package_run: Option<Option<String>>,
    env_files: Vec<(String, bool)>,
}

fn parse_cli(mut args: std::env::ArgsOs) -> Result<(std::ffi::OsString, CliOptions), String> {
    let executable = args.next().unwrap_or_default();
    let mut opts = CliOptions {
        abort_on_uncaught_exception: false,
        expose_internals: false,
        eval_code: None,
        eval_module: false,
        print_eval: false,
        v8_flags: Vec::new(),
        exec_argv: Vec::new(),
        script: None,
        rest: Vec::new(),
        package_run: None,
        env_files: Vec::new(),
    };
    let mut parsing_flags = true;
    while let Some(arg) = args.next() {
        if !parsing_flags {
            if opts.eval_code.is_none() && opts.script.is_none() {
                opts.script = Some(arg);
            } else {
                opts.rest.push(arg);
            }
            continue;
        }
        let text = arg.to_string_lossy();
        if text == "--" {
            parsing_flags = false;
            continue;
        }
        if text == "--run" || text.starts_with("--run=") {
            opts.package_run = Some(text.strip_prefix("--run=").map(str::to_owned));
            opts.rest.extend(args);
            break;
        }
        if text == "--abort-on-uncaught-exception" {
            opts.abort_on_uncaught_exception = true;
            opts.exec_argv.push(text.into_owned());
        } else if text == "--expose-internals" {
            opts.expose_internals = true;
            opts.exec_argv.push(text.into_owned());
        } else if matches!(
            text.as_ref(),
            "--use-env-proxy"
                | "--no-use-env-proxy"
                | "--pending-deprecation"
                | "--preserve-symlinks"
                | "--enable-source-maps"
                | "--no-enable-source-maps"
        ) || text.starts_with("--title=")
            || text.starts_with("--redirect-warnings=")
        {
            opts.exec_argv.push(text.into_owned());
        } else if text == "-r" || text == "--require" {
            let Some(module) = args.next() else {
                return Err(format!("{text} requires an argument"));
            };
            opts.exec_argv.push(text.into_owned());
            opts.exec_argv.push(module.to_string_lossy().into_owned());
        } else if text.starts_with("--require=") {
            opts.exec_argv.push(text.into_owned());
        } else if let Some((flag, path)) = ["--env-file", "--env-file-if-exists"]
            .into_iter()
            .find_map(|flag| Some((flag, text.strip_prefix(flag)?.strip_prefix('=')?)))
        {
            opts.env_files.push((path.to_owned(), flag != "--env-file"));
            opts.exec_argv.push(text.into_owned());
        } else if matches!(text.as_ref(), "--env-file" | "--env-file-if-exists") {
            let Some(path) = args.next() else {
                return Err(format!("{text} requires an argument"));
            };
            let path = path.to_string_lossy().into_owned();
            opts.env_files.push((path.clone(), text != "--env-file"));
            opts.exec_argv.push(text.into_owned());
            opts.exec_argv.push(path);
        } else if matches!(text.as_ref(), "--title" | "--redirect-warnings") {
            let Some(value) = args
                .next()
                .filter(|value| !value.as_encoded_bytes().starts_with(b"-"))
            else {
                return Err(format!("{text} requires an argument"));
            };
            opts.exec_argv.push(text.into_owned());
            opts.exec_argv.push(value.to_string_lossy().into_owned());
        } else if text == "--input-type" || text.starts_with("--input-type=") {
            let value = if let Some(value) = text.strip_prefix("--input-type=") {
                value.to_owned()
            } else {
                args.next()
                    .ok_or("--input-type requires an argument")?
                    .to_string_lossy()
                    .into_owned()
            };
            opts.eval_module = match value.as_str() {
                "module" => true,
                "commonjs" => false,
                _ => return Err("--input-type must be \"module\" or \"commonjs\"".into()),
            };
            if text == "--input-type" {
                opts.exec_argv.push(text.into_owned());
                opts.exec_argv.push(value);
            } else {
                opts.exec_argv.push(text.into_owned());
            }
        } else if matches!(text.as_ref(), "-e" | "--eval" | "-pe") {
            let Some(code) = args.next() else {
                return Err(format!("{text} requires an argument"));
            };
            let code = code.to_string_lossy().into_owned();
            opts.print_eval = text == "-pe";
            opts.exec_argv.push(text.into_owned());
            opts.exec_argv.push(code.clone());
            opts.eval_code = Some(code);
        } else if let Some(code) = text.strip_prefix("--eval=") {
            opts.eval_code = Some(code.to_owned());
            opts.print_eval = false;
            opts.exec_argv.push(text.into_owned());
        } else if text.starts_with("--max-old-space-size=")
            || text.starts_with("--max-semi-space-size=")
            || text.starts_with("--stack-trace-limit=")
            || text == "--perf-basic-prof"
        {
            opts.exec_argv.push(text.into_owned());
            opts.v8_flags.push(arg.to_string_lossy().into_owned());
        } else if matches!(
            text.as_ref(),
            "--no-deprecation" | "--no-warnings" | "--expose-gc" | "--expose_gc"
        ) {
            if matches!(text.as_ref(), "--expose-gc" | "--expose_gc") {
                opts.v8_flags.push("--expose-gc".into());
            }
            opts.exec_argv.push(text.into_owned());
        } else if text == "--allow-natives-syntax" {
            opts.v8_flags.push(text.clone().into_owned());
            opts.exec_argv.push(text.into_owned());
        } else if text == "--max-old-space-size" || text == "--max-semi-space-size" {
            let Some(val) = args.next() else {
                return Err(format!("{text} requires an argument"));
            };
            let val = val.to_string_lossy().into_owned();
            opts.v8_flags.push(format!("{text}={val}"));
            opts.exec_argv.push(text.into_owned());
            opts.exec_argv.push(val);
        } else {
            parsing_flags = false;
            if opts.eval_code.is_none() {
                opts.script = Some(arg);
            } else {
                opts.rest.push(arg);
            }
        }
    }
    Ok((executable, opts))
}

pub(crate) struct Runtime {
    array_buffer_bytes: array_buffer_memory::Counter,
    start: Instant,
    time_origin: f64,
    timers: builtins::timers::Deadlines,
    rejections: Vec<UnhandledRejection>,
    handled_rejections: Vec<(Global<v8::Promise>, Global<Value>)>,
    io: async_jobs::Jobs,
    files: builtins::fs::Files,
    fetch: builtins::fetch::Fetch,
    servers: builtins::serve::Servers,
    web: builtins::web::Web,
    vm: builtins::vm::Vm,
    workers: builtins::worker_threads::Workers,
    process_io: builtins::process_io::ProcessIo,
    crypto: builtins::crypto::Crypto,
    dgram: builtins::net::dgram::Dgram,
    dns: builtins::net::dns::Dns,
    net: builtins::net::Net,
    http2: builtins::http2::Sessions,
    zlib: builtins::zlib::Zlib,
    modules: esm::Modules,
    children: std::collections::HashMap<u32, subprocess::Process>,
    next_child_id: u32,
    pub(crate) abort_on_uncaught_exception: bool,
    pub(crate) expose_internals: bool,
    pub(crate) exec_argv: Vec<String>,
    pub(crate) is_main_thread: bool,
    pub(crate) thread_id: u32,
    pub(crate) worker_exit_code: Option<u8>,
    pub(crate) worker_control: Option<std::sync::Arc<builtins::worker_threads::WorkerControl>>,
    #[cfg(unix)]
    umask: libc::mode_t,
}

struct UnhandledRejection {
    promise: Global<v8::Promise>,
    reason: Global<Value>,
    context: Global<Value>,
}

pub(crate) fn abort_uncaught() -> ! {
    #[cfg(windows)]
    std::process::exit(0x80000003u32 as i32);
    #[cfg(not(windows))]
    std::process::abort();
}

pub(crate) enum Eval {
    CommonJs(String),
    Module(String),
}

pub(crate) fn run_isolate(
    argv: Vec<String>,
    eval: Option<Eval>,
    abort_on_uncaught: bool,
    expose_internals: bool,
    exec_argv: Vec<String>,
    is_main_thread: bool,
    thread_id: u32,
    worker_control: Option<std::sync::Arc<builtins::worker_threads::WorkerControl>>,
) -> (u8, Option<builtins::worker_threads::WorkerError>) {
    #[cfg(unix)]
    let umask = unsafe {
        let mask = libc::umask(0);
        libc::umask(mask);
        mask
    };
    let array_buffer_bytes = array_buffer_memory::Counter::default();
    let mut engine = deno_core::JsRuntime::new(deno_core::RuntimeOptions {
        create_params: Some(
            v8::CreateParams::default()
                .array_buffer_allocator(array_buffer_memory::allocator(&array_buffer_bytes)),
        ),
        ..Default::default()
    });
    let context = engine.main_context();
    // The engine owns this isolate; Oden enters it on the same thread.
    let mut isolate =
        unsafe { v8::Isolate::from_raw_isolate_ptr(engine.v8_isolate().as_raw_isolate_ptr()) };
    if let Some(ref control) = worker_control {
        control.set_handle(isolate.thread_safe_handle());
        if control.is_terminated() {
            return (1, None);
        }
    }
    isolate.set_microtasks_policy(v8::MicrotasksPolicy::Explicit);
    isolate.set_capture_stack_trace_for_uncaught_exceptions(true, 10);
    isolate.set_promise_reject_callback(on_rejection);
    isolate.set_host_import_module_dynamically_callback(esm::dynamic_import);
    isolate.set_host_import_module_with_phase_dynamically_callback(
        |scope, options, referrer, specifier, phase, attributes| {
            if phase != v8::ModuleImportPhase::kEvaluation {
                throw_error(scope, "Unsupported dynamic import phase");
                return None;
            }
            esm::dynamic_import(scope, options, referrer, specifier, attributes)
        },
    );
    isolate.set_host_initialize_import_meta_object_callback(esm::initialize_import_meta);
    let io = match async_jobs::Jobs::new() {
        Ok(io) => io,
        Err(error) => {
            let msg = error.to_string();
            eprintln!("oden3: {msg}");
            return (
                1,
                Some(builtins::worker_threads::WorkerError::from_message(msg)),
            );
        }
    };
    let handle = io.handle();
    let _guard = handle.enter();
    let exec_args = exec_argv.clone();
    isolate.set_slot(Runtime {
        array_buffer_bytes,
        start: Instant::now(),
        time_origin: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |elapsed| elapsed.as_secs_f64() * 1000.0),
        timers: Default::default(),
        rejections: Vec::new(),
        handled_rejections: Vec::new(),
        io,
        files: Default::default(),
        fetch: Default::default(),
        servers: Default::default(),
        web: Default::default(),
        vm: Default::default(),
        workers: Default::default(),
        crypto: Default::default(),
        dgram: Default::default(),
        dns: Default::default(),
        net: Default::default(),
        http2: Default::default(),
        process_io: Default::default(),
        zlib: Default::default(),
        modules: esm::Modules::default(),
        children: Default::default(),
        next_child_id: 0,
        abort_on_uncaught_exception: abort_on_uncaught,
        expose_internals,
        exec_argv,
        is_main_thread,
        thread_id,
        worker_exit_code: None,
        worker_control: worker_control.clone(),
        #[cfg(unix)]
        umask,
    });

    v8::scope!(let scope, &mut isolate);
    let context = Local::new(scope, context);
    let scope = &mut v8::ContextScope::new(scope, context);
    v8::tc_scope!(let scope, scope);
    let result = run(scope, &argv, &exec_args, eval.as_ref());
    builtins::napi::finalize_addons(scope);
    match result {
        Some(code) => (code, None),
        None => {
            if let Some(code) = scope.get_slot::<Runtime>().and_then(|r| r.worker_exit_code) {
                return (code, None);
            }
            if worker_control.as_ref().is_some_and(|c| c.is_terminated()) {
                return (1, None);
            }
            if let Some(message) = scope.message()
                && let Some(line) = message.get_line_number(scope)
                && let Some(file) = message.get_script_resource_name(scope)
            {
                eprintln!("{}:{line}", file.to_rust_string_lossy(scope));
            }
            let worker_error = scope.exception().and_then(|error| {
                let text = format_error(scope, error);
                eprintln!("{text}");
                (!is_main_thread)
                    .then(|| builtins::worker_threads::WorkerError::capture(scope, error, text))
            });
            if scope.get_slot::<Runtime>().is_some_and(|runtime| {
                runtime.is_main_thread && runtime.abort_on_uncaught_exception
            }) {
                abort_uncaught();
            }
            (1, worker_error)
        }
    }
}

fn is_test_cli(arg: &str) -> bool {
    arg == "--test" || arg.starts_with("--test-")
}

fn main() -> ExitCode {
    let (executable, opts) = match parse_cli(std::env::args_os()) {
        Ok(parsed) => parsed,
        Err(error) => {
            eprintln!("oden3: {error}");
            return ExitCode::from(1);
        }
    };
    for (path, optional) in &opts.env_files {
        match std::fs::read_to_string(path) {
            Ok(source) => dotenv::parse(&source, |name, value| {
                if std::env::var_os(name).is_none() {
                    // SAFETY: no other threads exist before the runtime starts.
                    unsafe { std::env::set_var(name, value) };
                }
            }),
            Err(_) if *optional => {}
            Err(_) => {
                eprintln!("oden3: {path}: not found");
                return ExitCode::from(9);
            }
        }
    }
    if let Some(name) = opts.package_run {
        initialize_v8();
        return ExitCode::from(cli::run_package_script(
            name.as_deref(),
            opts.rest.into_iter(),
        ));
    }
    if opts.eval_module && opts.print_eval {
        eprintln!("oden3: --print cannot be used with ESM input");
        return ExitCode::from(1);
    }
    let exec_path = std::env::current_exe().unwrap_or_else(|_| executable.into());
    let mut argv = vec![exec_path.to_string_lossy().into_owned()];
    if opts.eval_code.is_none() {
        let Some(script) = opts.script else {
            eprintln!("Usage: oden3 [options] <script.js> [args...]");
            return ExitCode::from(1);
        };
        let script = if script.to_str().is_some_and(is_test_cli) {
            script.into()
        } else {
            let looks_like_flag = script
                .to_str()
                .is_some_and(|script| script.starts_with('-'));
            match std::path::absolute(script).and_then(|path| {
                if looks_like_flag {
                    canonical_path(&path)
                } else {
                    Ok(path)
                }
            }) {
                Ok(script) => script,
                Err(error) => {
                    eprintln!("oden3: {error}");
                    return ExitCode::from(1);
                }
            }
        };
        argv.push(script.to_string_lossy().into_owned());
    }
    argv.extend(
        opts.rest
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned()),
    );

    if !opts.v8_flags.is_empty() {
        v8::V8::set_flags_from_string(&opts.v8_flags.join(" "));
    }
    initialize_v8();
    let (code, _) = run_isolate(
        argv,
        opts.eval_code.map(if opts.eval_module {
            Eval::Module
        } else {
            Eval::CommonJs
        }),
        opts.abort_on_uncaught_exception,
        opts.expose_internals,
        opts.exec_argv,
        true,
        0,
        None,
    );
    ExitCode::from(code)
}

fn initialize_v8() {
    deno_core::JsRuntime::init_platform(Some(v8::new_default_platform(0, false).make_shared()));
}

fn run(
    scope: &mut PinScope<'_, '_>,
    argv: &[String],
    exec_args: &[String],
    eval: Option<&Eval>,
) -> Option<u8> {
    let entry = argv.get(1).map(String::as_str).unwrap_or("[eval]");
    let init = run_script(scope, runtime_js!("bootstrap.js"), "oden3:bootstrap")?;
    let init = Local::<v8::Function>::try_from(init).ok()?;
    let builtins = run_script(scope, runtime_js!("builtins.js"), "oden3:builtins")?;
    let test_builtin = run_script(
        scope,
        runtime_js!("test_builtin.js"),
        "node:internal/test_runner/oden3",
    )?;
    let child_process = run_script(
        scope,
        runtime_js!("child_process.js"),
        "oden3:child_process",
    )?;
    let web = run_script(scope, runtime_js!("web.js"), "oden3:web")?;
    let streams = run_script(scope, runtime_js!("web_streams.js"), "oden3:streams")?;
    let fetch = run_script(scope, runtime_js!("fetch.js"), "oden3:fetch")?;
    let serve = run_script(scope, runtime_js!("serve.js"), "oden3:serve")?;
    let node_streams = run_script(scope, runtime_js!("node_streams.js"), "oden3:node-streams")?;
    let compression_crypto = run_script(
        scope,
        runtime_js!("compression_crypto.js"),
        "oden3:compression-crypto",
    )?;
    let async_hooks = run_script(scope, runtime_js!("async_hooks.js"), "oden3:async_hooks")?;
    let diagnostics_channel = run_script(
        scope,
        runtime_js!("diagnostics_channel.js"),
        "oden3:diagnostics_channel",
    )?;
    let network = run_script(scope, runtime_js!("network.js"), "oden3:network")?;
    let http = run_script(scope, runtime_js!("http.js"), "oden3:http")?;
    let host = v8::Function::new(scope, host::dispatch)?;
    let addon_loader = v8::Function::new(scope, builtins::napi::open_addon)?;
    let has_preloads = exec_args
        .iter()
        .any(|arg| arg == "-r" || arg == "--require" || arg.starts_with("--require="));
    let argv: Vec<_> = argv.iter().map(|arg| js_string(scope, arg)).collect();
    let js_argv = v8::Array::new_with_elements(scope, &argv);
    let exec_args: Vec<_> = exec_args.iter().map(|arg| js_string(scope, arg)).collect();
    let js_exec_args = v8::Array::new_with_elements(scope, &exec_args);
    let nil = v8::undefined(scope).into();
    let step = Local::<v8::Function>::try_from(init.call(
        scope,
        nil,
        &[
            host.into(),
            js_argv.into(),
            builtins,
            test_builtin,
            child_process,
            web,
            streams,
            fetch,
            node_streams,
            compression_crypto,
            async_hooks,
            http,
            js_exec_args.into(),
            serve,
            network,
            addon_loader.into(),
            diagnostics_channel,
        ],
    )?)
    .ok()?;
    esm::install(scope, step);
    if let Some(preload) = std::env::var_os("ODEN3_PRELOAD") {
        let operation = js_string(scope, "preload");
        let preload = js_string(scope, &preload.to_string_lossy());
        step.call(scope, nil, &[operation, preload])?;
    }
    if has_preloads {
        let operation = js_string(scope, "requirePreloads");
        step.call(scope, nil, &[operation])?;
    }
    let mut entry_promise = if let Some(Eval::Module(code)) = eval {
        let name = std::env::current_dir().ok()?.join("[eval1]");
        Some(esm::run_eval(scope, &name.to_string_lossy(), code)?)
    } else if let Some(Eval::CommonJs(code)) = eval {
        let operation = js_string(scope, "eval");
        let code = js_string(scope, code);
        if let Some(status) = run_entry_step(scope, step, nil, &[operation, code], "") {
            return status;
        }
        None
    } else if scope.get_slot::<Runtime>()?.is_main_thread && is_test_cli(entry) {
        let op = js_string(scope, "testCLI");
        Some(Local::<v8::Promise>::try_from(step.call(scope, nil, &[op])?).ok()?)
    } else if scope.get_slot::<Runtime>()?.is_main_thread {
        let op = js_string(scope, "resolveEntry");
        let entry = step.call(scope, nil, &[op])?.to_rust_string_lossy(scope);
        if esm::is_module(scope, &entry)? {
            Some(esm::run_entry(scope, &entry)?)
        } else {
            let op = js_string(scope, "entry");
            if let Some(status) = run_entry_step(scope, step, nil, &[op], "") {
                return status;
            }
            None
        }
    } else if esm::is_module(scope, entry)? {
        Some(esm::run_entry(scope, entry)?)
    } else {
        let entry = js_string(scope, "entry");
        if let Some(status) = run_entry_step(scope, step, nil, &[entry], "") {
            return status;
        }
        None
    };
    if let Some(promise) = entry_promise {
        promise.mark_as_handled();
        let promise = Global::new(scope, promise);
        scope
            .get_slot_mut::<Runtime>()?
            .rejections
            .retain(|queued| queued.promise != promise);
    }
    let ticks = js_string(scope, "ticks");
    let timers = js_string(scope, "timers");
    let before_exit = js_string(scope, "beforeExit");
    let exit = js_string(scope, "exit");
    let entry_rejection = js_string(scope, "entryRejection");
    let fatal_exit = js_string(scope, "fatalExit");
    let rejection = js_string(scope, "rejection");
    let rejection_handled = js_string(scope, "rejectionHandled");
    let destroy = js_string(scope, "destroyAsyncResources");
    let platform = v8::V8::get_current_platform();
    let mut emitted_before_exit = false;
    loop {
        if scope
            .get_slot::<Runtime>()
            .and_then(|r| r.worker_control.as_ref())
            .is_some_and(|c| c.is_terminated())
        {
            return Some(1);
        }
        v8::scope!(let scope, scope);
        loop {
            let ran_task = v8::Platform::pump_message_loop(&platform, scope, false);
            if ran_task {
                scope.get_slot_mut::<Runtime>().unwrap().io.poll();
            }
            {
                v8::tc_scope!(let scope, scope);
                if step.call(scope, nil, &[ticks]).is_none() {
                    let error = scope.exception()?;
                    let runtime = scope.get_slot::<Runtime>().unwrap();
                    if runtime.is_main_thread
                        && !runtime.abort_on_uncaught_exception
                        && report_tick_error(scope, error).is_some()
                    {
                        return Some(1);
                    }
                    scope.rethrow();
                    return None;
                }
            }
            scope.perform_microtask_checkpoint();
            if !step.call(scope, nil, &[])?.is_true() && !ran_task {
                break;
            }
        }
        if let Some(promise) = entry_promise
            && promise.state() == v8::PromiseState::Rejected
        {
            entry_promise = None;
            let error = promise.result(scope);
            if !scope.get_slot::<Runtime>()?.is_main_thread {
                scope.throw_exception(error);
                return None;
            }
            if let Some(status) = run_entry_step(scope, step, nil, &[entry_rejection, error], "") {
                return status;
            }
            continue;
        }
        let had_rejections = !scope.get_slot::<Runtime>()?.rejections.is_empty();
        while !scope.get_slot::<Runtime>().unwrap().rejections.is_empty() {
            let UnhandledRejection {
                promise,
                reason,
                context,
            } = scope
                .get_slot_mut::<Runtime>()
                .unwrap()
                .rejections
                .remove(0);
            let promise = Local::new(scope, promise);
            let reason = Local::new(scope, reason);
            let context = Local::new(scope, context);
            if step
                .call(scope, nil, &[rejection, reason, promise.into(), context])?
                .is_true()
            {
                continue;
            }
            if !scope.get_slot::<Runtime>()?.is_main_thread {
                eprint!("Unhandled promise rejection: ");
                report_error(scope, reason);
                return Some(1);
            }
            if let Some(status) = run_entry_step(
                scope,
                step,
                nil,
                &[entry_rejection, reason],
                "Unhandled promise rejection: ",
            ) {
                return status;
            }
        }
        let handled =
            std::mem::take(&mut scope.get_slot_mut::<Runtime>().unwrap().handled_rejections);
        if !handled.is_empty() {
            for (promise, reason) in handled {
                let promise = Local::new(scope, promise);
                let reason = Local::new(scope, reason);
                step.call(scope, nil, &[rejection_handled, reason, promise.into()])?;
            }
            continue;
        }
        if had_rejections || step.call(scope, nil, &[destroy])?.is_true() {
            continue;
        }

        if let Some(completion) = scope.get_slot_mut::<Runtime>().unwrap().io.ready() {
            completion.resolve(scope)?;
            emitted_before_exit = false;
            continue;
        }
        let has_io = scope.get_slot::<Runtime>().unwrap().io.is_pending();
        let wasm_pending = scope.has_pending_background_tasks();
        let has_work = v8::Boolean::new(scope, has_io || wasm_pending).into();
        let delay = step
            .call(scope, nil, &[timers, has_work])?
            .integer_value(scope)?;
        if delay == 0 {
            emitted_before_exit = false;
            continue;
        }
        let is_worker = !scope.get_slot::<Runtime>().unwrap().is_main_thread;
        let timeout = (delay > 0).then(|| Duration::from_millis(delay as u64));
        let timeout = if wasm_pending {
            Some(timeout.map_or(Duration::from_millis(5), |d| {
                d.min(Duration::from_millis(5))
            }))
        } else {
            timeout
        };
        let io = &mut scope.get_slot_mut::<Runtime>().unwrap().io;
        if io.is_pending() || (timeout.is_some() && io.is_any_pending()) {
            let io_timeout = if is_worker {
                Some(timeout.map_or(Duration::from_millis(20), |t| {
                    t.min(Duration::from_millis(20))
                }))
            } else {
                timeout
            };
            if let Some(completion) = io.wait(io_timeout) {
                completion.resolve(scope)?;
                emitted_before_exit = false;
            }
        } else if let Some(timeout) = timeout {
            let sleep_dur = if is_worker {
                timeout.min(Duration::from_millis(20))
            } else {
                timeout
            };
            std::thread::sleep(sleep_dur);
        } else {
            if !emitted_before_exit {
                let failed = {
                    v8::tc_scope!(let scope, scope);
                    if step.call(scope, nil, &[before_exit]).is_some() {
                        false
                    } else {
                        let error = scope.exception()?;
                        let runtime = scope.get_slot::<Runtime>()?;
                        if !runtime.is_main_thread || runtime.abort_on_uncaught_exception {
                            scope.rethrow();
                            return None;
                        }
                        report_error(scope, error);
                        true
                    }
                };
                if failed {
                    return Some(step.call(scope, nil, &[fatal_exit])?.uint32_value(scope)? as u8);
                }
                emitted_before_exit = true;
                continue;
            }
            if entry_promise.is_some_and(|promise| promise.state() == v8::PromiseState::Pending) {
                eprintln!("Unsettled top-level await in {entry}");
                return Some(13);
            }
            return Some(step.call(scope, nil, &[exit])?.uint32_value(scope)? as u8);
        }
    }
}

pub fn js_string<'s>(scope: &mut PinScope<'s, '_>, text: &str) -> Local<'s, Value> {
    v8::String::new(scope, text)
        .map(Into::into)
        .unwrap_or_else(|| throw_error(scope, "String is too large"))
}

pub fn throw_error<'s>(scope: &mut PinScope<'s, '_>, text: &str) -> Local<'s, Value> {
    let message = v8::String::new(scope, text).unwrap();
    let error = v8::Exception::error(scope, message);
    scope.throw_exception(error)
}

pub fn origin<'s>(
    scope: &mut PinScope<'s, '_>,
    filename: &str,
    is_module: bool,
) -> Option<v8::ScriptOrigin<'s>> {
    let name = v8::String::new(scope, filename)?;
    Some(v8::ScriptOrigin::new(
        scope,
        name.into(),
        0,
        0,
        false,
        0,
        None,
        false,
        false,
        is_module,
        None,
    ))
}

fn run_script<'s>(
    scope: &mut PinScope<'s, '_>,
    source: &str,
    filename: &str,
) -> Option<Local<'s, Value>> {
    let source = v8::String::new(scope, source)?;
    let origin = origin(scope, filename, false)?;
    v8::Script::compile(scope, source, Some(&origin))?.run(scope)
}

fn format_error(scope: &mut PinScope<'_, '_>, error: Local<Value>) -> String {
    v8::tc_scope!(let scope, scope);
    let key = js_string(scope, "stack");
    let display = Local::<v8::Object>::try_from(error)
        .ok()
        .and_then(|object| object.get(scope, key))
        .filter(|stack| stack.is_string())
        .unwrap_or(error);
    display
        .to_string(scope)
        .map(|text| text.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "<exception could not be displayed>".into())
}

fn report_error(scope: &mut PinScope<'_, '_>, error: Local<Value>) {
    eprintln!("{}", format_error(scope, error));
}

fn run_entry_step<'s>(
    scope: &mut PinScope<'s, '_>,
    step: Local<'s, v8::Function>,
    receiver: Local<'s, Value>,
    args: &[Local<'s, Value>],
    prefix: &str,
) -> Option<Option<u8>> {
    let error = {
        v8::tc_scope!(let scope, scope);
        if step.call(scope, receiver, args).is_some() {
            return None;
        }
        let runtime = scope.get_slot::<Runtime>()?;
        if !runtime.is_main_thread
            || runtime.abort_on_uncaught_exception
            || scope.is_execution_terminating()
        {
            scope.rethrow();
            return Some(None);
        }
        let error = scope.exception()?;
        if let Some(message) = scope.message()
            && let Some(line) = message.get_line_number(scope)
            && let Some(file) = message.get_script_resource_name(scope)
        {
            eprintln!("{}:{line}", file.to_rust_string_lossy(scope));
        }
        format_error(scope, error)
    };
    eprintln!("{prefix}{error}");
    let fatal = js_string(scope, "fatalExit");
    Some(
        step.call(scope, receiver, &[fatal])
            .and_then(|status| status.uint32_value(scope))
            .map(|status| status as u8),
    )
}

fn report_tick_error(scope: &mut PinScope<'_, '_>, error: Local<Value>) -> Option<()> {
    let trace = v8::Exception::get_stack_trace(scope, error)?;
    if trace.get_frame_count() == 0 {
        return None;
    }
    let frame = trace.get_frame(scope, 0)?;
    let file = frame.get_script_name(scope)?.to_rust_string_lossy(scope);
    if file.starts_with("oden3:") {
        return None;
    }
    let source = frame.get_script_source(scope)?.to_rust_string_lossy(scope);
    let line = frame.get_line_number();
    let column = frame.get_column();
    let line_source = source.lines().nth(line.checked_sub(1)?)?;
    if column == 0 || column > line_source.encode_utf16().count() + 1 {
        return None;
    }
    let stack = format_error(scope, error);
    eprintln!("{file}:{line}");
    eprintln!("{line_source}");
    let indent: String = line_source
        .encode_utf16()
        .take(column - 1)
        .map(|unit| if unit == 9 { '\t' } else { ' ' })
        .collect();
    eprintln!("{indent}^");
    eprintln!();
    for line in stack.lines() {
        if line.trim_start().starts_with("at ") && line.contains("oden3:bootstrap:") {
            if let Some(location) = line
                .split_once("oden3:bootstrap:")
                .map(|(_, location)| location.trim_end_matches(')'))
            {
                eprintln!(
                    "    at process.processTicksAndRejections (node:internal/process/task_queues:{location})"
                );
            }
            break;
        }
        eprintln!("{line}");
    }
    eprintln!(
        "\nNode.js compatibility runtime (oden3 {})",
        env!("CARGO_PKG_VERSION")
    );
    Some(())
}

extern "C" fn on_rejection(message: v8::PromiseRejectMessage) {
    v8::callback_scope!(unsafe scope, &message);
    let promise = message.get_promise();
    match message.get_event() {
        v8::PromiseRejectEvent::PromiseRejectWithNoHandler => {
            let promise = Global::new(scope, promise);
            if let Some(value) = message.get_value() {
                let reason = Global::new(scope, value);
                let context = Global::new(scope, scope.get_continuation_preserved_embedder_data());
                scope
                    .get_slot_mut::<Runtime>()
                    .unwrap()
                    .rejections
                    .push(UnhandledRejection {
                        promise,
                        reason,
                        context,
                    });
            }
        }
        v8::PromiseRejectEvent::PromiseHandlerAddedAfterReject => {
            let reason = Global::new(scope, promise.result(scope));
            let promise = Global::new(scope, promise);
            let runtime = scope.get_slot_mut::<Runtime>().unwrap();
            let queued = runtime.rejections.len();
            runtime
                .rejections
                .retain(|rejection| rejection.promise != promise);
            if runtime.rejections.len() == queued {
                runtime.handled_rejections.push((promise, reason));
            }
        }
        _ => {}
    }
}
