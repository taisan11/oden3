use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    ffi::{CStr, c_char, c_int, c_void},
    ptr::{self, NonNull},
    rc::Rc,
    slice,
    sync::{LazyLock, Mutex},
};
use v8::{Global, Local, PinScope, Value};

type Status = c_int;
type Js<'s> = Local<'s, Value>;
type Handle = *mut Global<Value>;
type Env = *const Environment;
type Callback = unsafe extern "C" fn(Env, *const CallbackInfo) -> Handle;
type Finalize = unsafe extern "C" fn(Env, *mut c_void, *mut c_void);
type Register = unsafe extern "C" fn(Env, Handle) -> Handle;
type Api<T> = Result<T, Status>;

const INVALID_ARG: Status = 1;
const OBJECT_EXPECTED: Status = 2;
const STRING_EXPECTED: Status = 3;
const NAME_EXPECTED: Status = 4;
const FUNCTION_EXPECTED: Status = 5;
const NUMBER_EXPECTED: Status = 6;
const BOOLEAN_EXPECTED: Status = 7;
const ARRAY_EXPECTED: Status = 8;
const FAILURE: Status = 9;
const PENDING_EXCEPTION: Status = 10;
const ESCAPE_TWICE: Status = 12;
const SCOPE_MISMATCH: Status = 13;
const ARRAYBUFFER_EXPECTED: Status = 19;
const NO_EXTERNAL_BUFFERS: Status = 22;

// Advertise the baseline API; later versions include APIs Oden does not provide.
const API_VERSION: u32 = 8;

#[repr(C)]
struct ErrorInfo {
    message: *const c_char,
    engine_reserved: *mut c_void,
    engine_error_code: u32,
    status: Status,
}

#[repr(C)]
struct Module {
    version: c_int,
    flags: u32,
    filename: *const c_char,
    register: Option<Register>,
    name: *const c_char,
    private: *mut c_void,
    reserved: [*mut c_void; 4],
}

struct HandleGroup {
    values: Vec<Handle>,
    escapable: bool,
    escaped: bool,
    id: usize,
}

impl Drop for HandleGroup {
    fn drop(&mut self) {
        for handle in self.values.drain(..) {
            // SAFETY: every entry is a unique Box allocation owned by this group.
            unsafe { drop(Box::from_raw(handle)) };
        }
    }
}

struct Frame {
    groups: RefCell<Vec<HandleGroup>>,
    pending: RefCell<Option<Global<Value>>>,
}

impl Frame {
    fn new() -> Self {
        Self {
            groups: RefCell::new(vec![HandleGroup {
                values: Vec::new(),
                escapable: false,
                escaped: false,
                id: 0,
            }]),
            pending: RefCell::new(None),
        }
    }
}

#[derive(Clone, Copy)]
struct Active {
    scope: *mut PinScope<'static, 'static>,
    frame: *const Frame,
}

struct Environment {
    active: Cell<Option<Active>>,
    error: Cell<ErrorInfo>,
    buffer_prototype: Global<v8::Object>,
    wrap_key: Global<v8::Private>,
    functions: RefCell<Vec<*mut NativeFunction>>,
    refs: RefCell<HashMap<usize, Reference>>,
    deferred: RefCell<HashMap<usize, Global<v8::PromiseResolver>>>,
    finalizers: RefCell<HashMap<usize, TrackedFinalizer>>,
    next_id: Cell<usize>,
    instance: Cell<Option<Finalizer>>,
}

#[derive(Clone, Copy)]
struct Finalizer {
    callback: Option<Finalize>,
    data: *mut c_void,
    hint: *mut c_void,
}

struct NativeFunction {
    env: Env,
    callback: Callback,
    data: *mut c_void,
}

struct CallbackInfo {
    env: Env,
    args: Vec<Handle>,
    receiver: Handle,
    new_target: Handle,
    data: *mut c_void,
}

enum ReferenceValue {
    Strong(Global<Value>),
    Weak(v8::Weak<Value>),
    Empty,
}

struct Reference {
    count: u32,
    value: ReferenceValue,
}

#[derive(Default)]
struct Addons {
    environments: Vec<Rc<Environment>>,
}

thread_local! {
    static REGISTRATION: Cell<Option<Option<Register>>> = const { Cell::new(None) };
}

static LIBRARIES: LazyLock<Mutex<HashMap<std::path::PathBuf, Option<Register>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

impl Environment {
    fn id(&self) -> usize {
        let id = self.next_id.get();
        self.next_id
            .set(id.checked_add(1).expect("Node-API handle IDs exhausted"));
        id
    }

    fn finish(&self, outcome: Api<()>) -> Status {
        let status = outcome.err().unwrap_or(0);
        let message = match status {
            0 => ptr::null(),
            INVALID_ARG => c"Invalid argument".as_ptr(),
            OBJECT_EXPECTED => c"An object was expected".as_ptr(),
            STRING_EXPECTED => c"A string was expected".as_ptr(),
            NAME_EXPECTED => c"A string or symbol was expected".as_ptr(),
            FUNCTION_EXPECTED => c"A function was expected".as_ptr(),
            NUMBER_EXPECTED => c"A number was expected".as_ptr(),
            BOOLEAN_EXPECTED => c"A boolean was expected".as_ptr(),
            ARRAY_EXPECTED => c"An array was expected".as_ptr(),
            PENDING_EXCEPTION => c"An exception is pending".as_ptr(),
            ESCAPE_TWICE => c"Escape called twice".as_ptr(),
            SCOPE_MISMATCH => c"Handle scope mismatch".as_ptr(),
            ARRAYBUFFER_EXPECTED => c"An ArrayBuffer was expected".as_ptr(),
            NO_EXTERNAL_BUFFERS => c"External buffers are not allowed".as_ptr(),
            _ => c"Node-API operation failed".as_ptr(),
        };
        self.error.set(ErrorInfo {
            message,
            engine_reserved: ptr::null_mut(),
            engine_error_code: 0,
            status,
        });
        status
    }
}

impl Drop for Environment {
    fn drop(&mut self) {
        for function in self.functions.get_mut().drain(..) {
            unsafe { drop(Box::from_raw(function)) };
        }
    }
}

struct Restore<'a>(&'a Cell<Option<Active>>, Option<Active>);

impl Drop for Restore<'_> {
    fn drop(&mut self) {
        self.0.set(self.1);
    }
}

fn enter<'s>(
    scope: &mut PinScope<'s, '_>,
    env: &Environment,
    frame: &Frame,
    invoke: impl FnOnce() -> Handle,
) -> Option<Js<'s>> {
    let active = Active {
        // C calls only see this pointer while the stack-bound activation is live.
        scope: (scope as *mut PinScope<'_, '_>).cast(),
        frame,
    };
    let restore = Restore(&env.active, env.active.replace(Some(active)));
    let handle = invoke();
    drop(restore);
    if let Some(error) = frame.pending.take() {
        let error = Local::new(scope, error);
        scope.throw_exception(error);
        return None;
    }
    if frame.groups.borrow().len() != 1 {
        crate::throw_error(scope, "Node-API handle scopes were not closed");
        return None;
    }
    local(scope, handle).ok()
}

