use crate::{Runtime, js_string, origin, subprocess, throw_error};
use std::{
    fs,
    io::{self, Write},
};
use v8::{Local, PinScope, Value};

pub(crate) const NODE_VERSION: &str = "22.14.0";
const NODE_MODULE_VERSION: u32 = 127;

fn is_util_type(name: &str, value: Local<Value>) -> bool {
    match name {
        "isAnyArrayBuffer" => value.is_array_buffer() || value.is_shared_array_buffer(),
        "isArrayBuffer" => value.is_array_buffer(),
        "isArrayBufferView" => value.is_array_buffer_view(),
        "isArgumentsObject" => value.is_arguments_object(),
        "isAsyncFunction" => value.is_async_function(),
        "isBigInt64Array" => value.is_big_int64_array(),
        "isBigIntObject" => value.is_big_int_object(),
        "isBigUint64Array" => value.is_big_uint64_array(),
        "isBooleanObject" => value.is_boolean_object(),
        "isBoxedPrimitive" => {
            value.is_big_int_object()
                || value.is_boolean_object()
                || value.is_number_object()
                || value.is_string_object()
                || value.is_symbol_object()
        }
        "isDataView" => value.is_data_view(),
        "isDate" => value.is_date(),
        "isFloat16Array" => value.is_float16_array(),
        "isFloat32Array" => value.is_float32_array(),
        "isFloat64Array" => value.is_float64_array(),
        "isGeneratorFunction" => value.is_generator_function(),
        "isGeneratorObject" => value.is_generator_object(),
        "isInt8Array" => value.is_int8_array(),
        "isInt16Array" => value.is_int16_array(),
        "isInt32Array" => value.is_int32_array(),
        "isMap" => value.is_map(),
        "isMapIterator" => value.is_map_iterator(),
        "isModuleNamespaceObject" => value.is_module_namespace_object(),
        "isNativeError" => value.is_native_error(),
        "isNumberObject" => value.is_number_object(),
        "isPromise" => value.is_promise(),
        "isProxy" => value.is_proxy(),
        "isRegExp" => value.is_reg_exp(),
        "isSet" => value.is_set(),
        "isSetIterator" => value.is_set_iterator(),
        "isSharedArrayBuffer" => value.is_shared_array_buffer(),
        "isStringObject" => value.is_string_object(),
        "isSymbolObject" => value.is_symbol_object(),
        "isTypedArray" => value.is_typed_array(),
        "isUint8Array" => value.is_uint8_array(),
        "isUint8ClampedArray" => value.is_uint8_clamped_array(),
        "isUint16Array" => value.is_uint16_array(),
        "isUint32Array" => value.is_uint32_array(),
        "isWeakMap" => value.is_weak_map(),
        "isWeakSet" => value.is_weak_set(),
        "isExternal" => value.is_external(),
        _ => false,
    }
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut returned: v8::ReturnValue<'_, Value>,
) {
    if let Some(value) = invoke(scope, &args) {
        returned.set(value);
    }
}

