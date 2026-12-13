pub mod buffer;
pub mod crypto;
pub mod dgram;
pub mod dns;
pub mod fetch;
pub mod fs;
pub mod http;
pub mod net;
pub mod path;
pub mod querystring;
pub mod resolver;
pub mod serve;
mod serve_http1;
pub(crate) mod socket;
pub mod timers;
mod tls;
pub mod url;
pub mod util;
pub mod vm;
pub mod web;
pub mod worker_threads;
pub mod zlib;

use v8::{Local, PinScope, Value};

type ByteResult = Result<Vec<u8>, (&'static str, String)>;
type Finish<T> =
    for<'a> fn(&mut PinScope<'a, '_>, T) -> Option<Result<Local<'a, Value>, Local<'a, Value>>>;

fn byte_result<'s>(
    scope: &mut PinScope<'s, '_>,
    result: ByteResult,
) -> Option<Result<Local<'s, Value>, Local<'s, Value>>> {
    Some(match result {
        Ok(data) => Ok(crate::host::byte_array(scope, data)?),
        Err((code, message)) => {
            let message = crate::js_string(scope, &message).try_into().ok()?;
            let error = v8::Exception::error(scope, message);
            let object: Local<v8::Object> = error.try_into().ok()?;
            let key = crate::js_string(scope, "code");
            let code = crate::js_string(scope, code);
            object.set(scope, key, code)?;
            Err(error)
        }
    })
}

fn byte_job<'s>(
    scope: &mut PinScope<'s, '_>,
    asynchronous: bool,
    job: impl FnOnce() -> ByteResult + Send + 'static,
) -> Option<Local<'s, Value>> {
    blocking_job(scope, asynchronous, job, byte_result)
}

fn blocking_job<'s, T: Send + 'static>(
    scope: &mut PinScope<'s, '_>,
    asynchronous: bool,
    job: impl FnOnce() -> T + Send + 'static,
    finish: Finish<T>,
) -> Option<Local<'s, Value>> {
    if asynchronous {
        let resolver = v8::PromiseResolver::new(scope)?;
        let global = v8::Global::new(scope, resolver);
        scope.get_slot_mut::<crate::Runtime>()?.io.submit(
            global,
            async move { (tokio::task::spawn_blocking(job).await, finish) },
            |scope, (result, finish)| match result {
                Ok(result) => finish(scope, result),
                Err(error) => byte_result(scope, Err(("ERR_OPERATION_FAILED", error.to_string()))),
            },
        );
        return Some(resolver.get_promise(scope).into());
    }
    match finish(scope, job())? {
        Ok(value) => Some(value),
        Err(error) => {
            scope.throw_exception(error);
            None
        }
    }
}

pub(crate) fn code_units(scope: &mut PinScope<'_, '_>, value: Local<v8::String>) -> Vec<u16> {
    let mut units = vec![0; value.length()];
    value.write_v2(scope, 0, &mut units, v8::WriteFlags::empty());
    units
}

pub(crate) fn js_units<'s>(
    scope: &mut PinScope<'s, '_>,
    units: &[u16],
) -> Option<Local<'s, Value>> {
    Some(v8::String::new_from_two_byte(scope, units, v8::NewStringType::Normal)?.into())
}