fn api(
    env: Env,
    allow_pending: bool,
    operation: impl for<'s> FnOnce(&Environment, &Frame, &mut PinScope<'s, '_>) -> Api<()>,
) -> Status {
    let Some(env) = (unsafe { env.as_ref() }) else {
        return INVALID_ARG;
    };
    let Some(Active { scope, frame }) = env.active.get() else {
        return env.finish(Err(FAILURE));
    };
    let frame = unsafe { &*frame };
    if !allow_pending && frame.pending.borrow().is_some() {
        return env.finish(Err(PENDING_EXCEPTION));
    }
    // An API call gets its own V8 scopes. Native callbacks entered by JS
    // temporarily replace this activation; no mutable Rust borrow of the
    // environment is held across JS execution.
    v8::scope!(let scope, unsafe { &mut *scope });
    v8::tc_scope!(let scope, scope);
    let outcome = operation(env, frame, scope);
    if let Some(error) = scope.exception() {
        frame.pending.replace(Some(Global::new(scope, error)));
        env.finish(Err(PENDING_EXCEPTION))
    } else {
        env.finish(outcome)
    }
}

macro_rules! api {
    ($name:ident($($arg:ident: $ty:ty),*) |$env:tt, $frame:tt, $scope:tt| $body:block) => {
        #[unsafe(no_mangle)]
        unsafe extern "C" fn $name(raw_env: Env, $($arg: $ty),*) -> Status {
            api(raw_env, false, |$env, $frame, $scope| $body)
        }
    };
}

fn root(frame: &Frame, scope: &mut PinScope<'_, '_>, value: Js<'_>) -> Handle {
    let handle = Box::into_raw(Box::new(Global::new(scope, value)));
    frame
        .groups
        .borrow_mut()
        .last_mut()
        .unwrap()
        .values
        .push(handle);
    handle
}

fn local<'s>(scope: &PinScope<'s, '_>, handle: Handle) -> Api<Js<'s>> {
    let value = unsafe { handle.as_ref() }.ok_or(INVALID_ARG)?;
    Ok(Local::new(scope, value))
}

fn typed<'s, T>(scope: &PinScope<'s, '_>, handle: Handle, status: Status) -> Api<Local<'s, T>>
where
    Local<'s, T>: TryFrom<Js<'s>>,
{
    Local::<T>::try_from(local(scope, handle)?).map_err(|_| status)
}

fn out<T>(result: *mut T) -> Api<NonNull<T>> {
    NonNull::new(result).ok_or(INVALID_ARG)
}

fn store<T>(result: *mut T, value: T) -> Api<()> {
    unsafe { out(result)?.write(value) };
    Ok(())
}

fn optional<T>(result: *mut T, value: T) {
    if let Some(result) = NonNull::new(result) {
        unsafe { result.write(value) };
    }
}

fn value_out(
    frame: &Frame,
    scope: &mut PinScope<'_, '_>,
    result: *mut Handle,
    value: Js<'_>,
) -> Api<()> {
    let result = out(result)?;
    unsafe { result.write(root(frame, scope, value)) };
    Ok(())
}

fn input<'a, T>(data: *const T, len: usize) -> Api<&'a [T]> {
    if len == 0 {
        return Ok(&[]);
    }
    if data.is_null() || len > isize::MAX as usize / size_of::<T>() {
        return Err(INVALID_ARG);
    }
    Ok(unsafe { slice::from_raw_parts(data, len) })
}

fn bytes<'a>(data: *const c_char, len: usize) -> Api<&'a [u8]> {
    if data.is_null() {
        return Err(INVALID_ARG);
    }
    if len == usize::MAX {
        return Ok(unsafe { CStr::from_ptr(data) }.to_bytes());
    }
    input(data.cast(), len)
}

fn utf8<'s>(
    scope: &PinScope<'s, '_>,
    text: *const c_char,
    len: usize,
) -> Api<Local<'s, v8::String>> {
    v8::String::new_from_utf8(scope, bytes(text, len)?, v8::NewStringType::Normal).ok_or(FAILURE)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn napi_module_register(module: *const Module) {
    if let Some(module) = unsafe { module.as_ref() }
        && module.version == 1
    {
        REGISTRATION.with(|slot| {
            if slot.get().is_some() {
                slot.set(Some(module.register));
            }
        });
    }
}

fn load(path: &str) -> Result<Register, String> {
    let path_key = std::fs::canonicalize(path).unwrap_or_else(|_| path.into());
    let mut cache = LIBRARIES.lock().unwrap();
    if let Some(&register) = cache.get(&path_key) {
        return register.ok_or_else(|| format!("Module did not self-register: '{path}'."));
    }
    REGISTRATION.with(|slot| slot.set(Some(None)));
    let library = unsafe { libloading::Library::new(path) };
    let registered = REGISTRATION.with(|slot| slot.replace(None).flatten());
    let library = library.map_err(|error| {
        #[cfg(windows)]
        {
            let reason = std::error::Error::source(&error)
                .map(|source| source.to_string())
                .unwrap_or_else(|| error.to_string());
            format!("{reason}\n{path}")
        }
        #[cfg(not(windows))]
        {
            error.to_string()
        }
    })?;
    let register = registered.or_else(|| unsafe {
        library
            .get::<Register>(b"napi_register_module_v1\0")
            .ok()
            .map(|symbol| *symbol)
    });
    // Addon callbacks, native threads and external destructors may retain code
    // addresses beyond an individual isolate. Do not unload a successful dlopen.
    std::mem::forget(library);
    cache.insert(path_key, register);
    register.ok_or_else(|| format!("Module did not self-register: '{path}'."))
}

fn dlopen_failed(scope: &mut PinScope<'_, '_>, message: &str) {
    if let Some(error) = crate::host::coded_error(scope, message, &[("code", "ERR_DLOPEN_FAILED")])
    {
        scope.throw_exception(error);
    }
}