fn invoke<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    if let Ok(text) = Local::<v8::String>::try_from(args.get(0))
        && text.is_onebyte()
    {
        let view = v8::ValueView::new(scope, text);
        if let v8::ValueViewData::OneByte(b"serve") = view.data() {
            drop(view);
            return crate::builtins::serve::dispatch(scope, args);
        }
    }
    let op = string(scope, args.get(0))?;
    let value = args.get(1);
    let result = match op.as_str() {
        "buffer" => return crate::builtins::buffer::dispatch(scope, args),
        "crypto" => return crate::builtins::crypto::dispatch(scope, args),
        "dgram" => return crate::builtins::net::dgram::dispatch(scope, args),
        "dns" => return crate::builtins::net::dns::dispatch(scope, args),
        "fetch" => return crate::builtins::fetch::dispatch(scope, args),
        "fs" => return crate::builtins::fs::dispatch(scope, args),
        "http" => return crate::builtins::http::dispatch(scope, args),
        "http2" => return crate::builtins::http2::dispatch(scope, args),
        "net" => return crate::builtins::net::dispatch(scope, args),
        "path" => return crate::builtins::path::dispatch(scope, args),
        "processIo" => return crate::builtins::process_io::dispatch(scope, args),
        "querystring" => return crate::builtins::querystring::dispatch(scope, args),
        "resolveModule" => return crate::builtins::resolver::dispatch(scope, args),
        "serve" => return crate::builtins::serve::dispatch(scope, args),
        "stream" => return crate::builtins::stream::dispatch(scope, args),
        "stringDecoder" => return crate::builtins::string_decoder::dispatch(scope, args),
        "stripTypeScript" => return crate::typescript::strip(scope, args),
        "cjsLexerSource" => js_string(scope, runtime_js!("cjs_lexer.js")),
        "detectModule" => {
            let name = string(scope, value)?;
            let source = Local::<v8::String>::try_from(args.get(2)).ok()?;
            v8::tc_scope!(let scope, scope);
            let is_module = if compile_commonjs(scope, &name, source).is_some() {
                false
            } else {
                scope.reset();
                crate::esm::detect_module(scope, &name, source)?
            };
            return Some(v8::Boolean::new(scope, is_module).into());
        }
        "requireModule" => {
            let name = string(scope, value)?;
            let descriptor = Local::<v8::Object>::try_from(args.get(2)).ok()?;
            return crate::esm::require_module(scope, &name, descriptor);
        }
        "timer" => return crate::builtins::timers::dispatch(scope, args),
        "url" => return crate::builtins::url::dispatch(scope, args),
        "util" => return crate::builtins::util::dispatch(scope, args),
        "vm" => return crate::builtins::vm::dispatch(scope, args),
        "web" => return crate::builtins::web::dispatch(scope, args),
        "workerThreads" => return crate::builtins::worker_threads::dispatch(scope, args),
        "zlib" => return crate::builtins::zlib::dispatch(scope, args),
        "getAsyncContext" => scope.get_continuation_preserved_embedder_data(),
        "setAsyncContext" => {
            scope.set_continuation_preserved_embedder_data(value);
            return None;
        }
        "setPromiseHooks" => {
            let [init, before, after, resolve] =
                [1, 2, 3, 4].map(|index| Local::<v8::Function>::try_from(args.get(index)).ok());
            scope.set_promise_hooks(init, before, after, resolve);
            return None;
        }
        "queueMicrotask" => {
            scope.enqueue_microtask(value.try_into().ok()?);
            return None;
        }
        "processVersion" => js_string(scope, NODE_VERSION),
        "nodeModuleVersion" => v8::Integer::new_from_unsigned(scope, NODE_MODULE_VERSION).into(),
        "cpuUsage" => match crate::host_resources::cpu_usage() {
            Ok((user, system)) => {
                let user = v8::Number::new(scope, user).into();
                let system = v8::Number::new(scope, system).into();
                v8::Array::new_with_elements(scope, &[user, system]).into()
            }
            Err(error) => return resource_error(scope, "cpuUsage", error),
        },
        "memory" => {
            let kind = string(scope, value)?;
            v8::Number::new(scope, crate::host_resources::memory(&kind) as f64).into()
        }
        "priority" => {
            let pid = value.int32_value(scope)?;
            let requested = args.get(2);
            let priority = if requested.is_undefined() {
                None
            } else {
                Some(requested.int32_value(scope)?)
            };
            match crate::host_resources::priority(pid, priority) {
                Ok(value) => v8::Integer::new(scope, value).into(),
                Err(error) => {
                    return resource_error(
                        scope,
                        if priority.is_some() {
                            "uv_os_setpriority"
                        } else {
                            "uv_os_getpriority"
                        },
                        error,
                    );
                }
            }
        }
        "utilType" => {
            let name = string(scope, value)?;
            v8::Boolean::new(scope, is_util_type(&name, args.get(2))).into()
        }
        "parseEnv" => {
            let source = string(scope, value)?;
            let result = v8::Object::new(scope);
            crate::dotenv::parse(&source, |name, value| {
                if let (Some(name), Some(value)) =
                    (v8::String::new(scope, name), v8::String::new(scope, value))
                {
                    result.create_data_property(scope, name.into(), value.into());
                }
            });
            result.into()
        }
        "uptime" => {
            let elapsed = scope.get_slot::<Runtime>()?.start.elapsed();
            v8::Number::new(scope, elapsed.as_secs_f64()).into()
        }
        "timeOrigin" => {
            let origin = scope.get_slot::<Runtime>()?.time_origin;
            v8::Number::new(scope, origin).into()
        }
        "isatty" => {
            let fd = value.uint32_value(scope)?;
            let is_terminal = scope.get_slot::<Runtime>()?.files.is_terminal(fd);
            v8::Boolean::new(scope, is_terminal).into()
        }
        "hrtime" => {
            let elapsed = scope.get_slot::<Runtime>()?.start.elapsed();
            let mut seconds = elapsed.as_secs() as f64;
            let mut nanos = f64::from(elapsed.subsec_nanos());
            if let Ok(time) = Local::<v8::Object>::try_from(value) {
                seconds -= time.get_index(scope, 0)?.number_value(scope)?;
                nanos -= time.get_index(scope, 1)?.number_value(scope)?;
                if nanos < 0.0 {
                    seconds -= 1.0;
                    nanos += 1_000_000_000.0;
                }
            }
            let parts = [seconds, nanos].map(|part| v8::Number::new(scope, part).into());
            v8::Array::new_with_elements(scope, &parts).into()
        }
        "clockNs" => {
            let elapsed = scope.get_slot::<Runtime>()?.start.elapsed().as_nanos();
            v8::BigInt::new_from_u64(scope, elapsed as u64).into()
        }
        "fsRequestCount" => {
            let count = scope.get_slot::<Runtime>()?.io.len();
            v8::Integer::new_from_unsigned(scope, count as u32).into()
        }
        "exit" => {
            let code = value.int32_value(scope)?.rem_euclid(256);
            if scope.get_slot::<Runtime>()?.is_main_thread {
                std::process::exit(code);
            }
            if let Some(runtime) = scope.get_slot_mut::<Runtime>() {
                runtime.worker_exit_code = Some(code as u8);
            }
            scope.terminate_execution();
            return None;
        }
        "abort" => {
            let mut stderr = io::stderr().lock();
            let _ = writeln!(stderr, "----- Native stack trace -----");
            let _ = writeln!(stderr);
            let _ = writeln!(stderr, "----- JavaScript stack trace -----");
            if let Some(trace) = v8::StackTrace::current_stack_trace(scope, 10) {
                for i in 0..trace.get_frame_count() {
                    if let Some(frame) = trace.get_frame(scope, i) {
                        let script = frame
                            .get_script_name(scope)
                            .map(|s| s.to_rust_string_lossy(scope))
                            .unwrap_or_else(|| "<anonymous>".into());
                        let func = frame
                            .get_function_name(scope)
                            .map(|s| s.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                        let line = frame.get_line_number();
                        let col = frame.get_column();
                        if func.is_empty() {
                            let _ = writeln!(stderr, "{}: {script}:{line}:{col}", i + 1);
                        } else {
                            let _ = writeln!(stderr, "{}: {func} ({script}:{line}:{col})", i + 1);
                        }
                    }
                }
            }
            let _ = stderr.flush();
            drop(stderr);
            #[cfg(windows)]
            std::process::exit(134);
            #[cfg(not(windows))]
            std::process::abort();
        }
        "causeSegfault" => {
            #[cfg(unix)]
            unsafe {
                libc::signal(libc::SIGSEGV, libc::SIG_DFL);
                libc::raise(libc::SIGSEGV);
            }
            std::process::abort();
        }
        "execArgv" => {
            let args: Vec<_> = scope
                .get_slot::<Runtime>()?
                .exec_argv
                .clone()
                .into_iter()
                .map(|arg| js_string(scope, &arg))
                .collect();
            v8::Array::new_with_elements(scope, &args).into()
        }
        "exposeInternals" => {
            let exposed = scope.get_slot::<Runtime>()?.expose_internals;
            v8::Boolean::new(scope, exposed).into()
        }
        "endianness" => js_string(
            scope,
            if cfg!(target_endian = "little") {
                "LE"
            } else {
                "BE"
            },
        ),
        "pid" => v8::Integer::new_from_unsigned(scope, std::process::id()).into(),
        "signals" => {
            #[cfg(unix)]
            let signals = crate::posix_process::SIGNALS;
            #[cfg(not(unix))]
            let signals: &[(&str, i32)] = &[
                ("SIGHUP", 1),
                ("SIGINT", 2),
                ("SIGKILL", 9),
                ("SIGTERM", 15),
            ];
            let entries: Vec<_> = signals
                .iter()
                .map(|(name, number)| {
                    let name = js_string(scope, name);
                    let number = v8::Integer::new(scope, *number).into();
                    v8::Array::new_with_elements(scope, &[name, number]).into()
                })
                .collect();
            v8::Array::new_with_elements(scope, &entries).into()
        }
        "killProcess" => {
            let signal = args.get(2).number_value(scope)?;
            let code = if signal.fract() != 0.0 || !(0.0..=i32::MAX as f64).contains(&signal) {
                "EINVAL"
            } else {
                #[cfg(unix)]
                {
                    let pid = value.int32_value(scope)?;
                    if unsafe { libc::kill(pid, signal as i32) } == 0 {
                        return Some(v8::undefined(scope).into());
                    }
                    match io::Error::last_os_error().raw_os_error() {
                        Some(libc::ESRCH) => "ESRCH",
                        Some(libc::EPERM) => "EPERM",
                        _ => "EINVAL",
                    }
                }
                #[cfg(windows)]
                {
                    let pid = value.int32_value(scope)?;
                    if signal > 31.0 {
                        "EINVAL"
                    } else if pid <= 0 {
                        "ESRCH"
                    } else {
                        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
                        const PROCESS_TERMINATE: u32 = 0x0001;
                        const STILL_ACTIVE: u32 = 259;
                        unsafe extern "system" {
                            fn OpenProcess(
                                access: u32,
                                inherit: i32,
                                pid: u32,
                            ) -> *mut std::ffi::c_void;
                            fn GetExitCodeProcess(
                                process: *mut std::ffi::c_void,
                                code: *mut u32,
                            ) -> i32;
                            fn TerminateProcess(
                                process: *mut std::ffi::c_void,
                                exit_code: u32,
                            ) -> i32;
                            fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
                        }
                        let sig = signal as i32;
                        let access = if sig == 0 {
                            PROCESS_QUERY_LIMITED_INFORMATION
                        } else {
                            PROCESS_TERMINATE
                        };
                        let handle = unsafe { OpenProcess(access, 0, pid as u32) };
                        if handle.is_null() {
                            match io::Error::last_os_error().raw_os_error() {
                                Some(5) => "EPERM",
                                _ => "ESRCH",
                            }
                        } else if sig == 0 {
                            let mut exit_code = 0u32;
                            let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) } != 0;
                            unsafe { CloseHandle(handle) };
                            if ok && exit_code == STILL_ACTIVE {
                                return Some(v8::undefined(scope).into());
                            }
                            "ESRCH"
                        } else {
                            let ok = unsafe { TerminateProcess(handle, 1) } != 0;
                            let err = io::Error::last_os_error();
                            unsafe { CloseHandle(handle) };
                            if ok {
                                return Some(v8::undefined(scope).into());
                            }
                            match err.raw_os_error() {
                                Some(5) => "EPERM",
                                _ => "ESRCH",
                            }
                        }
                    }
                }
                #[cfg(not(any(unix, windows)))]
                if signal > 31.0 { "EINVAL" } else { "ENOSYS" }
            };
            js_string(scope, code)
        }
        #[cfg(unix)]
        "execve" => {
            use std::ffi::CString;
            fn cstrings(scope: &mut PinScope<'_, '_>, value: Local<Value>) -> Option<Vec<CString>> {
                let array = Local::<v8::Array>::try_from(value).ok()?;
                (0..array.length())
                    .map(|i| {
                        let item = array.get_index(scope, i)?;
                        CString::new(string(scope, item)?).ok()
                    })
                    .collect()
            }
            let path = CString::new(string(scope, value)?).ok()?;
            let argv = cstrings(scope, args.get(2))?;
            let envp = cstrings(scope, args.get(3))?;
            let error = crate::posix_process::execve(&path, &argv, &envp);
            let code = match error.raw_os_error() {
                Some(libc::E2BIG) => "E2BIG",
                Some(libc::ENOEXEC) => "ENOEXEC",
                Some(libc::ETXTBSY) => "ETXTBSY",
                _ => process_error_code(&error),
            };
            js_string(scope, code)
        }
        #[cfg(unix)]
        "getuid" | "geteuid" | "getgid" | "getegid" => {
            let id = unsafe {
                match op.as_str() {
                    "getuid" => libc::getuid(),
                    "geteuid" => libc::geteuid(),
                    "getgid" => libc::getgid(),
                    _ => libc::getegid(),
                }
            };
            v8::Integer::new_from_unsigned(scope, id).into()
        }
        #[cfg(unix)]
        "getgroups" => match crate::posix_process::groups() {
            Ok(groups) => {
                let groups: Vec<_> = groups
                    .into_iter()
                    .map(|id| v8::Integer::new_from_unsigned(scope, id).into())
                    .collect();
                v8::Array::new_with_elements(scope, &groups).into()
            }
            Err(error) => return credential_error(scope, &op, error),
        },
        #[cfg(unix)]
        "setuid" | "seteuid" | "setgid" | "setegid" => {
            let id = credential_id(scope, &op, op.ends_with("uid"), value)?;
            let result = unsafe {
                match op.as_str() {
                    "setuid" => libc::setuid(id),
                    "seteuid" => libc::seteuid(id),
                    "setgid" => libc::setgid(id),
                    _ => libc::setegid(id),
                }
            };
            if result != 0 {
                return credential_error(scope, &op, io::Error::last_os_error());
            }
            v8::undefined(scope).into()
        }
        #[cfg(unix)]
        "setgroups" => {
            let values: Local<v8::Array> = value.try_into().ok()?;
            let mut groups = Vec::with_capacity(values.length() as usize);
            for i in 0..values.length() {
                let value = values.get_index(scope, i)?;
                groups.push(credential_id(scope, &op, false, value)?);
            }
            if let Err(error) = crate::posix_process::set_groups(&groups) {
                return credential_error(scope, &op, error);
            }
            v8::undefined(scope).into()
        }
        #[cfg(unix)]
        "initgroups" => {
            use std::ffi::CString;
            let group = credential_id(scope, &op, false, args.get(2))?;
            let user = if value.is_string() {
                let name = CString::new(string(scope, value)?).ok();
                match name.as_deref().map(crate::posix_process::user_id) {
                    Some(Ok(Some(_))) => name,
                    Some(Err(error)) => return credential_error(scope, &op, error),
                    _ => None,
                }
            } else {
                let id = value.uint32_value(scope)?;
                match crate::posix_process::user_name(id) {
                    Ok(user) => user,
                    Err(error) => return credential_error(scope, &op, error),
                }
            };
            let Some(user) = user else {
                return unknown_credential(scope, true, value);
            };
            if unsafe { libc::initgroups(user.as_ptr(), group as _) } != 0 {
                return credential_error(scope, &op, io::Error::last_os_error());
            }
            v8::undefined(scope).into()
        }
        "ppid" => {
            #[cfg(windows)]
            let ppid = {
                #[repr(C)]
                struct ProcessBasicInformation {
                    exit_status: isize,
                    peb_base_address: *mut std::ffi::c_void,
                    affinity_mask: usize,
                    base_priority: isize,
                    unique_process_id: usize,
                    inherited_from_unique_process_id: usize,
                }
                #[link(name = "ntdll")]
                unsafe extern "system" {
                    fn NtQueryInformationProcess(
                        handle: *mut std::ffi::c_void,
                        info_class: u32,
                        info: *mut std::ffi::c_void,
                        length: u32,
                        return_length: *mut u32,
                    ) -> i32;
                }
                unsafe extern "system" {
                    fn GetCurrentProcess() -> *mut std::ffi::c_void;
                }
                let mut info = std::mem::MaybeUninit::<ProcessBasicInformation>::zeroed();
                let status = unsafe {
                    NtQueryInformationProcess(
                        GetCurrentProcess(),
                        0,
                        info.as_mut_ptr().cast(),
                        std::mem::size_of::<ProcessBasicInformation>() as u32,
                        std::ptr::null_mut(),
                    )
                };
                if status == 0 {
                    Some(unsafe { info.assume_init() }.inherited_from_unique_process_id as u32)
                } else {
                    None
                }
            };
            #[cfg(not(windows))]
            let ppid = {
                let status = fs::read_to_string("/proc/self/status").ok();
                status
                    .as_deref()
                    .and_then(|status| status.lines().find_map(|line| line.strip_prefix("PPid:")))
                    .and_then(|pid| pid.trim().parse::<u32>().ok())
            };
            match ppid {
                Some(pid) => v8::Integer::new_from_unsigned(scope, pid).into(),
                None => v8::undefined(scope).into(),
            }
        }
        "argv0" => js_string(scope, &std::env::args_os().next()?.to_string_lossy()),
        "childShell" => {
            let mut command = crate::builtins::code_units(scope, value.try_into().ok()?);
            let argv = Local::<v8::Array>::try_from(args.get(2)).ok()?;
            for i in 0..argv.length() {
                command.push(u16::from(b' '));
                let arg = argv.get_index(scope, i)?;
                if !arg.is_undefined() {
                    let arg = arg.to_string(scope)?;
                    command.extend(crate::builtins::code_units(scope, arg));
                }
            }
            let prefix: &[_] = if args.get(4).is_true() {
                &["/d", "/s", "/c"]
            } else {
                &["-c"]
            };
            let mut argv: Vec<_> = prefix.iter().map(|arg| js_string(scope, arg)).collect();
            argv.push(crate::builtins::js_units(scope, &command)?);
            let argv = v8::Array::new_with_elements(scope, &argv).into();
            v8::Array::new_with_elements(scope, &[args.get(3), argv]).into()
        }
        "childStart" | "childSync" => {
            let options = child_options(scope, value)?;
            let file = options.file.clone();
            let mut child = match subprocess::Process::start(options) {
                Ok(child) => child,
                Err(err) => {
                    let error = file_error(scope, &file, err);
                    return Some(scope.throw_exception(error));
                }
            };
            let pid = child.pid();
            if op == "childStart" {
                let runtime = scope.get_slot_mut::<Runtime>()?;
                let id = runtime.next_child_id;
                runtime.next_child_id = id.wrapping_add(1);
                runtime.children.insert(id, child);
                let fields =
                    [id, pid].map(|value| v8::Integer::new_from_unsigned(scope, value).into());
                v8::Array::new_with_elements(scope, &fields).into()
            } else {
                let input = bytes(scope, args.get(2))?;
                let timeout = args.get(3).number_value(scope)? as u64;
                let max_buffer = args.get(4).number_value(scope)? as usize;
                match child.collect(input, timeout, max_buffer) {
                    Ok((update, error)) => child_update(scope, update, Some(pid), error)?,
                    Err(err) => {
                        let error = file_error(scope, &file, err);
                        scope.throw_exception(error)
                    }
                }
            }
        }
        "childKill" | "childWrite" | "childPoll" => {
            let id = value.uint32_value(scope)?;
            if op == "childKill" {
                let discard = args.get(2).is_true();
                let child = scope.get_slot_mut::<Runtime>()?.children.get_mut(&id)?;
                let killed = child.kill();
                if discard {
                    child.discard_output();
                }
                v8::Boolean::new(scope, killed).into()
            } else if op == "childWrite" {
                let data = bytes(scope, args.get(2))?;
                let end = args.get(3).is_true();
                let child = scope.get_slot_mut::<Runtime>()?.children.get_mut(&id)?;
                let written = child.write(data, end);
                v8::Boolean::new(scope, written).into()
            } else {
                let read_stdout = args.get(2).is_true();
                let read_stderr = args.get(3).is_true();
                let runtime = scope.get_slot_mut::<Runtime>()?;
                let update = runtime
                    .children
                    .get_mut(&id)?
                    .poll(read_stdout, read_stderr);
                if !matches!(&update, Ok(update) if !update.done) {
                    runtime.children.remove(&id);
                }
                match update {
                    Ok(update) => child_update(scope, update, None, None)?,
                    Err(error) => throw_error(scope, &error.to_string()),
                }
            }
        }
        "cwd" => match std::env::current_dir() {
            Ok(path) => js_string(scope, &path.to_string_lossy()),
            Err(err) => throw_error(scope, &err.to_string()),
        },
        "chdir" => {
            let dest = string(scope, value)?;
            let cwd = std::env::current_dir();
            match std::env::set_current_dir(&dest) {
                Ok(()) => v8::undefined(scope).into(),
                Err(err) => {
                    let code = process_error_code(&err);
                    let reason = process_error_reason(&err).to_ascii_lowercase();
                    let cwd = cwd
                        .as_deref()
                        .map(|p| p.to_string_lossy())
                        .unwrap_or_default();
                    let text = format!("{code}: {reason}, chdir '{cwd}' -> '{dest}'");
                    let error = coded_error(
                        scope,
                        &text,
                        &[
                            ("code", code),
                            ("path", &cwd),
                            ("dest", &dest),
                            ("syscall", "chdir"),
                        ],
                    )?;
                    scope.throw_exception(error)
                }
            }
        }
        "umask" => {
            #[cfg(unix)]
            let previous = {
                if value.is_undefined() {
                    scope.get_slot::<Runtime>()?.umask
                } else {
                    let mask = value.uint32_value(scope)?;
                    let mask = (mask & 0o777) as libc::mode_t;
                    let previous = unsafe { libc::umask(mask) };
                    scope.get_slot_mut::<Runtime>()?.umask = mask;
                    previous
                }
            };
            #[cfg(windows)]
            let previous = {
                if value.is_undefined() {
                    scope.get_slot::<Runtime>()?.umask
                } else {
                    unsafe extern "C" {
                        fn _umask(pmode: i32) -> i32;
                    }
                    let mask = (value.uint32_value(scope)? & 0o600) as i32;
                    let previous = unsafe { _umask(mask) } as u32;
                    scope.get_slot_mut::<Runtime>()?.umask = mask as u32;
                    previous
                }
            };
            #[cfg(not(any(unix, windows)))]
            let previous = 0;
            v8::Number::new(scope, f64::from(previous)).into()
        }
        "platform" => js_string(
            scope,
            match std::env::consts::OS {
                "macos" => "darwin",
                "windows" => "win32",
                other => other,
            },
        ),
        "osType" => js_string(
            scope,
            match std::env::consts::OS {
                "linux" => "Linux",
                "macos" => "Darwin",
                "windows" => "Windows_NT",
                other => other,
            },
        ),
        "osEol" => js_string(scope, if cfg!(windows) { "\r\n" } else { "\n" }),
        "arch" => js_string(
            scope,
            match std::env::consts::ARCH {
                "x86_64" => "x64",
                "aarch64" => "arm64",
                "x86" => "ia32",
                other => other,
            },
        ),
        "osRelease" | "osVersion" | "osMachine" => {
            #[cfg(unix)]
            {
                let mut info = std::mem::MaybeUninit::<libc::utsname>::uninit();
                // SAFETY: uname populates the structure with nul-terminated strings on success.
                if unsafe { libc::uname(info.as_mut_ptr()) } != 0 {
                    return resource_error(scope, "uname", io::Error::last_os_error());
                }
                let info = unsafe { info.assume_init() };
                let field = match op.as_str() {
                    "osRelease" => &info.release,
                    "osVersion" => &info.version,
                    _ => &info.machine,
                };
                js_string(
                    scope,
                    &unsafe { std::ffi::CStr::from_ptr(field.as_ptr()) }.to_string_lossy(),
                )
            }
            #[cfg(windows)]
            {
                if op == "osMachine" {
                    js_string(scope, std::env::consts::ARCH)
                } else {
                    match crate::host_resources::windows_version() {
                        Ok((major, minor, build)) => {
                            let version = if op == "osVersion" {
                                format!("Windows NT {major}.{minor}.{build}")
                            } else {
                                format!("{major}.{minor}.{build}")
                            };
                            js_string(scope, &version)
                        }
                        Err(error) => return resource_error(scope, "RtlGetVersion", error),
                    }
                }
            }
        }
        "hostname" => {
            let hostname = if cfg!(windows) {
                std::env::var("COMPUTERNAME").unwrap_or_default()
            } else {
                fs::read_to_string("/proc/sys/kernel/hostname")
                    .or_else(|_| std::env::var("HOSTNAME"))
                    .unwrap_or_default()
            };
            js_string(scope, hostname.trim_end())
        }
        "home" => match crate::host_resources::user_info() {
            Ok(info) => js_string(scope, &String::from_utf8_lossy(&info.home)),
            Err(error) => return resource_error(scope, "uv_os_homedir", error),
        },
        "userInfo" => {
            let info = match crate::host_resources::user_info() {
                Ok(info) => info,
                Err(error) => return resource_error(scope, "uv_os_get_passwd", error),
            };
            let uid = v8::Number::new(scope, info.uid as f64).into();
            let gid = v8::Number::new(scope, info.gid as f64).into();
            let name = byte_array(scope, info.username)?;
            let home = byte_array(scope, info.home)?;
            let shell = match info.shell {
                Some(shell) => byte_array(scope, shell)?,
                None => v8::null(scope).into(),
            };
            v8::Array::new_with_elements(scope, &[uid, gid, name, home, shell]).into()
        }
        "osLoadAvg" => {
            let values = crate::host_resources::load_average()
                .map(|value| v8::Number::new(scope, value).into());
            v8::Array::new_with_elements(scope, &values).into()
        }
        "osUptime" => match crate::host_resources::os_uptime() {
            Ok(seconds) => v8::Number::new(scope, seconds).into(),
            Err(error) => return resource_error(scope, "uv_uptime", error),
        },
        "osCpus" => {
            let mut cpus = Vec::new();
            for cpu in crate::host_resources::os_cpus() {
                let model = js_string(scope, &cpu.model);
                let speed = v8::Number::new(scope, cpu.speed).into();
                let times = cpu.times.map(|time| v8::Number::new(scope, time).into());
                let times = v8::Array::new_with_elements(scope, &times).into();
                cpus.push(v8::Array::new_with_elements(scope, &[model, speed, times]).into());
            }
            v8::Array::new_with_elements(scope, &cpus).into()
        }
        "parallelism" => {
            let count = std::thread::available_parallelism().map_or(1, usize::from);
            v8::Number::new(scope, count as f64).into()
        }
        "networkInterfaces" => network_interfaces(scope)?,
        "env" => {
            let entries: Vec<_> = std::env::vars_os()
                .map(|(key, value)| {
                    let key = js_string(scope, &key.to_string_lossy());
                    let value = js_string(scope, &value.to_string_lossy());
                    v8::Array::new_with_elements(scope, &[key, value]).into()
                })
                .collect();
            v8::Array::new_with_elements(scope, &entries).into()
        }
        "timeZone" => {
            // SAFETY: Node mutates TZ the same way; ICU rereads it during redetection.
            if value.is_undefined() {
                unsafe { std::env::remove_var("TZ") };
            } else {
                let zone = string(scope, value)?;
                unsafe { std::env::set_var("TZ", zone) };
            }
            scope.date_time_configuration_change_notification(v8::TimeZoneDetection::Redetect);
            v8::undefined(scope).into()
        }
        "stdout" | "stderr" => {
            let bytes = bytes(scope, value)?;
            let runtime = scope.get_slot::<Runtime>()?;
            if op == "stdout"
                && let Some(control) = runtime.worker_control.as_ref()
                && control.write_stdout(&bytes)
            {
                return Some(v8::Boolean::new(scope, true).into());
            }
            let result = if op == "stdout" {
                let mut output = io::stdout().lock();
                output.write_all(&bytes).and_then(|()| output.flush())
            } else {
                let mut output = io::stderr().lock();
                output.write_all(&bytes).and_then(|()| output.flush())
            };
            match result {
                Ok(()) => v8::Boolean::new(scope, true).into(),
                Err(error) => throw_error(scope, &error.to_string()),
            }
        }
        "abortOnUncaught" => {
            let runtime = scope.get_slot::<Runtime>()?;
            v8::Boolean::new(
                scope,
                runtime.is_main_thread && runtime.abort_on_uncaught_exception,
            )
            .into()
        }
        "setAbortOnUncaught" => {
            let enabled = value.boolean_value(scope);
            scope.get_slot_mut::<Runtime>()?.abort_on_uncaught_exception = enabled;
            v8::undefined(scope).into()
        }
        "decode" => {
            let data = bytes(scope, value)?;
            js_string(scope, &String::from_utf8_lossy(&data))
        }
        "compile" => {
            let filename = string(scope, value)?;
            let code = args.get(2).to_string(scope)?;
            compile_commonjs(scope, &filename, code)?
        }
        "sourceMapDirectives" => {
            let (map, source) = if let Ok(function) = Local::<v8::Function>::try_from(value) {
                let origin = function.get_script_origin(scope);
                (origin.source_map_url()?, origin.resource_name()?)
            } else {
                v8::tc_scope!(let scope, scope);
                let code = Local::<v8::String>::try_from(value).ok()?;
                let Some(script) = v8::Script::compile(scope, code, None) else {
                    return Some(v8::undefined(scope).into());
                };
                let script = script.get_unbound_script(scope);
                (
                    script.get_source_mapping_url(scope),
                    script.get_source_url(scope),
                )
            };
            if !map.is_string() {
                return Some(v8::undefined(scope).into());
            }
            v8::Array::new_with_elements(scope, &[map, source]).into()
        }
        "assertSource" => {
            let skip = args.get(1).uint32_value(scope)? as usize;
            let trace = v8::StackTrace::current_stack_trace(scope, skip + 1)?;
            if skip < trace.get_frame_count() {
                let frame = trace.get_frame(scope, skip)?;
                let name = frame.get_script_name(scope)?.to_rust_string_lossy(scope);
                if name.starts_with("oden3:") || name.starts_with("node:internal/") {
                    return Some(v8::undefined(scope).into());
                }
                let source = frame.get_script_source(scope)?;
                let source = crate::builtins::code_units(scope, source);
                let line = frame.get_line_number().checked_sub(1)?;
                let column = frame.get_column().checked_sub(1)?;
                let start = if line == 0 {
                    0
                } else {
                    source
                        .iter()
                        .enumerate()
                        .filter(|&(_, unit)| *unit == 10)
                        .nth(line - 1)?
                        .0
                        + 1
                };
                let end = source[start..]
                    .iter()
                    .position(|&unit| unit == 10)
                    .map_or(source.len(), |offset| start + offset);
                if column >= end - start {
                    return Some(v8::undefined(scope).into());
                }
                let limit = source.len().min(end + 4096);
                let text = crate::builtins::js_units(scope, &source[start..limit])?;
                let column = v8::Integer::new_from_unsigned(scope, column as u32).into();
                return Some(v8::Array::new_with_elements(scope, &[text, column]).into());
            }
            v8::undefined(scope).into()
        }
        "isExpression" => {
            let source = Local::<v8::String>::try_from(value).ok()?;
            v8::tc_scope!(let scope, scope);
            let compiled = v8::Script::compile(scope, source, None).is_some();
            return Some(v8::Boolean::new(scope, compiled).into());
        }
        "kind" => {
            let path = string(scope, value)?;
            let kind = fs::metadata(path).map_or(0, |meta| {
                if meta.is_file() {
                    1
                } else if meta.is_dir() {
                    2
                } else {
                    0
                }
            });
            v8::Integer::new(scope, kind).into()
        }
        "read" => {
            let path = string(scope, value)?;
            match fs::read(&path) {
                Ok(bytes) => byte_array(scope, bytes)?,
                Err(error) => {
                    let error = file_error(scope, &path, error);
                    scope.throw_exception(error)
                }
            }
        }
        _ => throw_error(scope, "Unknown host operation"),
    };
    Some(result)
}

