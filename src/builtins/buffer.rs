use super::{code_units, js_units};
use crate::{host::byte_array, js_string};
use std::sync::atomic::{AtomicU8, Ordering};
use v8::{Local, PinScope, Value};

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const BASE64_URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
const HEX: &[u8; 16] = b"0123456789abcdef";

fn bytes(value: Local<Value>) -> Option<Vec<u8>> {
    let view = Local::<v8::Uint8Array>::try_from(value).ok()?;
    let mut bytes = vec![0; view.byte_length()];
    let count = view.copy_contents(&mut bytes);
    bytes.truncate(count);
    Some(bytes)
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

fn encode_base64(bytes: &[u8], url: bool) -> String {
    let alphabet = if url { BASE64_URL } else { BASE64 };
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let a = chunk[0];
        let b = chunk.get(1).copied().unwrap_or_default();
        let c = chunk.get(2).copied().unwrap_or_default();
        let digits = [
            a >> 2,
            (a & 3) << 4 | b >> 4,
            (b & 15) << 2 | c >> 6,
            c & 63,
        ];
        output.extend(
            digits[..chunk.len() + 1]
                .iter()
                .map(|&i| char::from(alphabet[i as usize])),
        );
        if !url {
            output.extend(std::iter::repeat_n('=', 3 - chunk.len()));
        }
    }
    output
}

fn from_string(kind: &str, units: &[u16]) -> Vec<u8> {
    match kind {
        "hex" => {
            let hex = |unit| char::from_u32(unit)?.to_digit(16).map(|n| n as u8);
            units
                .as_chunks::<2>()
                .0
                .iter()
                .map_while(|pair| Some((hex(pair[0].into())? << 4) | hex(pair[1].into())?))
                .collect()
        }
        "base64" | "base64url" => decode_base64(units),
        "latin1" | "ascii" => units.iter().map(|&unit| unit as u8).collect(),
        "utf16le" => units.iter().flat_map(|word| word.to_le_bytes()).collect(),
        _ => String::from_utf16_lossy(units).into_bytes(),
    }
}

fn to_string<'s>(
    scope: &mut PinScope<'s, '_>,
    kind: &str,
    bytes: &[u8],
) -> Option<Local<'s, Value>> {
    match kind {
        "hex" => {
            let mut text = String::with_capacity(bytes.len() * 2);
            for &byte in bytes {
                text.push(HEX[(byte >> 4) as usize].into());
                text.push(HEX[(byte & 15) as usize].into());
            }
            Some(js_string(scope, &text))
        }
        "base64" | "base64url" => {
            Some(js_string(scope, &encode_base64(bytes, kind == "base64url")))
        }
        "latin1" | "ascii" | "utf16le" => {
            let units: Vec<_> = if kind == "utf16le" {
                bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&p| u16::from_le_bytes(p))
                    .collect()
            } else {
                let mask = if kind == "ascii" { 127 } else { 255 };
                bytes.iter().map(|b| u16::from(b & mask)).collect()
            };
            js_units(scope, &units)
        }
        _ => Some(js_string(scope, &String::from_utf8_lossy(bytes))),
    }
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let op = args.get(1).to_string(scope)?.to_rust_string_lossy(scope);
    let input = args.get(2);
    let extra = args.get(3);
    match op.as_str() {
        "maxStringLength" => Some(v8::Number::new(scope, v8::String::MAX_LENGTH as f64).into()),
        "isAscii" | "isUtf8" => {
            let input = bytes(input)?;
            let result = if op == "isAscii" {
                input.is_ascii()
            } else {
                std::str::from_utf8(&input).is_ok()
            };
            Some(v8::Boolean::new(scope, result).into())
        }
        "encode" => {
            let kind = extra.to_string(scope)?.to_rust_string_lossy(scope);
            let input = input.to_string(scope)?;
            let units = code_units(scope, input);
            byte_array(scope, from_string(&kind, &units))
        }
        "decode" => {
            let kind = extra.to_string(scope)?.to_rust_string_lossy(scope);
            to_string(scope, &kind, &bytes(input)?)
        }
        "compare" => Some(v8::Integer::new(scope, bytes(input)?.cmp(&bytes(extra)?) as i32).into()),
        "utf8Tail" => {
            let bytes = bytes(input)?;
            let tail = bytes
                .iter()
                .rev()
                .take(3)
                .take_while(|&&b| b & 0xc0 == 0x80)
                .count();
            let width = tail + 1;
            let incomplete = match bytes.len().checked_sub(width).map(|start| bytes[start]) {
                Some(0xf0..=0xf4) => width < 4,
                Some(0xe0..=0xef) => width < 3,
                Some(0xc2..=0xdf) => width < 2,
                _ => false,
            };
            Some(
                v8::Integer::new_from_unsigned(scope, if incomplete { width as u32 } else { 0 })
                    .into(),
            )
        }
        "readNumber" | "writeNumber" => {
            let kind = args.get(4).to_string(scope)?.to_rust_string_lossy(scope);
            let signed = args.get(5).is_true();
            let little = args.get(6).is_true();
            if op == "readNumber" {
                let mut raw = bytes(input)?;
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
            let needle = bytes(extra)?;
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
                        search(&mut |i| contents[i * width..i * width + size] == needle[..size])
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