pub(crate) fn open_addon<'s>(
    scope: &mut PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut returned: v8::ReturnValue<'_, Value>,
) {
    let Ok(path) = Local::<v8::String>::try_from(args.get(0)) else {
        return;
    };
    let path = path.to_rust_string_lossy(scope);
    let exports = args.get(1);
    if exports.is_undefined() {
        dlopen_failed(scope, "module.exports must not be undefined");
        return;
    }
    let Ok(buffer_prototype) = Local::<v8::Object>::try_from(args.get(2)) else {
        return;
    };
    let register = match load(&path) {
        Ok(register) => register,
        Err(error) => {
            dlopen_failed(scope, &error);
            return;
        }
    };
    let wrap_key = v8::Private::new(scope, None);
    let env = Rc::new(Environment {
        active: Cell::new(None),
        error: Cell::new(ErrorInfo {
            message: ptr::null(),
            engine_reserved: ptr::null_mut(),
            engine_error_code: 0,
            status: 0,
        }),
        buffer_prototype: Global::new(scope, buffer_prototype),
        wrap_key: Global::new(scope, wrap_key),
        functions: RefCell::new(Vec::new()),
        refs: RefCell::new(HashMap::new()),
        deferred: RefCell::new(HashMap::new()),
        finalizers: RefCell::new(HashMap::new()),
        next_id: Cell::new(1),
        instance: Cell::new(None),
    });
    if scope.get_slot::<Addons>().is_none() {
        scope.set_slot(Addons::default());
    }
    scope
        .get_slot_mut::<Addons>()
        .unwrap()
        .environments
        .push(Rc::clone(&env));
    let frame = Frame::new();
    let exports_handle = root(&frame, scope, exports);
    if let Some(value) = enter(scope, &env, &frame, || {
        let result = unsafe { register(&*env, exports_handle) };
        if result.is_null() {
            exports_handle
        } else {
            result
        }
    }) {
        returned.set(value);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn napi_get_last_error_info(env: Env, result: *mut *const ErrorInfo) -> Status {
    let Some(env) = (unsafe { env.as_ref() }) else {
        return INVALID_ARG;
    };
    store(result, env.error.as_ptr().cast_const())
        .err()
        .unwrap_or(0)
}

fn open_scope(env: Env, result: *mut *mut c_void, escapable: bool) -> Status {
    api(env, true, |env, frame, _| {
        let result = out(result)?;
        let id = env.id();
        frame.groups.borrow_mut().push(HandleGroup {
            values: Vec::new(),
            escapable,
            escaped: false,
            id,
        });
        unsafe { result.write(id as *mut c_void) };
        Ok(())
    })
}

fn close_scope(env: Env, handle: *mut c_void, escapable: bool) -> Status {
    api(env, true, |_, frame, _| {
        let mut groups = frame.groups.borrow_mut();
        if groups.len() == 1
            || !groups
                .last()
                .is_some_and(|g| g.id == handle as usize && g.escapable == escapable)
        {
            return Err(SCOPE_MISMATCH);
        }
        groups.pop();
        Ok(())
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn napi_open_handle_scope(env: Env, result: *mut *mut c_void) -> Status {
    open_scope(env, result, false)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn napi_open_escapable_handle_scope(
    env: Env,
    result: *mut *mut c_void,
) -> Status {
    open_scope(env, result, true)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn napi_close_handle_scope(env: Env, handle: *mut c_void) -> Status {
    close_scope(env, handle, false)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn napi_close_escapable_handle_scope(env: Env, handle: *mut c_void) -> Status {
    close_scope(env, handle, true)
}

api!(napi_escape_handle(handle: *mut c_void, escapee: Handle, result: *mut Handle) |_, frame, scope| {
    let result = out(result)?;
    let mut groups = frame.groups.borrow_mut();
    let n = groups.len();
    let group = &mut groups[n - 1];
    if !group.escapable || group.id != handle as usize { return Err(SCOPE_MISMATCH); }
    if group.escaped { return Err(ESCAPE_TWICE); }
    let value = local(scope, escapee)?;
    let escaped = Box::into_raw(Box::new(Global::new(scope, value)));
    group.escaped = true;
    groups[n - 2].values.push(escaped);
    unsafe { result.write(escaped) };
    Ok(())
});

macro_rules! create {
    ($name:ident($($arg:ident: $ty:ty),*) |$scope:ident| $value:expr) => {
        api!($name($($arg: $ty,)* result: *mut Handle) |_, frame, $scope| {
            out(result)?;
            let value = $value;
            value_out(frame, $scope, result, value.into())
        });
    };
}

create!(napi_get_undefined() | scope | v8::undefined(scope));
create!(napi_get_null() | scope | v8::null(scope));
create!(napi_get_global() | scope | scope.get_current_context().global(scope));
create!(napi_get_boolean(value: bool) |scope| v8::Boolean::new(scope, value));
create!(napi_create_object() | scope | v8::Object::new(scope));
create!(napi_create_double(value: f64) |scope| v8::Number::new(scope, value));
create!(napi_create_int32(value: i32) |scope| v8::Integer::new(scope, value));
create!(napi_create_uint32(value: u32) |scope| v8::Integer::new_from_unsigned(scope, value));
create!(napi_create_int64(value: i64) |scope| v8::Number::new(scope, value as f64));
create!(napi_create_array() | scope | v8::Array::new(scope, 0));
create!(napi_create_array_with_length(length: usize) |scope| {
    let length = u32::try_from(length).map_err(|_| INVALID_ARG)?;
    if let Ok(length) = i32::try_from(length) {
        v8::Array::new(scope, length)
    } else {
        return Err(INVALID_ARG);
    }
});
create!(napi_create_string_utf8(text: *const c_char, length: usize) |scope| utf8(scope, text, length)?);
create!(napi_create_string_latin1(text: *const c_char, length: usize) |scope| {
    v8::String::new_from_one_byte(scope, bytes(text, length)?, v8::NewStringType::Normal).ok_or(FAILURE)?
});
create!(napi_create_string_utf16(text: *const u16, length: usize) |scope| {
    if text.is_null() { return Err(INVALID_ARG); }
    let mut length = length;
    if length == usize::MAX {
        length = 0;
        while unsafe { *text.add(length) } != 0 { length += 1; }
    }
    v8::String::new_from_two_byte(scope, input(text, length)?, v8::NewStringType::Normal).ok_or(FAILURE)?
});
create!(napi_create_symbol(description: Handle) |scope| {
    let name = if description.is_null() { None } else { Some(typed(scope, description, STRING_EXPECTED)?) };
    v8::Symbol::new(scope, name)
});
create!(napi_create_bigint_int64(value: i64) |scope| v8::BigInt::new_from_i64(scope, value));
create!(napi_create_bigint_uint64(value: u64) |scope| v8::BigInt::new_from_u64(scope, value));

macro_rules! test_value {
    ($name:ident, $method:ident) => {
        api!($name(value: Handle, result: *mut bool) |_, _, scope| {
            store(result, local(scope, value)?.$method())
        });
    };
}

test_value!(napi_is_array, is_array);
test_value!(napi_is_error, is_native_error);
test_value!(napi_is_promise, is_promise);
test_value!(napi_is_arraybuffer, is_array_buffer);
test_value!(napi_is_typedarray, is_typed_array);
test_value!(napi_is_dataview, is_data_view);

api!(napi_typeof(value: Handle, result: *mut c_int) |_, _, scope| {
    let value = local(scope, value)?;
    let kind = if value.is_undefined() { 0 }
        else if value.is_null() { 1 }
        else if value.is_boolean() { 2 }
        else if value.is_number() { 3 }
        else if value.is_string() { 4 }
        else if value.is_symbol() { 5 }
        else if value.is_function() { 7 }
        else if value.is_external() { 8 }
        else if value.is_big_int() { 9 }
        else { 6 };
    store(result, kind)
});

api!(napi_strict_equals(left: Handle, right: Handle, result: *mut bool) |_, _, scope| {
    store(result, local(scope, left)?.strict_equals(local(scope, right)?))
});

macro_rules! get_number {
    ($name:ident, $ty:ty, $method:ident) => {
        api!($name(value: Handle, result: *mut $ty) |_, _, scope| {
            let value = local(scope, value)?;
            if !value.is_number() { return Err(NUMBER_EXPECTED); }
            store(result, value.$method(scope).ok_or(FAILURE)?)
        });
    };
}

get_number!(napi_get_value_double, f64, number_value);
get_number!(napi_get_value_int32, i32, int32_value);
get_number!(napi_get_value_uint32, u32, uint32_value);

api!(napi_get_value_int64(value: Handle, result: *mut i64) |_, _, scope| {
    let value = typed::<v8::Number>(scope, value, NUMBER_EXPECTED)?.value();
    store(result, if value.is_finite() { value as i64 } else { 0 })
});

api!(napi_get_value_bool(value: Handle, result: *mut bool) |_, _, scope| {
    store(result, typed::<v8::Boolean>(scope, value, BOOLEAN_EXPECTED)?.value())
});

api!(napi_get_array_length(value: Handle, result: *mut u32) |_, _, scope| {
    store(result, typed::<v8::Array>(scope, value, ARRAY_EXPECTED)?.length())
});

macro_rules! get_string {
    ($name:ident, $ty:ty, |$value:ident, $scope:ident| $size:expr, |$buf:ident| $write:expr) => {
        api!($name(value: Handle, buffer: *mut $ty, capacity: usize, result: *mut usize) |_, _, $scope| {
            let $value = typed::<v8::String>($scope, value, STRING_EXPECTED)?;
            if buffer.is_null() { return store(result, $size); }
            if capacity > isize::MAX as usize / size_of::<$ty>() { return Err(INVALID_ARG); }
            let written = if capacity == 0 {
                0
            } else {
                let $buf = unsafe { slice::from_raw_parts_mut(buffer.cast::<std::mem::MaybeUninit<$ty>>(), capacity - 1) };
                let written = $write;
                unsafe { buffer.add(written).write(0) };
                written
            };
            optional(result, written);
            Ok(())
        });
    };
}

get_string!(
    napi_get_value_string_utf8,
    c_char,
    |value, scope| value.utf8_length(scope),
    |buffer| {
        let buffer = unsafe { slice::from_raw_parts_mut(buffer.as_mut_ptr().cast(), buffer.len()) };
        value.write_utf8_uninit_v2(scope, buffer, v8::WriteFlags::kReplaceInvalidUtf8, None)
    }
);
get_string!(
    napi_get_value_string_latin1,
    c_char,
    |value, scope| value.length(),
    |buffer| {
        let count = value.length().min(buffer.len());
        let buffer = unsafe { slice::from_raw_parts_mut(buffer.as_mut_ptr().cast(), count) };
        value.write_one_byte_uninit_v2(scope, 0, buffer, v8::WriteFlags::empty());
        count
    }
);
get_string!(
    napi_get_value_string_utf16,
    u16,
    |value, scope| value.length(),
    |buffer| {
        let count = value.length().min(buffer.len());
        let mut units = vec![0; count];
        value.write_v2(scope, 0, &mut units, v8::WriteFlags::empty());
        for (dest, unit) in buffer.iter_mut().zip(units) {
            dest.write(unit);
        }
        count
    }
);

create!(napi_coerce_to_bool(value: Handle) |scope| {
    let value = local(scope, value)?.boolean_value(scope);
    v8::Boolean::new(scope, value)
});
create!(napi_coerce_to_number(value: Handle) |scope| local(scope, value)?.to_number(scope).ok_or(FAILURE)?);
create!(napi_coerce_to_object(value: Handle) |scope| local(scope, value)?.to_object(scope).ok_or(FAILURE)?);
create!(napi_coerce_to_string(value: Handle) |scope| local(scope, value)?.to_string(scope).ok_or(FAILURE)?);

create!(napi_get_prototype(value: Handle) |scope| typed::<v8::Object>(scope, value, OBJECT_EXPECTED)?.get_prototype(scope).ok_or(FAILURE)?);
create!(napi_get_property_names(value: Handle) |scope| {
    typed::<v8::Object>(scope, value, OBJECT_EXPECTED)?.get_property_names(scope, v8::GetPropertyNamesArgs::default()).ok_or(FAILURE)?
});

macro_rules! property {
    ($name:ident, $key:ident: $ty:ty, |$scope:ident, $object:ident, $k:ident| $value:expr) => {
        create!($name(object: Handle, $key: $ty) |$scope| {
            let $object = typed::<v8::Object>($scope, object, OBJECT_EXPECTED)?;
            let $k = $key;
            $value.ok_or(FAILURE)?
        });
    };
}

property!(napi_get_property, key: Handle, |scope, object, key| object.get(scope, local(scope, key)?));
property!(napi_get_named_property, key: *const c_char, |scope, object, key| object.get(scope, utf8(scope, key, usize::MAX)?.into()));
property!(napi_get_element, index: u32, |scope, object, index| object.get_index(scope, index));

macro_rules! property_bool {
    ($name:ident, $key:ident: $ty:ty, |$scope:ident, $object:ident, $k:ident| $value:expr) => {
        api!($name(object: Handle, $key: $ty, result: *mut bool) |_, _, $scope| {
            out(result)?;
            let $object = typed::<v8::Object>($scope, object, OBJECT_EXPECTED)?;
            let $k = $key;
            store(result, $value.ok_or(FAILURE)?)
        });
    };
}

property_bool!(napi_has_property, key: Handle, |scope, object, key| object.has(scope, local(scope, key)?));
property_bool!(napi_has_named_property, key: *const c_char, |scope, object, key| object.has(scope, utf8(scope, key, usize::MAX)?.into()));
property_bool!(napi_has_own_property, key: Handle, |scope, object, key| object.has_own_property(scope, typed::<v8::Name>(scope, key, NAME_EXPECTED)?));
property_bool!(napi_delete_property, key: Handle, |scope, object, key| object.delete(scope, local(scope, key)?));
property_bool!(napi_has_element, index: u32, |scope, object, index| object.has_index(scope, index));
property_bool!(napi_delete_element, index: u32, |scope, object, index| object.delete_index(scope, index));

macro_rules! set_property {
    ($name:ident, $key:ident: $ty:ty, |$scope:ident, $object:ident, $k:ident, $value:ident| $setter:expr) => {
        api!($name(object: Handle, $key: $ty, value: Handle) |_, _, $scope| {
            let $object = typed::<v8::Object>($scope, object, OBJECT_EXPECTED)?;
            let $k = $key;
            let $value = local($scope, value)?;
            $setter.ok_or(FAILURE)?;
            Ok(())
        });
    };
}

set_property!(napi_set_property, key: Handle, |scope, object, key, value| object.set(scope, local(scope, key)?, value));
set_property!(napi_set_named_property, key: *const c_char, |scope, object, key, value| object.set(scope, utf8(scope, key, usize::MAX)?.into(), value));
set_property!(napi_set_element, index: u32, |scope, object, index, value| object.set_index(scope, index, value));

type MakeError = for<'s> fn(&PinScope<'s, '_>, Local<'s, v8::String>) -> Js<'s>;

fn make_error<'s>(
    scope: &PinScope<'s, '_>,
    kind: MakeError,
    code: Option<Local<'s, v8::String>>,
    message: Local<'s, v8::String>,
) -> Api<Js<'s>> {
    let error = kind(scope, message);
    if let Some(code) = code {
        let object = Local::<v8::Object>::try_from(error).map_err(|_| FAILURE)?;
        let key = v8::String::new(scope, "code").ok_or(FAILURE)?;
        object
            .create_data_property(scope, key.into(), code.into())
            .ok_or(FAILURE)?;
    }
    Ok(error)
}

macro_rules! error_api {
    ($create:ident, $throw:ident, $kind:ident) => {
        create!($create(code: Handle, message: Handle) |scope| {
            let code = if code.is_null() { None } else { Some(typed(scope, code, STRING_EXPECTED)?) };
            let message = typed(scope, message, STRING_EXPECTED)?;
            make_error(scope, v8::Exception::$kind, code, message)?
        });
        api!($throw(code: *const c_char, message: *const c_char) |_, frame, scope| {
            let code = if code.is_null() { None } else { Some(utf8(scope, code, usize::MAX)?) };
            let message = utf8(scope, message, usize::MAX)?;
            let error = make_error(scope, v8::Exception::$kind, code, message)?;
            frame.pending.replace(Some(Global::new(scope, error)));
            Ok(())
        });
    };
}

error_api!(napi_create_error, napi_throw_error, error);
error_api!(napi_create_type_error, napi_throw_type_error, type_error);
error_api!(napi_create_range_error, napi_throw_range_error, range_error);
error_api!(
    napi_create_syntax_error,
    napi_throw_syntax_error,
    syntax_error
);

api!(napi_throw(error: Handle) |_, frame, scope| {
    let error = local(scope, error)?;
    frame.pending.replace(Some(Global::new(scope, error)));
    Ok(())
});

#[unsafe(no_mangle)]
unsafe extern "C" fn napi_is_exception_pending(env: Env, result: *mut bool) -> Status {
    api(env, true, |_, frame, _| {
        store(result, frame.pending.borrow().is_some())
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn napi_get_and_clear_last_exception(env: Env, result: *mut Handle) -> Status {
    api(env, true, |_, frame, scope| {
        out(result)?;
        let value = match frame.pending.take() {
            Some(error) => Local::new(scope, error),
            None => v8::undefined(scope).into(),
        };
        value_out(frame, scope, result, value)
    })
}

fn function<'s>(
    scope: &mut PinScope<'s, '_>,
    env: &Environment,
    name: Option<Local<'s, v8::String>>,
    callback: Callback,
    data: *mut c_void,
    constructor: bool,
) -> Api<Local<'s, v8::Function>> {
    let native = Box::new(NativeFunction {
        env,
        callback,
        data,
    });
    let native = Box::into_raw(native);
    env.functions.borrow_mut().push(native);
    let external = v8::External::new(scope, native.cast());
    let behavior = if constructor {
        v8::ConstructorBehavior::Allow
    } else {
        v8::ConstructorBehavior::Throw
    };
    let function = v8::Function::builder(call_native)
        .data(external.into())
        .constructor_behavior(behavior)
        .build(scope)
        .ok_or(FAILURE)?;
    if let Some(name) = name {
        function.set_name(name);
    }
    Ok(function)
}

fn call_native<'s>(
    scope: &mut PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut returned: v8::ReturnValue<'_, Value>,
) {
    let external = Local::<v8::External>::try_from(args.data()).unwrap();
    let native = unsafe { &*external.value().cast::<NativeFunction>() };
    let env = unsafe { &*native.env };
    let frame = Frame::new();
    let args_list = (0..args.length())
        .map(|index| root(&frame, scope, args.get(index)))
        .collect();
    let info = CallbackInfo {
        env,
        args: args_list,
        receiver: root(&frame, scope, args.this().into()),
        new_target: if args.is_construct_call() {
            root(&frame, scope, args.new_target())
        } else {
            ptr::null_mut()
        },
        data: native.data,
    };
    if let Some(value) = enter(scope, env, &frame, || unsafe {
        (native.callback)(env, &info)
    }) {
        returned.set(value);
    }
}

api!(napi_create_function(name: *const c_char, len: usize, callback: Option<Callback>, data: *mut c_void, result: *mut Handle) |env, frame, scope| {
    out(result)?;
    let name = if name.is_null() { None } else { Some(utf8(scope, name, len)?) };
    let function = function(scope, env, name, callback.ok_or(INVALID_ARG)?, data, true)?;
    value_out(frame, scope, result, function.into())
});

fn callback_info(info: *const CallbackInfo, env: &Environment) -> Api<&CallbackInfo> {
    let info = unsafe { info.as_ref() }.ok_or(INVALID_ARG)?;
    if !ptr::eq(info.env, env) {
        return Err(INVALID_ARG);
    }
    Ok(info)
}

api!(napi_get_cb_info(info: *const CallbackInfo, argc: *mut usize, argv: *mut Handle, this: *mut Handle, data: *mut *mut c_void) |env, frame, scope| {
    let info = callback_info(info, env)?;
    if !argv.is_null() {
        let argc = out(argc)?;
        let capacity = unsafe { argc.read() };
        if capacity > isize::MAX as usize / size_of::<Handle>() { return Err(INVALID_ARG); }
        let length = capacity.min(info.args.len());
        unsafe { ptr::copy_nonoverlapping(info.args.as_ptr(), argv, length) };
        if capacity > length {
            let undefined = v8::undefined(scope).into();
            let undefined = root(frame, scope, undefined);
            for i in length..capacity { unsafe { argv.add(i).write(undefined) }; }
        }
    }
    optional(argc, info.args.len());
    optional(this, info.receiver);
    optional(data, info.data);
    Ok(())
});

api!(napi_get_new_target(info: *const CallbackInfo, result: *mut Handle) |env, _, _| {
    store(result, callback_info(info, env)?.new_target)
});

fn arguments<'s>(scope: &PinScope<'s, '_>, argc: usize, argv: *const Handle) -> Api<Vec<Js<'s>>> {
    if argc > c_int::MAX as usize {
        return Err(INVALID_ARG);
    }
    input(argv, argc)?
        .iter()
        .map(|&handle| local(scope, handle))
        .collect()
}

api!(napi_call_function(receiver: Handle, function: Handle, argc: usize, argv: *const Handle, result: *mut Handle) |_, frame, scope| {
    let receiver = local(scope, receiver)?;
    let function = typed::<v8::Function>(scope, function, FUNCTION_EXPECTED)?;
    let args = arguments(scope, argc, argv)?;
    let value = function.call(scope, receiver, &args).ok_or(FAILURE)?;
    if !result.is_null() { value_out(frame, scope, result, value)?; }
    Ok(())
});

create!(napi_new_instance(function: Handle, argc: usize, argv: *const Handle) |scope| {
    let function = typed::<v8::Function>(scope, function, FUNCTION_EXPECTED)?;
    let args = arguments(scope, argc, argv)?;
    function.new_instance(scope, &args).ok_or(FAILURE)?
});

api!(napi_instanceof(value: Handle, constructor: Handle, result: *mut bool) |_, _, scope| {
    out(result)?;
    let value = local(scope, value)?;
    let constructor = typed::<v8::Function>(scope, constructor, FUNCTION_EXPECTED)?;
    store(result, value.instance_of(scope, constructor.into()).ok_or(FAILURE)?)
});

#[repr(C)]
struct Property {
    utf8name: *const c_char,
    name: Handle,
    method: Option<Callback>,
    getter: Option<Callback>,
    setter: Option<Callback>,
    value: Handle,
    attributes: c_int,
    data: *mut c_void,
}

fn define<'s>(
    scope: &mut PinScope<'s, '_>,
    env: &Environment,
    object: Local<'s, v8::Object>,
    property: &Property,
) -> Api<()> {
    let key: Local<v8::Name> = if property.utf8name.is_null() {
        typed(scope, property.name, NAME_EXPECTED)?
    } else {
        utf8(scope, property.utf8name, usize::MAX)?.into()
    };
    let name = Local::<v8::String>::try_from(key).ok();
    let mut descriptor = if property.getter.is_some() || property.setter.is_some() {
        let mut accessor = |callback| match callback {
            Some(callback) => {
                function(scope, env, None, callback, property.data, false).map(Into::into)
            }
            None => Ok(v8::undefined(scope).into()),
        };
        let get = accessor(property.getter)?;
        let set = accessor(property.setter)?;
        v8::PropertyDescriptor::new_from_get_set(get, set)
    } else {
        let value = if let Some(method) = property.method {
            function(scope, env, name, method, property.data, false)?.into()
        } else if property.value.is_null() {
            v8::undefined(scope).into()
        } else {
            local(scope, property.value)?
        };
        v8::PropertyDescriptor::new_from_value_writable(value, property.attributes & 1 != 0)
    };
    descriptor.set_enumerable(property.attributes & 2 != 0);
    descriptor.set_configurable(property.attributes & 4 != 0);
    object
        .define_property(scope, key, &descriptor)
        .filter(|defined| *defined)
        .ok_or(FAILURE)?;
    Ok(())
}

api!(napi_define_properties(object: Handle, count: usize, properties: *const Property) |env, _, scope| {
    let object = typed(scope, object, OBJECT_EXPECTED)?;
    for property in input(properties, count)? { define(scope, env, object, property)?; }
    Ok(())
});

api!(napi_define_class(name: *const c_char, len: usize, constructor: Option<Callback>, data: *mut c_void, count: usize, properties: *const Property, result: *mut Handle) |env, frame, scope| {
    out(result)?;
    let name = utf8(scope, name, len)?;
    let properties = input(properties, count)?;
    let class = function(scope, env, Some(name), constructor.ok_or(INVALID_ARG)?, data, true)?;
    let key = v8::String::new(scope, "prototype").ok_or(FAILURE)?;
    let prototype = class.get(scope, key.into()).ok_or(FAILURE)?;
    let prototype = Local::<v8::Object>::try_from(prototype).map_err(|_| FAILURE)?;
    for property in properties {
        let target = if property.attributes & (1 << 10) != 0 { class.into() } else { prototype };
        define(scope, env, target, property)?;
    }
    value_out(frame, scope, result, class.into())
});

impl ReferenceValue {
    fn new(scope: &mut PinScope<'_, '_>, value: Js<'_>, count: u32) -> Self {
        if count != 0 {
            Self::Strong(Global::new(scope, value))
        } else if value.is_object() || value.is_symbol() || value.is_external() {
            Self::Weak(v8::Weak::new(scope, value))
        } else {
            Self::Empty
        }
    }

    fn get<'s>(&self, scope: &PinScope<'s, '_>) -> Option<Js<'s>> {
        match self {
            Self::Strong(value) => Some(Local::new(scope, value)),
            Self::Weak(value) => value.to_local(scope),
            Self::Empty => None,
        }
    }
}

fn reference(
    env: &Environment,
    scope: &mut PinScope<'_, '_>,
    value: Js<'_>,
    count: u32,
) -> *mut c_void {
    let id = env.id();
    let value = ReferenceValue::new(scope, value, count);
    env.refs.borrow_mut().insert(id, Reference { count, value });
    id as *mut c_void
}

api!(napi_create_reference(value: Handle, count: u32, result: *mut *mut c_void) |env, _, scope| {
    out(result)?;
    let value = local(scope, value)?;
    if !value.is_object() && !value.is_symbol() && !value.is_external() { return Err(INVALID_ARG); }
    store(result, reference(env, scope, value, count))
});

#[unsafe(no_mangle)]
unsafe extern "C" fn napi_delete_reference(env: Env, handle: *mut c_void) -> Status {
    let Some(env) = (unsafe { env.as_ref() }) else {
        return INVALID_ARG;
    };
    env.finish(
        env.refs
            .borrow_mut()
            .remove(&(handle as usize))
            .map(|_| ())
            .ok_or(INVALID_ARG),
    )
}

api!(napi_reference_ref(handle: *mut c_void, result: *mut u32) |env, _, scope| {
    let mut refs = env.refs.borrow_mut();
    let reference = refs.get_mut(&(handle as usize)).ok_or(INVALID_ARG)?;
    if reference.count == 0 {
        let value = reference.value.get(scope).ok_or(FAILURE)?;
        reference.value = ReferenceValue::new(scope, value, 1);
    }
    reference.count = reference.count.checked_add(1).ok_or(FAILURE)?;
    optional(result, reference.count);
    Ok(())
});

api!(napi_reference_unref(handle: *mut c_void, result: *mut u32) |env, _, scope| {
    let mut refs = env.refs.borrow_mut();
    let reference = refs.get_mut(&(handle as usize)).ok_or(INVALID_ARG)?;
    reference.count = reference.count.checked_sub(1).ok_or(FAILURE)?;
    if reference.count == 0 {
        let value = reference.value.get(scope).ok_or(FAILURE)?;
        reference.value = ReferenceValue::new(scope, value, 0);
    }
    optional(result, reference.count);
    Ok(())
});

api!(napi_get_reference_value(handle: *mut c_void, result: *mut Handle) |env, frame, scope| {
    let refs = env.refs.borrow();
    match refs.get(&(handle as usize)).ok_or(INVALID_ARG)?.value.get(scope) {
        Some(value) => value_out(frame, scope, result, value),
        None => store(result, ptr::null_mut()),
    }
});

api!(napi_create_promise(deferred: *mut *mut c_void, promise: *mut Handle) |env, frame, scope| {
    out(deferred)?;
    out(promise)?;
    let resolver = v8::PromiseResolver::new(scope).ok_or(FAILURE)?;
    let value = resolver.get_promise(scope);
    let id = env.id();
    env.deferred.borrow_mut().insert(id, Global::new(scope, resolver));
    store(deferred, id as *mut c_void)?;
    value_out(frame, scope, promise, value.into())
});

macro_rules! settle {
    ($name:ident, $method:ident) => {
        api!($name(deferred: *mut c_void, value: Handle) |env, _, scope| {
            let value = local(scope, value)?;
            let resolver = env.deferred.borrow_mut().remove(&(deferred as usize)).ok_or(INVALID_ARG)?;
            let resolver = Local::new(scope, resolver);
            resolver.$method(scope, value).filter(|settled| *settled).ok_or(FAILURE)?;
            Ok(())
        });
    };
}

settle!(napi_resolve_deferred, resolve);
settle!(napi_reject_deferred, reject);

#[repr(C)]
struct NodeVersion {
    major: u32,
    minor: u32,
    patch: u32,
    release: &'static c_char,
}

static NODE_VERSION: LazyLock<NodeVersion> = LazyLock::new(|| {
    let mut version = crate::host::NODE_VERSION
        .split('.')
        .map(|part| part.parse().unwrap());
    NodeVersion {
        major: version.next().unwrap(),
        minor: version.next().unwrap(),
        patch: version.next().unwrap(),
        release: unsafe { &*c"node".as_ptr() },
    }
});

api!(napi_get_version(result: *mut u32) |_, _, _| { store(result, API_VERSION) });
api!(napi_get_node_version(result: *mut *const NodeVersion) |_, _, _| { store(result, &*NODE_VERSION) });

fn arraybuffer<'s>(scope: &mut PinScope<'s, '_>, length: usize) -> Api<Local<'s, v8::ArrayBuffer>> {
    if length > v8::TypedArray::MAX_BYTE_LENGTH {
        return Err(INVALID_ARG);
    }
    let backing = v8::ArrayBuffer::new_backing_store_with_mode(
        scope,
        length,
        v8::BackingStoreOnFailureMode::ReturnNull,
    )
    .ok_or(FAILURE)?;
    Ok(v8::ArrayBuffer::with_backing_store(
        scope,
        &backing.make_shared(),
    ))
}

api!(napi_create_arraybuffer(length: usize, data: *mut *mut c_void, result: *mut Handle) |_, frame, scope| {
    out(result)?;
    let buffer = arraybuffer(scope, length)?;
    optional(data, buffer.data().map_or(ptr::null_mut(), NonNull::as_ptr));
    value_out(frame, scope, result, buffer.into())
});

api!(napi_get_arraybuffer_info(value: Handle, data: *mut *mut c_void, length: *mut usize) |_, _, scope| {
    let buffer = typed::<v8::ArrayBuffer>(scope, value, ARRAYBUFFER_EXPECTED)?;
    optional(data, buffer.data().map_or(ptr::null_mut(), NonNull::as_ptr));
    optional(length, buffer.byte_length());
    Ok(())
});

api!(napi_create_external_arraybuffer(data: *mut c_void, length: usize, _callback: Option<Finalize>, _hint: *mut c_void, result: *mut Handle) |_, _, _| {
    out(result)?;
    if data.is_null() && length != 0 { return Err(INVALID_ARG); }
    Err(NO_EXTERNAL_BUFFERS)
});

api!(napi_detach_arraybuffer(value: Handle) |_, _, scope| {
    let buffer = typed::<v8::ArrayBuffer>(scope, value, ARRAYBUFFER_EXPECTED)?;
    if !buffer.is_detachable() { return Err(20); }
    buffer.detach(None).filter(|detached| *detached).ok_or(FAILURE)?;
    Ok(())
});

api!(napi_is_detached_arraybuffer(value: Handle, result: *mut bool) |_, _, scope| {
    let value = local(scope, value)?;
    let detached = Local::<v8::ArrayBuffer>::try_from(value).is_ok_and(|buffer| buffer.was_detached());
    store(result, detached)
});

macro_rules! typed_arrays {
    ($($id:literal: $array:ident, $test:ident, $width:literal);+ $(;)?) => {
        fn create_typed_array<'s>(
            scope: &PinScope<'s, '_>, kind: c_int, length: usize,
            buffer: Local<'s, v8::ArrayBuffer>, offset: usize,
        ) -> Api<Js<'s>> {
            let width = match kind { $($id => $width,)+ _ => return Err(INVALID_ARG) };
            if buffer.was_detached() || offset % width != 0
                || length.checked_mul(width).and_then(|n| n.checked_add(offset)).is_none_or(|end| end > buffer.byte_length())
            {
                return Err(INVALID_ARG);
            }
            match kind {
                $($id => v8::$array::new(scope, buffer, offset, length).map(Into::into).ok_or(FAILURE),)+
                _ => unreachable!(),
            }
        }

        fn typed_array_kind(value: Js<'_>) -> Api<c_int> {
            $(if value.$test() { return Ok($id); })+
            Err(INVALID_ARG)
        }
    };
}

typed_arrays! {
    0: Int8Array, is_int8_array, 1;
    1: Uint8Array, is_uint8_array, 1;
    2: Uint8ClampedArray, is_uint8_clamped_array, 1;
    3: Int16Array, is_int16_array, 2;
    4: Uint16Array, is_uint16_array, 2;
    5: Int32Array, is_int32_array, 4;
    6: Uint32Array, is_uint32_array, 4;
    7: Float32Array, is_float32_array, 4;
    8: Float64Array, is_float64_array, 8;
    9: BigInt64Array, is_big_int64_array, 8;
    10: BigUint64Array, is_big_uint64_array, 8;
}

create!(napi_create_typedarray(kind: c_int, length: usize, buffer: Handle, offset: usize) |scope| {
    let buffer = typed(scope, buffer, ARRAYBUFFER_EXPECTED)?;
    create_typed_array(scope, kind, length, buffer, offset)?
});

fn view_info(
    frame: &Frame,
    scope: &mut PinScope<'_, '_>,
    view: Local<v8::ArrayBufferView>,
    data: *mut *mut c_void,
    buffer: *mut Handle,
    offset: *mut usize,
) -> Api<()> {
    if !buffer.is_null() || !data.is_null() {
        let value = view.buffer(scope).ok_or(FAILURE)?;
        if !buffer.is_null() {
            value_out(frame, scope, buffer, value.into())?;
        }
        let address = value.data().map_or(ptr::null_mut(), |data| {
            data.as_ptr().wrapping_add(view.byte_offset())
        });
        optional(data, address);
    }
    optional(offset, view.byte_offset());
    Ok(())
}

api!(napi_get_typedarray_info(value: Handle, kind: *mut c_int, length: *mut usize, data: *mut *mut c_void, buffer: *mut Handle, offset: *mut usize) |_, frame, scope| {
    let array = typed::<v8::TypedArray>(scope, value, INVALID_ARG)?;
    optional(kind, typed_array_kind(array.into())?);
    optional(length, array.length());
    view_info(frame, scope, array.into(), data, buffer, offset)
});

create!(napi_create_dataview(length: usize, buffer: Handle, offset: usize) |scope| {
    let buffer = typed::<v8::ArrayBuffer>(scope, buffer, ARRAYBUFFER_EXPECTED)?;
    if buffer.was_detached() || offset.checked_add(length).is_none_or(|end| end > buffer.byte_length()) {
        return Err(INVALID_ARG);
    }
    v8::DataView::new(scope, buffer, offset, length)
});

api!(napi_get_dataview_info(value: Handle, length: *mut usize, data: *mut *mut c_void, buffer: *mut Handle, offset: *mut usize) |_, frame, scope| {
    let view = typed::<v8::DataView>(scope, value, INVALID_ARG)?;
    optional(length, view.byte_length());
    view_info(frame, scope, view.into(), data, buffer, offset)
});

fn buffer<'s>(
    env: &Environment,
    scope: &mut PinScope<'s, '_>,
    length: usize,
) -> Api<Local<'s, v8::Uint8Array>> {
    let backing = arraybuffer(scope, length)?;
    let view = v8::Uint8Array::new(scope, backing, 0, length).ok_or(FAILURE)?;
    let prototype = Local::new(scope, &env.buffer_prototype);
    view.set_prototype(scope, prototype.into())
        .filter(|set| *set)
        .ok_or(FAILURE)?;
    Ok(view)
}