fn child_options(scope: &mut PinScope<'_, '_>, value: Local<Value>) -> Option<subprocess::Options> {
    let array = Local::<v8::Array>::try_from(value).ok()?;
    let file = array.get_index(scope, 0)?;
    let file = string(scope, file)?;
    let args = Local::<v8::Array>::try_from(array.get_index(scope, 1)?).ok()?;
    let args = (0..args.length())
        .map(|i| {
            let value = args.get_index(scope, i)?;
            string(scope, value)
        })
        .collect::<Option<Vec<_>>>()?;
    let cwd = array.get_index(scope, 2)?;
    let cwd = if cwd.is_null() {
        None
    } else {
        Some(string(scope, cwd)?)
    };
    let env = Local::<v8::Array>::try_from(array.get_index(scope, 3)?).ok()?;
    let env = (0..env.length())
        .map(|i| {
            let pair = Local::<v8::Array>::try_from(env.get_index(scope, i)?).ok()?;
            let key = pair.get_index(scope, 0)?;
            let value = pair.get_index(scope, 1)?;
            Some((string(scope, key)?, string(scope, value)?))
        })
        .collect::<Option<Vec<_>>>()?;
    let stdio = Local::<v8::Array>::try_from(array.get_index(scope, 4)?).ok()?;
    let stdio = [0, 1, 2].map(|i| {
        let value = stdio.get_index(scope, i)?;
        if value.is_number() {
            let fd = value.uint32_value(scope)?;
            if fd == i {
                return Some(subprocess::StdioConfig::Inherit);
            }
            let cloned = if fd <= 2 {
                #[cfg(unix)]
                {
                    use std::os::fd::BorrowedFd;
                    unsafe { BorrowedFd::borrow_raw(fd as i32) }
                        .try_clone_to_owned()
                        .map(std::fs::File::from)
                }
                #[cfg(not(unix))]
                {
                    Err(std::io::Error::from_raw_os_error(9))
                }
            } else {
                scope.get_slot::<Runtime>()?.files.try_clone(fd)
            };
            return match cloned {
                Ok(file) => Some(subprocess::StdioConfig::File(file)),
                Err(err) => {
                    let error = file_error(scope, &file, err);
                    scope.throw_exception(error);
                    None
                }
            };
        }
        match string(scope, value)?.as_str() {
            "pipe" => Some(subprocess::StdioConfig::Pipe),
            "inherit" => Some(subprocess::StdioConfig::Inherit),
            _ => Some(subprocess::StdioConfig::Ignore),
        }
    });
    let [Some(stdin), Some(stdout), Some(stderr)] = stdio else {
        return None;
    };
    let argv0 = array.get_index(scope, 5)?;
    let argv0 = if argv0.is_null() {
        None
    } else {
        Some(string(scope, argv0)?)
    };
    Some(subprocess::Options {
        file,
        args,
        cwd,
        env,
        stdio: [stdin, stdout, stderr],
        argv0,
        #[cfg(windows)]
        cmd_shell: array.get_index(scope, 6)?.is_true(),
    })
}

