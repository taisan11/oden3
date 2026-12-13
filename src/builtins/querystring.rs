use super::{code_units, js_units};
use v8::{Local, PinScope, Value};

const PERCENT: u16 = b'%' as u16;

fn units(scope: &mut PinScope<'_, '_>, value: Local<Value>) -> Option<Vec<u16>> {
    let value = value.to_string(scope)?;
    Some(code_units(scope, value))
}

fn hex(unit: u16) -> Option<u8> {
    char::from_u32(unit.into())?.to_digit(16).map(|n| n as u8)
}

fn unescape_buffer(input: &[u16], decode_spaces: bool) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(input.len());
    let mut cursor = 0;
    while cursor < input.len() {
        match input[cursor..] {
            [PERCENT, a, b, ..] if let (Some(a), Some(b)) = (hex(a), hex(b)) => {
                bytes.push((a << 4) | b);
                cursor += 3;
            }
            [unit, ..] if decode_spaces && unit == u16::from(b'+') => {
                bytes.push(b' ');
                cursor += 1;
            }
            [unit, ..] => {
                bytes.push(unit as u8);
                cursor += 1;
            }
            [] => break,
        }
    }
    bytes
}

fn unescape(input: &[u16]) -> Vec<u16> {
    if let Some(decoded) = unescape_strict(input) {
        return decoded;
    }
    let mut bytes = Vec::with_capacity(input.len());
    let mut cursor = 0;
    while cursor < input.len() {
        if let [PERCENT, a, b, ..] = input[cursor..]
            && let (Some(a), Some(b)) = (hex(a), hex(b))
        {
            bytes.push((a << 4) | b);
            cursor += 3;
        } else {
            let start = cursor;
            cursor += 1;
            while cursor < input.len() && input[cursor] != PERCENT {
                cursor += 1;
            }
            bytes.extend(String::from_utf16_lossy(&input[start..cursor]).into_bytes());
        }
    }
    String::from_utf8_lossy(&bytes).encode_utf16().collect()
}

pub(super) fn unescape_strict(mut input: &[u16]) -> Option<Vec<u16>> {
    let mut decoded = Vec::with_capacity(input.len());
    while let Some(start) = input.iter().position(|&unit| unit == PERCENT) {
        decoded.extend(&input[..start]);
        input = &input[start..];
        let mut bytes = Vec::new();
        while input.first() == Some(&PERCENT) {
            let [_, a, b, rest @ ..] = input else {
                return None;
            };
            bytes.push((hex(*a)? << 4) | hex(*b)?);
            input = rest;
        }
        decoded.extend(std::str::from_utf8(&bytes).ok()?.encode_utf16());
    }
    decoded.extend(input);
    Some(decoded)
}

fn push_percent(encoded: &mut String, byte: u8) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    encoded.push('%');
    encoded.push(HEX[(byte >> 4) as usize].into());
    encoded.push(HEX[(byte & 15) as usize].into());
}

pub(super) fn escape(input: &[u16]) -> Option<String> {
    let mut encoded = String::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        let c = input[i];
        i += 1;
        if c < 0x80 {
            let byte = c as u8;
            if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
                encoded.push(byte.into());
            } else {
                push_percent(&mut encoded, byte);
            }
        } else if c < 0x800 {
            push_percent(&mut encoded, 0xC0 | (c >> 6) as u8);
            push_percent(&mut encoded, 0x80 | (c & 0x3F) as u8);
        } else if !(0xD800..0xE000).contains(&c) {
            push_percent(&mut encoded, 0xE0 | (c >> 12) as u8);
            push_percent(&mut encoded, 0x80 | ((c >> 6) & 0x3F) as u8);
            push_percent(&mut encoded, 0x80 | (c & 0x3F) as u8);
        } else {
            let next = *input.get(i)?;
            i += 1;
            let cp = 0x10000 + (((u32::from(c) & 0x3FF) << 10) | (u32::from(next) & 0x3FF));
            push_percent(&mut encoded, 0xF0 | (cp >> 18) as u8);
            push_percent(&mut encoded, 0x80 | ((cp >> 12) & 0x3F) as u8);
            push_percent(&mut encoded, 0x80 | ((cp >> 6) & 0x3F) as u8);
            push_percent(&mut encoded, 0x80 | (cp & 0x3F) as u8);
        }
    }
    Some(encoded)
}

fn find(input: &[u16], delimiter: &[u16]) -> Option<usize> {
    input
        .windows(delimiter.len())
        .position(|part| part == delimiter)
}

fn decode<'s>(
    scope: &mut PinScope<'s, '_>,
    decoder: Option<Local<'s, v8::Function>>,
    part: &[u16],
) -> Option<Local<'s, Value>> {
    let mut encoded = Vec::with_capacity(part.len());
    for &unit in part {
        if unit == u16::from(b'+') {
            encoded.extend([PERCENT, u16::from(b'2'), u16::from(b'0')]);
        } else {
            encoded.push(unit);
        }
    }
    match decoder {
        Some(decoder) => {
            let value = js_units(scope, &encoded)?;
            let this = v8::undefined(scope).into();
            decoder.call(scope, this, &[value])
        }
        None => js_units(scope, &unescape(&encoded)),
    }
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let input = units(scope, args.get(2))?;
    let op = args.get(1).uint32_value(scope)?;
    if op == 1 {
        return js_units(scope, &unescape(&input));
    }
    if op == 2 {
        return Some(match escape(&input) {
            Some(value) => crate::js_string(scope, &value),
            None => v8::null(scope).into(),
        });
    }
    if op == 3 {
        let decode_spaces = args.get(3).is_true();
        return crate::host::byte_array(scope, unescape_buffer(&input, decode_spaces));
    }
    let separator = units(scope, args.get(3))?;
    let equals = units(scope, args.get(4))?;
    let limit = args.get(5).number_value(scope)? as usize;
    let decoder = Local::<v8::Function>::try_from(args.get(6)).ok();
    let result = v8::Object::new(scope);
    let null = v8::null(scope);
    result.set_prototype(scope, null.into())?;
    let mut remaining = input.as_slice();
    for _ in 0..limit {
        let (part, rest) = if separator.is_empty() {
            (remaining, None)
        } else {
            match find(remaining, &separator) {
                Some(index) => (
                    &remaining[..index],
                    Some(&remaining[index + separator.len()..]),
                ),
                None => (remaining, None),
            }
        };
        if !part.is_empty() {
            let (key, value) = if equals.is_empty() {
                (&[][..], part)
            } else {
                match find(part, &equals) {
                    Some(index) => (&part[..index], &part[index + equals.len()..]),
                    None => (part, &[][..]),
                }
            };
            let key = decode(scope, decoder, key)?;
            let value = decode(scope, decoder, value)?;
            let previous = result.get(scope, key)?;
            if let Ok(array) = Local::<v8::Array>::try_from(previous) {
                array.set_index(scope, array.length(), value)?;
            } else {
                let key = match Local::<v8::Name>::try_from(key) {
                    Ok(key) => key,
                    Err(_) => key.to_string(scope)?.into(),
                };
                if previous.is_undefined() && !result.has_own_property(scope, key)? {
                    result.set(scope, key.into(), value)?;
                } else {
                    let values = v8::Array::new_with_elements(scope, &[previous, value]);
                    result.set(scope, key.into(), values.into())?;
                }
            }
        }
        match rest {
            Some(rest) => remaining = rest,
            None => break,
        }
    }
    Some(result.into())
}
