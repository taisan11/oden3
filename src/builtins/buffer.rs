use super::{code_units, js_units};
use crate::{host::byte_array, js_string};
use std::sync::atomic::{AtomicU8, Ordering};
use v8::{Local, PinScope, Value};

pub(crate) fn with_bytes<R>(value: Local<Value>, f: impl FnOnce(&[u8]) -> R) -> Option<R> {
    let view = Local::<v8::ArrayBufferView>::try_from(value).ok()?;
    let shared = view.has_buffer()
        && view
            .get_backing_store()
            .is_some_and(|store| store.is_shared());
    if shared {
        let mut copy = vec![0; view.byte_length()];
        let count = view.copy_contents(&mut copy);
        copy.truncate(count);
        return Some(f(&copy));
    }
    let mut storage = [0; v8::TYPED_ARRAY_MAX_SIZE_IN_HEAP];
    Some(f(view.get_contents(&mut storage)))
}

pub(crate) struct BytesMut {
    _store: Option<v8::SharedRef<v8::BackingStore>>,
    data: *mut u8,
    len: usize,
}

impl BytesMut {
    pub(crate) fn slice(&mut self) -> &mut [u8] {
        if self.len == 0 {
            return &mut [];
        }
        // The backing store is kept alive by `_store` and the view's range lies within it.
        unsafe { std::slice::from_raw_parts_mut(self.data, self.len) }
    }
}

pub(crate) fn bytes_mut(scope: &mut PinScope<'_, '_>, value: Local<Value>) -> Option<BytesMut> {
    let view = Local::<v8::ArrayBufferView>::try_from(value).ok()?;
    let len = view.byte_length();
    if len == 0 {
        return Some(BytesMut {
            _store: None,
            data: std::ptr::null_mut(),
            len: 0,
        });
    }
    view.buffer(scope)?;
    let store = view.get_backing_store()?;
    Some(BytesMut {
        data: view.data().cast(),
        len,
        _store: Some(store),
    })
}

pub(crate) fn one_byte<'s>(scope: &mut PinScope<'s, '_>, bytes: &[u8]) -> Option<Local<'s, Value>> {
    match v8::String::new_from_one_byte(scope, bytes, v8::NewStringType::Normal) {
        Some(text) => Some(text.into()),
        None => Some(crate::throw_error(scope, "String is too large")),
    }
}

pub(crate) fn utf8_string<'s>(
    scope: &mut PinScope<'s, '_>,
    bytes: &[u8],
) -> Option<Local<'s, Value>> {
    if bytes.is_ascii() {
        return one_byte(scope, bytes);
    }
    if simdutf8::basic::from_utf8(bytes).is_ok() {
        return match v8::String::new_from_utf8(scope, bytes, v8::NewStringType::Normal) {
            Some(text) => Some(text.into()),
            None => Some(crate::throw_error(scope, "String is too large")),
        };
    }
    Some(js_string(scope, &String::from_utf8_lossy(bytes)))
}

pub(crate) fn utf8_bytes(scope: &mut PinScope<'_, '_>, text: Local<v8::String>) -> Vec<u8> {
    if text.contains_only_onebyte() {
        let latin1 = latin1_bytes(scope, text);
        if latin1.is_ascii() {
            return latin1;
        }
        let mut output = vec![0; latin1.len() * 2];
        let written = encoding_rs::mem::convert_latin1_to_utf8(&latin1, &mut output);
        output.truncate(written);
        return output;
    }
    let units = code_units(scope, text);
    let mut output = vec![0; units.len() * 3];
    let written = encoding_rs::mem::convert_utf16_to_utf8(&units, &mut output);
    output.truncate(written);
    output
}