fn child_update<'s>(
    scope: &mut PinScope<'s, '_>,
    update: subprocess::Update,
    pid: Option<u32>,
    error: Option<&str>,
) -> Option<Local<'s, Value>> {
    let status = update.status.and_then(|status| status.code());
    let signal = update.status.and_then(subprocess::signal);
    let status = match status {
        Some(status) => v8::Integer::new(scope, status).into(),
        None => v8::null(scope).into(),
    };
    let signal = match signal {
        Some(signal) => js_string(scope, &signal),
        None => v8::null(scope).into(),
    };
    let stdout = byte_array(scope, update.stdout)?;
    let stderr = byte_array(scope, update.stderr)?;
    let done = v8::Boolean::new(scope, update.done).into();
    let value = if let Some(pid) = pid {
        let pid = v8::Integer::new_from_unsigned(scope, pid).into();
        let error = match error {
            Some(error) => js_string(scope, error),
            None => v8::null(scope).into(),
        };
        v8::Array::new_with_elements(scope, &[pid, status, signal, stdout, stderr, done, error])
    } else {
        v8::Array::new_with_elements(scope, &[status, signal, stdout, stderr, done])
    };
    Some(value.into())
}

fn compile_commonjs<'s>(
    scope: &mut PinScope<'s, '_>,
    filename: &str,
    code: Local<'s, v8::String>,
) -> Option<Local<'s, Value>> {
    v8::tc_scope!(let scope, scope);
    let origin = origin(scope, filename, false)?;
    let mut source = v8::script_compiler::Source::new(code, Some(&origin));
    let params = ["exports", "require", "module", "__filename", "__dirname"]
        .map(|name| v8::String::new(scope, name).unwrap());
    if let Some(function) = v8::script_compiler::compile_function(
        scope,
        &mut source,
        &params,
        &[],
        v8::script_compiler::CompileOptions::NoCompileOptions,
        v8::script_compiler::NoCacheReason::NoReason,
    ) {
        return Some(function.into());
    }
    if let (Some(message), Some(stack), Some(error)) = (
        scope.message(),
        scope.stack_trace(),
        scope
            .exception()
            .and_then(|error| Local::<v8::Object>::try_from(error).ok()),
    ) {
        let line = message.get_line_number(scope).unwrap_or(1);
        let column = message.get_start_column() + 1;
        let stack = stack.to_rust_string_lossy(scope);
        let stack = js_string(scope, &format!("{filename}:{line}:{column}\n{stack}"));
        let key = js_string(scope, "stack");
        error.set(scope, key, stack);
    }
    scope.rethrow();
    None
}