fn is_buffer(env: &Environment, scope: &PinScope<'_, '_>, value: Js<'_>) -> Api<bool> {
    let Ok(array) = Local::<v8::Uint8Array>::try_from(value) else {
        return Ok(false);
    };
    let prototype = Local::new(scope, &env.buffer_prototype);
    let mut value = array.get_prototype(scope).ok_or(FAILURE)?;
    while let Ok(object) = Local::<v8::Object>::try_from(value) {
        if object == prototype {
            return Ok(true);
        }
        value = object.get_prototype(scope).ok_or(FAILURE)?;
    }
    Ok(false)
}

api!(napi_create_buffer(length: usize, data: *mut *mut c_void, result: *mut Handle) |env, frame, scope| {
    out(result)?;
    let value = buffer(env, scope, length)?;
    optional(data, value.data());
    value_out(frame, scope, result, value.into())
});

api!(napi_create_buffer_copy(length: usize, data: *const c_void, copied: *mut *mut c_void, result: *mut Handle) |env, frame, scope| {
    out(result)?;
    if data.is_null() && length != 0 { return Err(INVALID_ARG); }
    let value = buffer(env, scope, length)?;
    if length != 0 { unsafe { ptr::copy_nonoverlapping(data.cast::<u8>(), value.data().cast(), length) }; }
    optional(copied, value.data());
    value_out(frame, scope, result, value.into())
});

