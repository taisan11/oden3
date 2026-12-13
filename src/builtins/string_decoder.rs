use super::{
    buffer::{bytes_mut, one_byte, to_string, utf8_string, with_bytes},
    js_units,
};
use crate::js_string;
use v8::{Local, PinScope, Value};

const ENC_UTF8: u32 = 0;
const ENC_UTF16LE: u32 = 1;
const ENC_BASE64: u32 = 2;
const ENC_BASE64URL: u32 = 3;
const ENC_HEX: u32 = 4;
const ENC_LATIN1: u32 = 5;
const ENC_ASCII: u32 = 6;

fn utf8_trailing_incomplete(bytes: &[u8]) -> (usize, u8) {
    let len = bytes.len();
    if len == 0 {
        return (0, 0);
    }
    let last = bytes[len - 1];
    if last & 0x80 == 0 {
        return (0, 0);
    }
    if last & 0xE0 == 0xC0 {
        return (1, 2);
    }
    if last & 0xF0 == 0xE0 {
        return (1, 3);
    }
    if last & 0xF8 == 0xF0 {
        return (1, 4);
    }
    if last & 0xC0 == 0x80 && len >= 2 {
        let prev = bytes[len - 2];
        if prev & 0xF0 == 0xE0 {
            return (2, 3);
        }
        if prev & 0xF8 == 0xF0 {
            return (2, 4);
        }
        if prev & 0xC0 == 0x80 && len >= 3 {
            let prev2 = bytes[len - 3];
            if prev2 & 0xF8 == 0xF0 {
                return (3, 4);
            }
        }
    }
    (0, 0)
}

fn decode_utf8<'s>(
    scope: &mut PinScope<'s, '_>,
    state: &mut [u8],
    input: &[u8],
    is_end: bool,
) -> Option<Local<'s, Value>> {
    let mut pending_len = state[4] as usize;
    let need_total = state[5] as usize;

    if pending_len == 0 && !input.is_empty() {
        if input.is_ascii() {
            return one_byte(scope, input);
        }
        if simdutf8::basic::from_utf8(input).is_ok() {
            return utf8_string(scope, input);
        }
    }

    let mut out = String::new();
    let mut rest = input;

    if pending_len > 0 && !rest.is_empty() {
        let need = need_total.saturating_sub(pending_len);
        let max_check = need.min(rest.len());
        let mut cont = 0;
        while cont < max_check && (rest[cont] & 0xC0) == 0x80 {
            cont += 1;
        }
        if cont < need && cont == rest.len() {
            state[pending_len..pending_len + cont].copy_from_slice(&rest[..cont]);
            pending_len += cont;
            state[4] = pending_len as u8;
            if is_end {
                out.push_str(&String::from_utf8_lossy(&state[..pending_len]));
                state[4] = 0;
                state[5] = 0;
                return Some(js_string(scope, &out));
            }
            return Some(v8::String::empty(scope).into());
        }
        let mut combined = [0u8; 4];
        combined[..pending_len].copy_from_slice(&state[..pending_len]);
        combined[pending_len..pending_len + cont].copy_from_slice(&rest[..cont]);
        out.push_str(&String::from_utf8_lossy(&combined[..pending_len + cont]));
        pending_len = 0;
        state[4] = 0;
        state[5] = 0;
        rest = &rest[cont..];
    }

    if !rest.is_empty() {
        let (trail, total) = if is_end {
            (0, 0)
        } else {
            utf8_trailing_incomplete(rest)
        };
        let body = &rest[..rest.len() - trail];
        if trail > 0 {
            state[..trail].copy_from_slice(&rest[rest.len() - trail..]);
            state[4] = trail as u8;
            state[5] = total;
            pending_len = trail;
        }
        if out.is_empty() && !is_end {
            return if body.is_empty() {
                Some(v8::String::empty(scope).into())
            } else {
                utf8_string(scope, body)
            };
        }
        if !body.is_empty() {
            match simdutf8::basic::from_utf8(body) {
                Ok(text) => out.push_str(text),
                Err(_) => out.push_str(&String::from_utf8_lossy(body)),
            }
        }
    }

    if is_end && pending_len > 0 {
        out.push_str(&String::from_utf8_lossy(&state[..pending_len]));
        state[4] = 0;
        state[5] = 0;
    }

    Some(js_string(scope, &out))
}