fn write_utf8(
    scope: &mut PinScope<'_, '_>,
    text: Local<v8::String>,
    target: &mut [u8],
) -> (usize, usize) {
    // Every code unit produces at least one byte, so a prefix of `target.len()` units is enough.
    let count = text.length().min(target.len());
    if text.contains_only_onebyte() {
        let mut latin1 = vec![0; count];
        text.write_one_byte_v2(scope, 0, &mut latin1, v8::WriteFlags::empty());
        return encoding_rs::mem::convert_latin1_to_utf8_partial(&latin1, target);
    }
    let mut units = vec![0; count];
    text.write_v2(scope, 0, &mut units, v8::WriteFlags::empty());
    if count < text.length()
        && units
            .last()
            .is_some_and(|unit| (0xd800..0xdc00).contains(unit))
    {
        units.pop();
    }
    encoding_rs::mem::convert_utf16_to_utf8_partial(&units, target)
}

fn latin1_bytes(scope: &mut PinScope<'_, '_>, text: Local<v8::String>) -> Vec<u8> {
    let mut output = vec![0; text.length()];
    text.write_one_byte_v2(scope, 0, &mut output, v8::WriteFlags::empty());
    output
}

fn decode_base64(units: &[u16]) -> Vec<u8> {
    let mut output = Vec::with_capacity(units.len() / 4 * 3);
    let mut bits = 0u8;
    let mut count = 0;
    for &unit in units {
        let Ok(byte) = u8::try_from(unit) else {
            continue;
        };
        let digit = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => continue,
        };
        if count >= 2 {
            output.push((bits << (8 - count)) | (digit >> (count - 2)));
            count -= 2;
        } else {
            count += 6;
        }
        bits = digit;
    }
    output
}

fn decode_base64_fast(input: &[u8]) -> Option<Vec<u8>> {
    let end = input
        .iter()
        .rposition(|&byte| byte != b'=')
        .map_or(0, |i| i + 1);
    let input = &input[..end];
    let alphabet = if memchr::memchr2(b'-', b'_', input).is_some() {
        base64_simd::URL_SAFE_NO_PAD
    } else {
        base64_simd::STANDARD_NO_PAD
    };
    alphabet.decode_to_vec(input).ok()
}

fn decode_hex(units: &[u16]) -> Vec<u8> {
    let hex = |unit| char::from_u32(unit)?.to_digit(16).map(|n| n as u8);
    units
        .as_chunks::<2>()
        .0
        .iter()
        .map_while(|pair| Some((hex(pair[0].into())? << 4) | hex(pair[1].into())?))
        .collect()
}

fn decode_hex_fast(input: &[u8]) -> Option<Vec<u8>> {
    let input = &input[..input.len() & !1];
    let mut output = vec![0; input.len() / 2];
    faster_hex::hex_decode(input, &mut output).ok()?;
    Some(output)
}

fn from_string(scope: &mut PinScope<'_, '_>, kind: &str, text: Local<v8::String>) -> Vec<u8> {
    match kind {
        "latin1" | "ascii" => latin1_bytes(scope, text),
        "hex" | "base64" | "base64url" => {
            let fast = if text.contains_only_onebyte() {
                let raw = latin1_bytes(scope, text);
                if kind == "hex" {
                    decode_hex_fast(&raw)
                } else {
                    decode_base64_fast(&raw)
                }
            } else {
                None
            };
            fast.unwrap_or_else(|| {
                let units = code_units(scope, text);
                if kind == "hex" {
                    decode_hex(&units)
                } else {
                    decode_base64(&units)
                }
            })
        }
        "utf16le" => code_units(scope, text)
            .iter()
            .flat_map(|word| word.to_le_bytes())
            .collect(),
        _ => utf8_bytes(scope, text),
    }
}

pub(crate) fn to_string<'s>(
    scope: &mut PinScope<'s, '_>,
    kind: &str,
    bytes: &[u8],
) -> Option<Local<'s, Value>> {
    match kind {
        "hex" => {
            let mut text = vec![0; bytes.len() * 2];
            faster_hex::hex_encode(bytes, &mut text).ok()?;
            one_byte(scope, &text)
        }
        "base64" => one_byte(scope, &base64_simd::STANDARD.encode_type::<Vec<u8>>(bytes)),
        "base64url" => one_byte(
            scope,
            &base64_simd::URL_SAFE_NO_PAD.encode_type::<Vec<u8>>(bytes),
        ),
        "latin1" => one_byte(scope, bytes),
        "ascii" if bytes.is_ascii() => one_byte(scope, bytes),
        "ascii" => one_byte(scope, &bytes.iter().map(|b| b & 127).collect::<Vec<_>>()),
        "utf16le" => {
            let units: Vec<_> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&p| u16::from_le_bytes(p))
                .collect();
            js_units(scope, &units)
        }
        _ => utf8_string(scope, bytes),
    }
}