api!(napi_create_external_buffer(length: usize, data: *mut c_void, _callback: Option<Finalize>, _hint: *mut c_void, result: *mut Handle) |_, _, _| {
    out(result)?;
    if data.is_null() && length != 0 { return Err(INVALID_ARG); }
    Err(NO_EXTERNAL_BUFFERS)
});

api!(napi_is_buffer(value: Handle, result: *mut bool) |env, _, scope| {
    store(result, is_buffer(env, scope, local(scope, value)?)?)
});

api!(napi_get_buffer_info(value: Handle, data: *mut *mut c_void, length: *mut usize) |env, frame, scope| {
    let value = local(scope, value)?;
    if !is_buffer(env, scope, value)? { return Err(INVALID_ARG); }
    let array = Local::<v8::Uint8Array>::try_from(value).map_err(|_| INVALID_ARG)?;
    optional(length, array.byte_length());
    view_info(frame, scope, array.into(), data, ptr::null_mut(), ptr::null_mut())
});

struct TrackedFinalizer {
    _weak: v8::Weak<Value>,
    finalize: Finalizer,
}

impl Finalizer {
    fn run(self, scope: &mut PinScope<'_, '_>, env: &Environment) {
        if let Some(finalize) = self.callback {
            enter(scope, env, &Frame::new(), || {
                unsafe { finalize(env, self.data, self.hint) };
                ptr::null_mut()
            });
        }
    }
}

