pub mod buffer;
pub mod fetch;
pub mod fs;
pub mod path;
pub mod querystring;
pub mod resolver;
pub mod timers;
pub mod url;
pub mod util;
pub mod web;

use v8::{Local, PinScope, Value};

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