fn fill_pattern(target: &mut [u8], pattern: &[u8]) {
    if let [byte] = pattern {
        target.fill(*byte);
        return;
    }
    let first = pattern.len().min(target.len());
    target[..first].copy_from_slice(&pattern[..first]);
    let mut filled = first;
    while filled < target.len() {
        let count = filled.min(target.len() - filled);
        target.copy_within(..count, filled);
        filled += count;
    }
}

fn percent_decode(mut bytes: Vec<u8>) -> Vec<u8> {
    let Some(first) = memchr::memchr(b'%', &bytes) else {
        return bytes;
    };
    let hex = |byte: u8| (byte as char).to_digit(16).map(|digit| digit as u8);
    let (mut read, mut written) = (first, first);
    while read < bytes.len() {
        let byte = bytes[read];
        if byte == b'%'
            && let (Some(&high), Some(&low)) = (bytes.get(read + 1), bytes.get(read + 2))
            && let (Some(high), Some(low)) = (hex(high), hex(low))
        {
            bytes[written] = (high << 4) | low;
            read += 3;
        } else {
            bytes[written] = byte;
            read += 1;
        }
        written += 1;
    }
    bytes.truncate(written);
    bytes
}

fn swap_bytes(target: &mut [u8], width: usize) {
    match width {
        2 => target
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .for_each(|c| *c = u16::from_ne_bytes(*c).swap_bytes().to_ne_bytes()),
        4 => target
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .for_each(|c| *c = u32::from_ne_bytes(*c).swap_bytes().to_ne_bytes()),
        8 => target
            .as_chunks_mut::<8>()
            .0
            .iter_mut()
            .for_each(|c| *c = u64::from_ne_bytes(*c).swap_bytes().to_ne_bytes()),
        _ => {}
    }
}