fn track_finalizer(
    scope: &mut PinScope<'_, '_>,
    env: &Environment,
    value: Js<'_>,
    finalize: Finalizer,
) -> usize {
    let id = env.id();
    let env_ptr = env as Env;
    let context = Global::new(scope, scope.get_current_context());
    let weak = v8::Weak::with_finalizer(
        scope,
        value,
        Box::new(move |isolate| {
            let env = unsafe { &*env_ptr };
            let removed = env.finalizers.borrow_mut().remove(&id);
            if let Some(tracked) = removed {
                v8::scope_with_context!(let scope, isolate, &context);
                tracked.finalize.run(scope, env);
            }
        }),
    );
    env.finalizers.borrow_mut().insert(
        id,
        TrackedFinalizer {
            _weak: weak,
            finalize,
        },
    );
    id
}

api!(napi_wrap(value: Handle, data: *mut c_void, callback: Option<Finalize>, hint: *mut c_void, result: *mut *mut c_void) |env, _, scope| {
    let object = typed::<v8::Object>(scope, value, OBJECT_EXPECTED)?;
    let key = Local::new(scope, &env.wrap_key);
    if object.has_private(scope, key).ok_or(FAILURE)? || (callback.is_none() && !result.is_null()) {
        return Err(INVALID_ARG);
    }
    let finalize = Finalizer { callback, data, hint };
    let id = track_finalizer(scope, env, object.into(), finalize);
    let external = v8::External::new(scope, id as *mut c_void);
    object.set_private(scope, key, external.into()).filter(|set| *set).ok_or(FAILURE)?;
    if !result.is_null() { store(result, reference(env, scope, object.into(), 0))?; }
    Ok(())
});