pub(crate) fn string(scope: &mut PinScope<'_, '_>, value: Local<Value>) -> Option<String> {
    Some(value.to_string(scope)?.to_rust_string_lossy(scope))
}

pub(crate) fn bytes(scope: &mut PinScope<'_, '_>, value: Local<Value>) -> Option<Vec<u8>> {
    if let Ok(view) = Local::<v8::Uint8Array>::try_from(value) {
        let mut bytes = vec![0; view.byte_length()];
        view.copy_contents(&mut bytes);
        Some(bytes)
    } else {
        Some(string(scope, value)?.into_bytes())
    }
}

pub(crate) fn byte_array<'s>(
    scope: &mut PinScope<'s, '_>,
    bytes: Vec<u8>,
) -> Option<Local<'s, Value>> {
    let len = bytes.len();
    let store = v8::ArrayBuffer::new_backing_store_from_vec(bytes).make_shared();
    let buffer = v8::ArrayBuffer::with_backing_store(scope, &store);
    Some(v8::Uint8Array::new(scope, buffer, 0, len)?.into())
}

pub(crate) fn set_str<'s>(
    scope: &mut PinScope<'s, '_>,
    object: Local<'s, v8::Object>,
    key: &str,
    value: &str,
) -> Option<()> {
    let key = js_string(scope, key);
    let value = js_string(scope, value);
    object.set(scope, key, value)?;
    Some(())
}