fn decode_utf16le<'s>(
    scope: &mut PinScope<'s, '_>,
    state: &mut [u8],
    input: &[u8],
    is_end: bool,
) -> Option<Local<'s, Value>> {
    let pending_len = state[4] as usize;
    let total_len = pending_len + input.len();
    if total_len == 0 {
        return Some(v8::String::empty(scope).into());
    }

    let mut units = Vec::with_capacity(total_len / 2);
    let mut buf = [0u8; 4];
    let mut rem_start = 0usize;

    if pending_len > 0 {
        let take = (4 - pending_len).min(input.len());
        buf[..pending_len].copy_from_slice(&state[..pending_len]);
        buf[pending_len..pending_len + take].copy_from_slice(&input[..take]);
        let combined = pending_len + take;
        let pairs = combined / 2;
        for i in 0..pairs {
            units.push(u16::from_le_bytes([buf[i * 2], buf[i * 2 + 1]]));
        }
        if combined % 2 == 1 {
            if take < input.len() {
                // unreachable because take = min(4 - pending_len, input.len()) and combined < 4 implies take == input.len()
                unreachable!();
            }
            rem_start = input.len();
            buf[0] = buf[combined - 1];
        } else {
            rem_start = take;
        }
    }

    let tail = &input[rem_start..];
    let (chunks, leftover) = tail.as_chunks::<2>();
    for &pair in chunks {
        units.push(u16::from_le_bytes(pair));
    }

    let odd_byte = if pending_len > 0 && (pending_len + input.len()) % 2 == 1 && tail.is_empty() {
        Some(buf[0])
    } else {
        leftover.first().copied()
    };

    if is_end {
        state[4] = 0;
        state[5] = 0;
        return js_units(scope, &units);
    }

    let mut new_pending = 0usize;
    if let Some(&last) = units.last()
        && (0xD800..=0xDBFF).contains(&last)
    {
        units.pop();
        let bytes = last.to_le_bytes();
        state[0] = bytes[0];
        state[1] = bytes[1];
        new_pending = 2;
    }
    if let Some(byte) = odd_byte {
        state[new_pending] = byte;
        new_pending += 1;
    }
    state[4] = new_pending as u8;
    state[5] = if new_pending >= 2 {
        4
    } else if new_pending == 1 {
        2
    } else {
        0
    };

    if units.is_empty() {
        Some(v8::String::empty(scope).into())
    } else {
        js_units(scope, &units)
    }
}

fn decode_base64<'s>(
    scope: &mut PinScope<'s, '_>,
    state: &mut [u8],
    input: &[u8],
    url_safe: bool,
    is_end: bool,
) -> Option<Local<'s, Value>> {
    let pending_len = state[4] as usize;
    let alphabet = if url_safe {
        base64_simd::URL_SAFE_NO_PAD
    } else {
        base64_simd::STANDARD
    };

    if pending_len == 0 && (is_end || input.len() % 3 == 0) {
        if input.is_empty() {
            return Some(v8::String::empty(scope).into());
        }
        return one_byte(scope, &alphabet.encode_type::<Vec<u8>>(input));
    }

    let total = pending_len + input.len();
    if !is_end && total < 3 {
        state[pending_len..total].copy_from_slice(input);
        state[4] = total as u8;
        state[5] = 3;
        return Some(v8::String::empty(scope).into());
    }

    let mut out = Vec::with_capacity((total + 2) / 3 * 4);
    let mut rest = input;
    if pending_len > 0 {
        if total >= 3 {
            let need = 3 - pending_len;
            let mut block = [0u8; 3];
            block[..pending_len].copy_from_slice(&state[..pending_len]);
            block[pending_len..3].copy_from_slice(&rest[..need]);
            out.extend_from_slice(&alphabet.encode_type::<Vec<u8>>(&block));
            rest = &rest[need..];
            state[4] = 0;
            state[5] = 0;
        } else {
            // is_end && total < 3
            let mut block = [0u8; 2];
            block[..pending_len].copy_from_slice(&state[..pending_len]);
            block[pending_len..total].copy_from_slice(rest);
            out.extend_from_slice(&alphabet.encode_type::<Vec<u8>>(&block[..total]));
            state[4] = 0;
            state[5] = 0;
            return one_byte(scope, &out);
        }
    }

    let rem = if is_end { 0 } else { rest.len() % 3 };
    let body = &rest[..rest.len() - rem];
    if !body.is_empty() {
        out.extend_from_slice(&alphabet.encode_type::<Vec<u8>>(body));
    }
    if rem > 0 {
        state[..rem].copy_from_slice(&rest[rest.len() - rem..]);
        state[4] = rem as u8;
        state[5] = 3;
    } else {
        state[4] = 0;
        state[5] = 0;
    }
    one_byte(scope, &out)
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let is_end = args.get(1).boolean_value(scope);
    let encoding = args.get(2).uint32_value(scope)?;
    let mut state_buf = bytes_mut(scope, args.get(3))?;
    let state = state_buf.slice();
    if state.len() < 6 {
        return None;
    }

    let input_val = args.get(4);
    let mut decode = |scope: &mut PinScope<'s, '_>, input: &[u8]| -> Option<Local<'s, Value>> {
        match encoding {
            ENC_UTF8 => decode_utf8(scope, state, input, is_end),
            ENC_UTF16LE => decode_utf16le(scope, state, input, is_end),
            ENC_BASE64 => decode_base64(scope, state, input, false, is_end),
            ENC_BASE64URL => decode_base64(scope, state, input, true, is_end),
            ENC_HEX => to_string(scope, "hex", input),
            ENC_LATIN1 => to_string(scope, "latin1", input),
            ENC_ASCII => to_string(scope, "ascii", input),
            _ => None,
        }
    };

    if input_val.is_undefined() {
        decode(scope, &[])
    } else {
        with_bytes(input_val, |bytes| decode(scope, bytes))?
    }
}