fn unwrap(
    env: &Environment,
    scope: &PinScope<'_, '_>,
    value: Handle,
    result: *mut *mut c_void,
    remove: bool,
) -> Api<()> {
    if !remove {
        out(result)?;
    }
    let object = typed::<v8::Object>(scope, value, OBJECT_EXPECTED)?;
    let key = Local::new(scope, &env.wrap_key);
    let external = object.get_private(scope, key).ok_or(FAILURE)?;
    let id = Local::<v8::External>::try_from(external)
        .map_err(|_| INVALID_ARG)?
        .value() as usize;
    let data = env
        .finalizers
        .borrow()
        .get(&id)
        .ok_or(INVALID_ARG)?
        .finalize
        .data;
    if remove {
        object
            .delete_private(scope, key)
            .filter(|deleted| *deleted)
            .ok_or(FAILURE)?;
        env.finalizers.borrow_mut().remove(&id);
    }
    optional(result, data);
    Ok(())
}

api!(napi_unwrap(value: Handle, result: *mut *mut c_void) |env, _, scope| { unwrap(env, scope, value, result, false) });
api!(napi_remove_wrap(value: Handle, result: *mut *mut c_void) |env, _, scope| { unwrap(env, scope, value, result, true) });

api!(napi_create_external(data: *mut c_void, callback: Option<Finalize>, hint: *mut c_void, result: *mut Handle) |env, frame, scope| {
    out(result)?;
    let value = v8::External::new(scope, data).into();
    if callback.is_some() { track_finalizer(scope, env, value, Finalizer { callback, data, hint }); }
    value_out(frame, scope, result, value)
});