pub(crate) fn coded_error<'s>(
    scope: &mut PinScope<'s, '_>,
    message: &str,
    properties: &[(&str, &str)],
) -> Option<Local<'s, Value>> {
    let message = v8::String::new(scope, message)?;
    let error = v8::Exception::error(scope, message);
    let object = Local::<v8::Object>::try_from(error).ok()?;
    for &(key, value) in properties {
        let key = js_string(scope, key);
        let value = js_string(scope, value);
        object.set(scope, key, value)?;
    }
    Some(error)
}

fn process_error_code(error: &io::Error) -> &'static str {
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::EPERM) {
        return "EPERM";
    }
    match error.kind() {
        io::ErrorKind::NotFound => "ENOENT",
        io::ErrorKind::PermissionDenied => "EACCES",
        io::ErrorKind::NotADirectory => "ENOTDIR",
        io::ErrorKind::InvalidInput => "EINVAL",
        _ => "EIO",
    }
}

fn process_error_reason(error: &io::Error) -> String {
    #[cfg(windows)]
    {
        match error.kind() {
            io::ErrorKind::NotFound => return "no such file or directory".to_owned(),
            io::ErrorKind::PermissionDenied => return "permission denied".to_owned(),
            io::ErrorKind::NotADirectory => return "not a directory".to_owned(),
            io::ErrorKind::AlreadyExists => return "file already exists".to_owned(),
            io::ErrorKind::IsADirectory => return "illegal operation on a directory".to_owned(),
            _ => {}
        }
    }
    let text = error.to_string();
    text.split(" (os error ").next().unwrap_or(&text).to_owned()
}

#[cfg(unix)]
fn credential_error<'s>(
    scope: &mut PinScope<'s, '_>,
    syscall: &str,
    error: io::Error,
) -> Option<Local<'s, Value>> {
    let code = process_error_code(&error);
    let text = format!("{code}, {}", process_error_reason(&error));
    let result = coded_error(scope, &text, &[("code", code), ("syscall", syscall)])?;
    let object: Local<v8::Object> = result.try_into().ok()?;
    let key = js_string(scope, "errno");
    let errno = v8::Integer::new(scope, error.raw_os_error().unwrap_or(libc::EIO));
    object.set(scope, key, errno.into())?;
    scope.throw_exception(result);
    None
}

