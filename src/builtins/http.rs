use crate::{
    host::{byte_array, bytes, string},
    throw_error,
};
use shiguredo_http11::{
    DecoderLimits, HeaderName, Method, RequestDecoder, RequestHead, ResponseDecoder, ResponseHead,
    decode_chunk_prefix, encode_chunk, encode_request_head, encode_response_head,
};
use std::{
    borrow::Cow,
    io::{self, Write},
};
use v8::{Local, PinScope, Value};

const HEAD_LIMIT: usize = 16 * 1024;

fn latin1<'s>(scope: &mut PinScope<'s, '_>, bytes: &[u8]) -> Option<Local<'s, Value>> {
    Some(v8::String::new_from_one_byte(scope, bytes, v8::NewStringType::Normal)?.into())
}

fn headers<'s>(
    scope: &mut PinScope<'s, '_>,
    headers: &[(HeaderName, String)],
) -> Option<Local<'s, Value>> {
    let mut fields = Vec::with_capacity(headers.len() * 2);
    for (name, value) in headers {
        fields.push(latin1(scope, name.as_bytes())?);
        fields.push(wire_string(scope, value)?);
    }
    Some(v8::Array::new_with_elements(scope, &fields).into())
}

fn wire_string<'s>(scope: &mut PinScope<'s, '_>, value: &str) -> Option<Local<'s, Value>> {
    if value.is_ascii() {
        latin1(scope, value.as_bytes())
    } else {
        latin1(scope, &value.chars().map(|ch| ch as u8).collect::<Vec<_>>())
    }
}

fn decode_head(
    data: &[u8],
    request: bool,
) -> Result<
    Option<(
        usize,
        String,
        Option<u16>,
        String,
        String,
        Vec<(HeaderName, String)>,
    )>,
    io::Error,
