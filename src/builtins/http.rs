use super::serve_http1::{encode_chunk, parse_chunk, parse_head};
use crate::{
    host::{byte_array, bytes},
    throw_error,
};
use std::io::{self, Write};
use v8::{Local, PinScope, Value};

const HEAD_LIMIT: usize = 16 * 1024;

fn latin1<'s>(scope: &mut PinScope<'s, '_>, bytes: &[u8]) -> Option<Local<'s, Value>> {
    Some(v8::String::new_from_one_byte(scope, bytes, v8::NewStringType::Normal)?.into())
}

fn headers<'s>(
    scope: &mut PinScope<'s, '_>,
    headers: &[httparse::Header<'_>],
) -> Option<Local<'s, Value>> {
    let mut fields = Vec::with_capacity(headers.len() * 2);
    for header in headers {
        fields.push(latin1(scope, header.name.as_bytes())?);
        fields.push(latin1(scope, header.value.trim_ascii())?);
    }
    Some(v8::Array::new_with_elements(scope, &fields).into())
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    match crate::host::string(scope, args.get(1))?.as_str() {
        "parseHead" => {
            let data = bytes(scope, args.get(2))?;
            let mut raw = [httparse::EMPTY_HEADER; 100];
            let (used, version, first, second, raw_headers);
            if args.get(3).is_true() {
                let mut request = httparse::Request::new(&mut raw);
                match parse_head(&data, HEAD_LIMIT, |data| request.parse(data)) {
                    Ok(Some(size)) => used = size,
                    Ok(None) => return Some(v8::null(scope).into()),
                    Err(err) => return Some(throw_error(scope, &err.to_string())),
                }
                version = request.version?;
                first = latin1(scope, request.method?.as_bytes())?;
                second = latin1(scope, request.path?.as_bytes())?;
                raw_headers = headers(scope, request.headers)?;
            } else {
                let mut response = httparse::Response::new(&mut raw);
                match parse_head(&data, HEAD_LIMIT, |data| response.parse(data)) {
                    Ok(Some(size)) => used = size,
                    Ok(None) => return Some(v8::null(scope).into()),
                    Err(err) => return Some(throw_error(scope, &err.to_string())),
                }
                version = response.version?;
                first = v8::Integer::new_from_unsigned(scope, u32::from(response.code?)).into();
                second = latin1(scope, response.reason.unwrap_or_default().as_bytes())?;
                raw_headers = headers(scope, response.headers)?;
            }
            let used = v8::Integer::new_from_unsigned(scope, used as u32).into();
            let version = latin1(scope, if version == 0 { b"1.0" } else { b"1.1" })?;
            Some(
                v8::Array::new_with_elements(scope, &[used, version, first, second, raw_headers])
                    .into(),
            )
        }
        "parseChunk" => {
            let data = bytes(scope, args.get(2))?;
            let mut trailers = [httparse::EMPTY_HEADER; 100];
            match parse_chunk(&data, args.get(3).is_true(), HEAD_LIMIT, &mut trailers) {
                Ok(Some((used, size, trailers))) if size <= (1 << 53) - 1 => {
                    let used = v8::Integer::new_from_unsigned(scope, used as u32).into();
                    let size = v8::Number::new(scope, size as f64).into();
                    let trailers = headers(scope, trailers)?;
                    Some(v8::Array::new_with_elements(scope, &[used, size, trailers]).into())
                }
                Ok(None) => Some(v8::null(scope).into()),
                _ => Some(throw_error(scope, "Invalid chunk framing")),
            }
        }
        "encode" => {
            let mut output = bytes(scope, args.get(2))?;
            let data = bytes(scope, args.get(3))?;
            if !data.is_empty() {
                encode_chunk(&mut output, args.get(4).is_true(), &data).ok()?;
            }
            if args.get(5).is_true() {
                output.extend_from_slice(b"0\r\n\r\n");
            }
            byte_array(scope, output)
        }
        "parserConsumeAbort" => {
            let mut stderr = io::stderr().lock();
            let _ = writeln!(
                stderr,
                "Assertion failed: HTTPParser::Consume requires a stream"
            );
            let _ = stderr.flush();
            drop(stderr);
            #[cfg(windows)]
            std::process::exit(134);
            #[cfg(not(windows))]
            std::process::abort();
        }
        _ => Some(throw_error(scope, "Unknown http operation")),
    }
}