#[cfg(unix)]
fn unknown_credential<'s>(
    scope: &mut PinScope<'s, '_>,
    user: bool,
    value: Local<'s, Value>,
) -> Option<Local<'s, Value>> {
    let kind = if user { "User" } else { "Group" };
    let identifier = string(scope, value)?;
    let text = format!("{kind} identifier does not exist: {identifier}");
    let error = coded_error(scope, &text, &[("code", "ERR_UNKNOWN_CREDENTIAL")])?;
    scope.throw_exception(error);
    None
}

#[cfg(unix)]
fn credential_id<'s>(
    scope: &mut PinScope<'s, '_>,
    syscall: &str,
    user: bool,
    value: Local<'s, Value>,
) -> Option<u32> {
    if value.is_number() {
        return value.uint32_value(scope);
    }
    let name = std::ffi::CString::new(string(scope, value)?);
    let lookup = match name {
        Ok(name) if user => crate::posix_process::user_id(&name),
        Ok(name) => crate::posix_process::group_id(&name),
        Err(_) => Ok(None),
    };
    match lookup {
        Ok(Some(id)) => Some(id),
        Ok(None) => {
            unknown_credential(scope, user, value);
            None
        }
        Err(error) => {
            credential_error(scope, syscall, error);
            None
        }
    }
}

fn resource_error<'s>(
    scope: &mut PinScope<'s, '_>,
    syscall: &str,
    error: io::Error,
) -> Option<Local<'s, Value>> {
    let code = match error.raw_os_error() {
        #[cfg(unix)]
        Some(libc::ESRCH) => "ESRCH",
        #[cfg(unix)]
        Some(libc::EPERM) => "EPERM",
        #[cfg(unix)]
        Some(libc::EACCES) => "EACCES",
        #[cfg(unix)]
        Some(libc::ENOENT) => "ENOENT",
        #[cfg(windows)]
        Some(87) if matches!(syscall, "uv_os_getpriority" | "uv_os_setpriority") => "ESRCH",
        #[cfg(windows)]
        Some(5) => "EACCES",
        _ if error.kind() == io::ErrorKind::Unsupported => "ENOSYS",
        _ => crate::builtins::net::io_error_code(&error),
    };
    let message = match code {
        "ESRCH" => "no such process",
        "EPERM" => "operation not permitted",
        "EACCES" => "permission denied",
        "ENOENT" => "no such file or directory",
        "ENOSYS" => "function not implemented",
        _ => "I/O error",
    };
    #[cfg(windows)]
    let errno_val = match code {
        "ESRCH" => -4040,
        "EACCES" => -4092,
        "EPERM" => -4048,
        "ENOENT" => -4058,
        "ENOSYS" => -4054,
        _ => -error.raw_os_error().unwrap_or(1),
    };
    #[cfg(not(windows))]
    let errno_val = -error.raw_os_error().unwrap_or(1);
    let errno = v8::Integer::new(scope, errno_val);
    let text = format!("A system error occurred: {syscall} returned {code} ({message})");
    let error = coded_error(
        scope,
        &text,
        &[("code", "ERR_SYSTEM_ERROR"), ("syscall", syscall)],
    )?;
    let info = v8::Object::new(scope);
    for (key, value) in [("code", code), ("message", message), ("syscall", syscall)] {
        let key = js_string(scope, key);
        let value = js_string(scope, value);
        info.set(scope, key, value)?;
    }
    let object = Local::<v8::Object>::try_from(error).ok()?;
    let errno_key = js_string(scope, "errno");
    let info_key = js_string(scope, "info");
    let name_key = js_string(scope, "name");
    let name = js_string(scope, "SystemError");
    info.set(scope, errno_key, errno.into())?;
    object.set(scope, errno_key, errno.into())?;
    object.set(scope, info_key, info.into())?;
    object.define_own_property(
        scope,
        name_key.try_into().ok()?,
        name,
        v8::PropertyAttribute::DONT_ENUM,
    )?;
    scope.throw_exception(error);
    None
}

pub(crate) fn file_error<'s>(
    scope: &mut PinScope<'s, '_>,
    path: &str,
    error: io::Error,
) -> Local<'s, Value> {
    let code = match error.kind() {
        io::ErrorKind::NotFound => "ENOENT",
        io::ErrorKind::PermissionDenied => "EACCES",
        io::ErrorKind::AlreadyExists => "EEXIST",
        io::ErrorKind::InvalidInput => "EINVAL",
        io::ErrorKind::IsADirectory => "EISDIR",
        io::ErrorKind::NotADirectory => "ENOTDIR",
        io::ErrorKind::DirectoryNotEmpty => "ENOTEMPTY",
        _ => "EIO",
    };
    let message = format!("{code}: {error}, '{path}'");
    let message = v8::String::new(scope, &message).unwrap_or_else(|| v8::String::empty(scope));
    let error = v8::Exception::error(scope, message);
    if let Ok(object) = Local::<v8::Object>::try_from(error) {
        let code_key = js_string(scope, "code");
        let code = js_string(scope, code);
        object.create_data_property(scope, code_key.try_into().unwrap(), code);
        let path_key = js_string(scope, "path");
        let path = js_string(scope, path);
        object.create_data_property(scope, path_key.try_into().unwrap(), path);
    }
    error
}