> {
    let data = &data[..data.len().min(HEAD_LIMIT)];
    let end = memchr::memmem::find(data, b"\r\n\r\n").map(|start| start + 4);
    let Some(used) = end else {
        return if data.len() == HEAD_LIMIT {
            Err(io::Error::other("HTTP headers are too large"))
        } else {
            Ok(None)
        };
    };
    let data = &data[..used];
    let data = if data.is_ascii() {
        Cow::Borrowed(data)
    } else {
        Cow::Owned(
            data.iter()
                .copied()
                .map(char::from)
                .collect::<String>()
                .into_bytes(),
        )
    };
    let limits = DecoderLimits {
        max_buffer_size: 2 * HEAD_LIMIT,
        max_start_line_size: 2 * HEAD_LIMIT,
        max_header_line_size: 2 * HEAD_LIMIT,
        max_body_size: u64::MAX,
        ..DecoderLimits::default()
    };
    let decoded = if request {
        let mut decoder = RequestDecoder::with_limits(limits);
        decoder
            .feed(&data)
            .and_then(|()| decoder.decode_headers())
            .map_err(io::Error::other)?
            .map(|(head, _)| {
                let (method, uri, version, headers) = head.into_parts();
                (used, version, None, method.as_str().into(), uri, headers)
            })
    } else {
        let mut decoder = ResponseDecoder::with_limits(limits);
        decoder
            .feed(&data)
            .and_then(|()| decoder.decode_headers())
            .map_err(io::Error::other)?
            .map(|(head, _)| {
                let (version, status, reason, headers) = head.into_parts();
                (used, version, Some(status), String::new(), reason, headers)
            })
    };
    Ok(decoded)
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    match crate::host::string(scope, args.get(1))?.as_str() {
        "encodeHead" => {
            let version = string(scope, args.get(2))?;
            let target = string(scope, args.get(4))?;
            let pairs = Local::<v8::Array>::try_from(args.get(5)).ok()?;
            let mut fields = Vec::with_capacity(pairs.length() as usize);
            for i in 0..pairs.length() {
                let pair = Local::<v8::Array>::try_from(pairs.get_index(scope, i)?).ok()?;
                let name = pair.get_index(scope, 0)?;
                let value = pair.get_index(scope, 1)?;
                fields.push((string(scope, name)?, string(scope, value)?));
            }
            let kind = args.get(3);
            let encoded = if kind.is_number() {
                ResponseHead::with_version(&version, kind.uint32_value(scope)? as u16, &target)
                    .and_then(|mut head| {
                        for (name, value) in &fields {
                            head.add_header(HeaderName::new(name)?, value)?;
                        }
                        Ok(encode_response_head(&head))
                    })
            } else {
                let method = string(scope, kind)?;
                Method::new(method)
                    .map_err(Into::into)
                    .and_then(|method| RequestHead::with_version(method, &target, &version))
                    .and_then(|mut head| {
                        for (name, value) in &fields {
                            head.add_header(HeaderName::new(name)?, value)?;
                        }
                        Ok(encode_request_head(&head))
                    })
            };
            match encoded {
                Ok(mut output) => {
                    if !output.is_ascii() {
                        output = std::str::from_utf8(&output)
                            .ok()?
                            .chars()
                            .map(|ch| ch as u8)
                            .collect();
                    }
                    byte_array(scope, output)
                }
                Err(error) => Some(throw_error(scope, &error.to_string())),
            }
        }
        "parseHead" => {
            let data = bytes(scope, args.get(2))?;
            let (used, version, status, method, target, fields) =
                match decode_head(&data, args.get(3).is_true()) {
                    Ok(Some(head)) => head,
                    Ok(None) => return Some(v8::null(scope).into()),
                    Err(err) => return Some(throw_error(scope, &err.to_string())),
                };
            let version = match version.as_str() {
                "HTTP/1.0" => latin1(scope, b"1.0")?,
                "HTTP/1.1" => latin1(scope, b"1.1")?,
                _ => return Some(throw_error(scope, "Unsupported HTTP version")),
            };
            let first = match status {
                Some(status) => v8::Integer::new_from_unsigned(scope, status.into()).into(),
                None => wire_string(scope, &method)?,
            };
            let second = wire_string(scope, &target)?;
            let raw_headers = headers(scope, &fields)?;
            let used = v8::Integer::new_from_unsigned(scope, used as u32).into();
            Some(
                v8::Array::new_with_elements(scope, &[used, version, first, second, raw_headers])
                    .into(),
            )
        }
        "parseChunk" => {
            let data = bytes(scope, args.get(2))?;
            match decode_chunk_prefix(&data, args.get(3).is_true(), HEAD_LIMIT, true) {
                Ok(Some((used, size, trailers))) if size < (1 << 53) => {
                    let used = v8::Integer::new_from_unsigned(scope, used as u32).into();
                    let size = v8::Number::new(scope, size as f64).into();
                    let trailers = headers(scope, &trailers)?;
                    Some(v8::Array::new_with_elements(scope, &[used, size, trailers]).into())
                }
                Ok(None) => Some(v8::null(scope).into()),
                _ => Some(throw_error(scope, "Invalid chunk framing")),
            }
        }
        "encode" => {
            let mut output = bytes(scope, args.get(2))?;
            let data = bytes(scope, args.get(3))?;
            if !data.is_empty() && args.get(4).is_true() {
                output.extend(encode_chunk(&data));
            } else {
                output.extend(data);
            }
            if args.get(5).is_true() {
                output.extend(encode_chunk(&[]));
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

#[cfg(test)]
mod tests {
    use shiguredo_http11::decode_chunk_prefix;

    #[test]
    fn node_trailer_opt_in_only_relaxes_the_declaration_requirement() {
        assert!(decode_chunk_prefix(b"0\r\nX-Trailer: yes\r\n\r\n", false, 1024, false).is_err());
        let fragment = b"0\r\nX-Trailer: caf\xe9\r\n\r\n";
        let (used, size, trailers) = decode_chunk_prefix(fragment, false, 1024, true)
            .unwrap()
            .unwrap();
        assert_eq!((used, size), (fragment.len(), 0));
        assert_eq!(trailers[0].0.as_str(), "X-Trailer");
        assert_eq!(trailers[0].1, "café");
        assert!(decode_chunk_prefix(b"0\r\nContent-Length: 1\r\n\r\n", false, 1024, true).is_err());
    }
}