pub(super) fn pool_marker<'s>(scope: &mut PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let name = v8::String::new(scope, "oden3:bufferPool").unwrap();
    v8::Private::for_api(scope, Some(name))
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let op = args.get(1).to_string(scope)?.to_rust_string_lossy(scope);
    let input = args.get(2);
    let extra = args.get(3);
    match op.as_str() {
        "createPool" => {
            let length = input.uint32_value(scope)? as usize;
            let buffer = v8::ArrayBuffer::new(scope, length);
            let key = pool_marker(scope);
            let marked = v8::Boolean::new(scope, true);
            buffer.set_private(scope, key, marked.into())?;
            buffer.set_detach_key(marked.into());
            Some(buffer.into())
        }
        "nonIndexKeys" => {
            let object = Local::<v8::Object>::try_from(input).ok()?;
            let args = v8::GetPropertyNamesArgs {
                mode: v8::KeyCollectionMode::OwnOnly,
                property_filter: v8::PropertyFilter::ONLY_ENUMERABLE,
                index_filter: v8::IndexFilter::SkipIndices,
                key_conversion: v8::KeyConversionMode::ConvertToString,
            };
            Some(object.get_property_names(scope, args)?.into())
        }
        "maxStringLength" => Some(v8::Number::new(scope, v8::String::MAX_LENGTH as f64).into()),
        "isAscii" | "isUtf8" => {
            let result = with_bytes(input, |input| {
                if op == "isAscii" {
                    input.is_ascii()
                } else {
                    simdutf8::basic::from_utf8(input).is_ok()
                }
            })?;
            Some(v8::Boolean::new(scope, result).into())
        }
        "encode" => {
            let kind = extra.to_string(scope)?.to_rust_string_lossy(scope);
            let input = input.to_string(scope)?;
            let bytes = from_string(scope, &kind, input);
            byte_array(scope, bytes)
        }
        "decode" => {
            let kind = extra.to_string(scope)?.to_rust_string_lossy(scope);
            let view = Local::<v8::ArrayBufferView>::try_from(input).ok()?;
            let mut storage = [0; v8::TYPED_ARRAY_MAX_SIZE_IN_HEAP];
            let shared = view.has_buffer()
                && view
                    .get_backing_store()
                    .is_some_and(|store| store.is_shared());
            if shared {
                let mut copy = vec![0; view.byte_length()];
                view.copy_contents(&mut copy);
                return to_string(scope, &kind, &copy);
            }
            to_string(scope, &kind, view.get_contents(&mut storage))
        }
        "atob" => {
            let text = input.to_string(scope)?;
            if !text.contains_only_onebyte() {
                return Some(v8::null(scope).into());
            }
            match base64_simd::forgiving_decode_to_vec(&latin1_bytes(scope, text)) {
                Ok(bytes) => one_byte(scope, &bytes),
                Err(_) => Some(v8::null(scope).into()),
            }
        }
        "btoa" => {
            let text = input.to_string(scope)?;
            if !text.contains_only_onebyte() {
                return Some(v8::null(scope).into());
            }
            let bytes = latin1_bytes(scope, text);
            one_byte(scope, &base64_simd::STANDARD.encode_type::<Vec<u8>>(bytes))
        }
        "percentDecode" => {
            let text = input.to_string(scope)?;
            let bytes = percent_decode(utf8_bytes(scope, text));
            byte_array(scope, bytes)
        }
        "byteLength" => {
            let input = input.to_string(scope)?;
            Some(v8::Number::new(scope, input.utf8_length(scope) as f64).into())
        }
        "write" => {
            let text = extra.to_string(scope)?;
            let offset = args.get(4).number_value(scope)? as usize;
            let length = args.get(5).number_value(scope)? as usize;
            let kind = args.get(6).to_string(scope)?.to_rust_string_lossy(scope);
            let mut target = bytes_mut(scope, input)?;
            let target = target.slice().get_mut(offset..)?;
            let length = length.min(target.len());
            let target = &mut target[..length];
            let count = if kind == "utf8" {
                write_utf8(scope, text, target).1
            } else {
                let count = target.len().min(text.length());
                text.write_one_byte_v2(scope, 0, &mut target[..count], v8::WriteFlags::empty());
                count
            };
            Some(v8::Number::new(scope, count as f64).into())
        }
        "encodeInto" => {
            let text = input.to_string(scope)?;
            let mut target = bytes_mut(scope, extra)?;
            let (read, written) = write_utf8(scope, text, target.slice());
            let read = v8::Number::new(scope, read as f64).into();
            let written = v8::Number::new(scope, written as f64).into();
            Some(v8::Array::new_with_elements(scope, &[read, written]).into())
        }
        "fill" => {
            let pattern = with_bytes(extra, <[u8]>::to_vec)?;
            let start = args.get(4).number_value(scope)? as usize;
            let end = args.get(5).number_value(scope)? as usize;
            let mut target = bytes_mut(scope, input)?;
            if let Some(target) = target
                .slice()
                .get_mut(start..end)
                .filter(|_| !pattern.is_empty())
            {
                fill_pattern(target, &pattern);
            }
            None
        }
        "swap" => {
            let width = extra.uint32_value(scope)? as usize;
            swap_bytes(bytes_mut(scope, input)?.slice(), width);
            None
        }
        "compare" => {
            let ordering = with_bytes(input, |a| with_bytes(extra, |b| a.cmp(b)))??;
            Some(v8::Integer::new(scope, ordering as i32).into())
        }
        "readNumber" | "writeNumber" => {
            let kind = args.get(4).to_string(scope)?.to_rust_string_lossy(scope);
            let signed = args.get(5).is_true();
            let little = args.get(6).is_true();
            if op == "readNumber" {
                let mut raw = with_bytes(input, <[u8]>::to_vec)?;
                if raw.is_empty() || raw.len() > 8 {
                    return None;
                }
                let width = raw.len();
                if !little {
                    raw.reverse();
                }
                let mut padded = [0; 8];
                padded[..width].copy_from_slice(&raw);
                if signed && raw[width - 1] & 128 != 0 {
                    padded[width..].fill(255);
                }
                let bits = u64::from_le_bytes(padded);
                return Some(match kind.as_str() {
                    "bigint" if signed => v8::BigInt::new_from_i64(scope, bits as i64).into(),
                    "bigint" => v8::BigInt::new_from_u64(scope, bits).into(),
                    "float" if width == 4 => {
                        v8::Number::new(scope, f32::from_bits(bits as u32).into()).into()
                    }
                    "float" => v8::Number::new(scope, f64::from_bits(bits)).into(),
                    _ if signed => v8::Number::new(scope, (bits as i64) as f64).into(),
                    _ => v8::Number::new(scope, bits as f64).into(),
                });
            }
            let width = extra.uint32_value(scope)? as usize;
            if !(1..=8).contains(&width) {
                return None;
            }
            let bits = match kind.as_str() {
                "bigint" => Local::<v8::BigInt>::try_from(input).ok()?.u64_value().0,
                "float" if width == 4 => u64::from((input.number_value(scope)? as f32).to_bits()),
                "float" => input.number_value(scope)?.to_bits(),
                _ => input.number_value(scope)? as i64 as u64,
            };
            let mut raw = bits.to_le_bytes()[..width].to_vec();
            if !little {
                raw.reverse();
            }
            byte_array(scope, raw)
        }
        "search" => {
            let input = Local::<v8::Uint8Array>::try_from(input).ok()?;
            let needle = with_bytes(extra, <[u8]>::to_vec)?;
            let width = args.get(5).uint32_value(scope)? as usize;
            if !matches!(width, 1 | 2) {
                return None;
            }
            let size = needle.len() - needle.len() % width;
            let length = input.byte_length();
            let end = (length - length % width).checked_sub(size);
            let offset = args.get(4).number_value(scope)?;
            let forward = args.get(6).is_true();
            let found = if let Some(end) = end.filter(|_| size != 0) {
                let start = if forward {
                    offset.max(0.0)
                } else {
                    offset.min(end as f64)
                };
                if start < 0.0 || start as usize / width > end / width {
                    None
                } else {
                    let start = start as usize / width;
                    let search = |matches: &mut dyn FnMut(&usize) -> bool| {
                        if forward {
                            (start..=end / width).find(matches)
                        } else {
                            (0..=start).rev().find(matches)
                        }
                    };
                    if let Some(store) = input
                        .has_buffer()
                        .then(|| input.get_backing_store())
                        .flatten()
                        .filter(|store| store.is_shared())
                    {
                        let base = input.byte_offset();
                        let contents = store.get(base..base.checked_add(length)?)?;
                        search(&mut |i| {
                            contents[i * width..i * width + size]
                                .iter()
                                .zip(&needle[..size])
                                .all(|(cell, &byte)| {
                                    // The backing store can be written by another isolate.
                                    unsafe { AtomicU8::from_ptr(cell.as_ptr()) }
                                        .load(Ordering::Relaxed)
                                        == byte
                                })
                        })
                    } else {
                        let mut storage = [0; v8::TYPED_ARRAY_MAX_SIZE_IN_HEAP];
                        let contents = input.get_contents(&mut storage);
                        if width == 1 {
                            if forward {
                                memchr::memmem::find(&contents[start..end + size], &needle)
                                    .map(|i| i + start)
                            } else {
                                memchr::memmem::rfind(&contents[..start + size], &needle)
                            }
                        } else {
                            search(&mut |i| contents[i * width..i * width + size] == needle[..size])
                        }
                    }
                }
            } else {
                None
            };
            Some(v8::Number::new(scope, found.map_or(-1.0, |i| (i * width) as f64)).into())
        }
        _ => None,
    }
}