fn network_interfaces<'s>(scope: &mut PinScope<'s, '_>) -> Option<Local<'s, Value>> {
    let result = v8::Object::new(scope);
    #[cfg(unix)]
    {
        use std::collections::HashMap;
        use std::ffi::CStr;
        use std::net::{Ipv4Addr, Ipv6Addr};

        let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
        if unsafe { libc::getifaddrs(&mut ifap) } != 0 {
            return Some(result.into());
        }
        let mut macs: HashMap<String, String> = HashMap::new();
        #[cfg(target_os = "linux")]
        {
            let mut cur = ifap;
            while !cur.is_null() {
                let ifa = unsafe { &*cur };
                if !ifa.ifa_addr.is_null()
                    && unsafe { (*ifa.ifa_addr).sa_family as i32 } == libc::AF_PACKET
                {
                    let name = unsafe { CStr::from_ptr(ifa.ifa_name) }
                        .to_string_lossy()
                        .into_owned();
                    let sll = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_ll) };
                    if sll.sll_halen == 6 {
                        let a = &sll.sll_addr[..6];
                        macs.insert(
                            name,
                            format!(
                                "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                                a[0], a[1], a[2], a[3], a[4], a[5]
                            ),
                        );
                    }
                }
                cur = ifa.ifa_next;
            }
        }
        let mut groups: HashMap<String, Vec<Local<'s, Value>>> = HashMap::new();
        let mut order: Vec<String> = Vec::new();
        let mut cur = ifap;
        while !cur.is_null() {
            let ifa = unsafe { &*cur };
            cur = ifa.ifa_next;
            if ifa.ifa_addr.is_null() {
                continue;
            }
            let family = unsafe { (*ifa.ifa_addr).sa_family as i32 };
            if family != libc::AF_INET && family != libc::AF_INET6 {
                continue;
            }
            let name = unsafe { CStr::from_ptr(ifa.ifa_name) }
                .to_string_lossy()
                .into_owned();
            let internal = (ifa.ifa_flags & libc::IFF_LOOPBACK as u32) != 0;
            let mac = macs
                .get(&name)
                .cloned()
                .unwrap_or_else(|| "00:00:00:00:00:00".to_string());
            let entry = v8::Object::new(scope);
            let (address, netmask, prefix, family, scope_id) = if family == libc::AF_INET {
                let sa = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                let addr = Ipv4Addr::from(u32::from_be(sa.sin_addr.s_addr));
                let mask = if !ifa.ifa_netmask.is_null() {
                    let sm = unsafe { &*(ifa.ifa_netmask as *const libc::sockaddr_in) };
                    Ipv4Addr::from(u32::from_be(sm.sin_addr.s_addr))
                } else {
                    Ipv4Addr::new(255, 255, 255, 255)
                };
                let prefix = u32::from(mask).count_ones();
                (addr.to_string(), mask.to_string(), prefix, "IPv4", None)
            } else {
                let sa = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in6) };
                let addr = Ipv6Addr::from(sa.sin6_addr.s6_addr);
                let mask = if !ifa.ifa_netmask.is_null() {
                    let sm = unsafe { &*(ifa.ifa_netmask as *const libc::sockaddr_in6) };
                    Ipv6Addr::from(sm.sin6_addr.s6_addr)
                } else {
                    Ipv6Addr::from(u128::MAX)
                };
                let prefix = u128::from(mask).count_ones();
                let scope_id = Some(sa.sin6_scope_id);
                (addr.to_string(), mask.to_string(), prefix, "IPv6", scope_id)
            };
            set_str(scope, entry, "address", &address)?;
            set_str(scope, entry, "netmask", &netmask)?;
            set_str(scope, entry, "family", family)?;
            set_str(scope, entry, "mac", &mac)?;
            let k = js_string(scope, "internal");
            let v = v8::Boolean::new(scope, internal).into();
            entry.set(scope, k, v)?;
            if let Some(scope_id) = scope_id {
                let k = js_string(scope, "scopeid");
                let v = v8::Integer::new_from_unsigned(scope, scope_id).into();
                entry.set(scope, k, v)?;
            }
            set_str(scope, entry, "cidr", &format!("{address}/{prefix}"))?;
            if !groups.contains_key(&name) {
                order.push(name.clone());
            }
            groups.entry(name).or_default().push(entry.into());
        }
        unsafe { libc::freeifaddrs(ifap) };
        for name in order {
            if let Some(entries) = groups.remove(&name) {
                let arr = v8::Array::new_with_elements(scope, &entries).into();
                let k = js_string(scope, &name);
                result.set(scope, k, arr)?;
            }
        }
    }
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        use std::net::{Ipv4Addr, Ipv6Addr};

        #[repr(C)]
        struct SocketAddress {
            lp_sockaddr: *const u8,
            i_sockaddr_length: i32,
        }
        #[repr(C)]
        struct IpAdapterUnicastAddress {
            length: u32,
            flags: u32,
            next: *const IpAdapterUnicastAddress,
            address: SocketAddress,
            prefix_origin: u32,
            suffix_origin: u32,
            dad_state: u32,
            valid_lifetime: u32,
            preferred_lifetime: u32,
            lease_lifetime: u32,
            on_link_prefix_length: u8,
        }
        #[repr(C)]
        struct IpAdapterAddresses {
            length: u32,
            if_index: u32,
            next: *const IpAdapterAddresses,
            adapter_name: *const u8,
            first_unicast_address: *const IpAdapterUnicastAddress,
            first_anycast_address: *const c_void,
            first_multicast_address: *const c_void,
            first_dns_server_address: *const c_void,
            dns_suffix: *const u16,
            description: *const u16,
            friendly_name: *const u16,
            physical_address: [u8; 8],
            physical_address_length: u32,
            flags: u32,
            mtu: u32,
            if_type: u32,
            oper_status: u32,
        }
        #[link(name = "iphlpapi")]
        unsafe extern "system" {
            fn GetAdaptersAddresses(
                family: u32,
                flags: u32,
                reserved: *mut c_void,
                addresses: *mut c_void,
                size: *mut u32,
            ) -> u32;
        }
        let mut size = 16384u32;
        let mut buf = vec![0u8; size as usize];
        let mut status = unsafe {
            GetAdaptersAddresses(
                0,
                0x0e,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if status == 111 {
            buf.resize(size as usize, 0);
            status = unsafe {
                GetAdaptersAddresses(
                    0,
                    0x0e,
                    std::ptr::null_mut(),
                    buf.as_mut_ptr().cast(),
                    &mut size,
                )
            };
        }
        if status == 0 {
            let mut adapter = buf.as_ptr() as *const IpAdapterAddresses;
            while !adapter.is_null() {
                let a = unsafe { &*adapter };
                adapter = a.next;
                if a.oper_status != 1 || a.friendly_name.is_null() {
                    continue;
                }
                let mut len = 0usize;
                while unsafe { *a.friendly_name.add(len) } != 0 {
                    len += 1;
                }
                let name = String::from_utf16_lossy(unsafe {
                    std::slice::from_raw_parts(a.friendly_name, len)
                });
                let internal = a.if_type == 24;
                let mac = if a.physical_address_length == 6 {
                    let m = &a.physical_address[..6];
                    format!(
                        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                        m[0], m[1], m[2], m[3], m[4], m[5]
                    )
                } else {
                    "00:00:00:00:00:00".to_string()
                };
                let mut entries: Vec<Local<'s, Value>> = Vec::new();
                let mut unicast = a.first_unicast_address;
                while !unicast.is_null() {
                    let u = unsafe { &*unicast };
                    unicast = u.next;
                    if u.address.lp_sockaddr.is_null() {
                        continue;
                    }
                    let family = unsafe { *(u.address.lp_sockaddr as *const u16) };
                    let prefix = u.on_link_prefix_length as u32;
                    let (address, netmask, family_str, scope_id) = if family == 2 {
                        let bytes =
                            unsafe { std::slice::from_raw_parts(u.address.lp_sockaddr.add(4), 4) };
                        let addr = Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]);
                        let mask_u32 = if prefix == 0 {
                            0u32
                        } else {
                            !0u32 << (32 - prefix.min(32))
                        };
                        let mask = Ipv4Addr::from(mask_u32);
                        (addr.to_string(), mask.to_string(), "IPv4", None)
                    } else if family == 23 {
                        let bytes: [u8; 16] =
                            unsafe { *(u.address.lp_sockaddr.add(8) as *const [u8; 16]) };
                        let scope_id = unsafe { *(u.address.lp_sockaddr.add(24) as *const u32) };
                        let addr = Ipv6Addr::from(bytes);
                        let mask_u128 = if prefix == 0 {
                            0u128
                        } else {
                            !0u128 << (128 - prefix.min(128))
                        };
                        let mask = Ipv6Addr::from(mask_u128);
                        (addr.to_string(), mask.to_string(), "IPv6", Some(scope_id))
                    } else {
                        continue;
                    };
                    let entry = v8::Object::new(scope);
                    set_str(scope, entry, "address", &address)?;
                    set_str(scope, entry, "netmask", &netmask)?;
                    set_str(scope, entry, "family", family_str)?;
                    set_str(scope, entry, "mac", &mac)?;
                    let k = js_string(scope, "internal");
                    let v = v8::Boolean::new(scope, internal).into();
                    entry.set(scope, k, v)?;
                    if let Some(scope_id) = scope_id {
                        let k = js_string(scope, "scopeid");
                        let v = v8::Integer::new_from_unsigned(scope, scope_id).into();
                        entry.set(scope, k, v)?;
                    }
                    set_str(scope, entry, "cidr", &format!("{address}/{prefix}"))?;
                    entries.push(entry.into());
                }
                if !entries.is_empty() {
                    let arr = v8::Array::new_with_elements(scope, &entries).into();
                    let k = js_string(scope, &name);
                    result.set(scope, k, arr)?;
                }
            }
        }
    }
    Some(result.into())
}