api!(napi_get_value_external(value: Handle, result: *mut *mut c_void) |_, _, scope| {
    store(result, typed::<v8::External>(scope, value, INVALID_ARG)?.value())
});

api!(napi_add_finalizer(value: Handle, data: *mut c_void, callback: Option<Finalize>, hint: *mut c_void, result: *mut *mut c_void) |env, _, scope| {
    let object = typed::<v8::Object>(scope, value, OBJECT_EXPECTED)?;
    if callback.is_none() { return Err(INVALID_ARG); }
    track_finalizer(scope, env, object.into(), Finalizer { callback, data, hint });
    if !result.is_null() { store(result, reference(env, scope, object.into(), 0))?; }
    Ok(())
});

#[unsafe(no_mangle)]
unsafe extern "C" fn napi_set_instance_data(
    env: Env,
    data: *mut c_void,
    callback: Option<Finalize>,
    hint: *mut c_void,
) -> Status {
    let Some(env) = (unsafe { env.as_ref() }) else {
        return INVALID_ARG;
    };
    env.instance.set(Some(Finalizer {
        callback,
        data,
        hint,
    }));
    env.finish(Ok(()))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn napi_get_instance_data(env: Env, data: *mut *mut c_void) -> Status {
    let Some(env) = (unsafe { env.as_ref() }) else {
        return INVALID_ARG;
    };
    env.finish(store(
        data,
        env.instance
            .get()
            .map_or(ptr::null_mut(), |value| value.data),
    ))
}

pub(crate) fn finalize_addons(scope: &mut PinScope<'_, '_>) {
    let Some(addons) = scope.get_slot::<Addons>() else {
        return;
    };
    let environments = addons.environments.clone();
    for env in environments {
        let finalizers = std::mem::take(&mut *env.finalizers.borrow_mut());
        for (_, tracked) in finalizers {
            tracked.finalize.run(scope, &env);
        }
        if let Some(finalize) = env.instance.take() {
            finalize.run(scope, &env);
        }
    }
}
