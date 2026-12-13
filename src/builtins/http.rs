use crate::{
    host::{byte_array, bytes, set_str, string},
    throw_error,
};
use shiguredo_http11::{
    BodyProgress, DecoderLimits, EncodeError, Error, HeaderName, Method, Request, RequestDecoder,
    Response, ResponseDecoder, encode_chunk,
};
use std::{
    borrow::Cow,
    io::{self, Write},
};
use v8::{Local, PinScope, Value};

const HEAD_LIMIT: usize = 16 * 1024;
type HeaderFields = Vec<(HeaderName, String)>;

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

fn head_error_code(error: &io::Error) -> &'static str {
    match error
        .get_ref()
        .and_then(|error| error.downcast_ref::<Error>())
    {
        Some(
            Error::BufferOverflow { .. }
            | Error::TooManyHeaders { .. }
            | Error::HeaderLineTooLong { .. }
            | Error::StartLineTooLong { .. },
        ) => "HPE_HEADER_OVERFLOW",
        Some(Error::InvalidData(message)) if message.starts_with("invalid Content-Length") => {
            "HPE_INVALID_CONTENT_LENGTH"
        }
        Some(Error::InvalidData(message)) if message.contains("Transfer-Encoding") => {
            "HPE_UNEXPECTED_CONTENT_LENGTH"
        }
        Some(Error::InvalidData(message))
            if message.starts_with("invalid header line")
                || message.starts_with("request contains multiple Host") =>
        {
            "HPE_INVALID_HEADER_TOKEN"
        }
        Some(Error::InvalidData(message))
            if message.starts_with("invalid request line: invalid method") =>
        {
            "HPE_INVALID_METHOD"
        }
        Some(Error::InvalidData(message))
            if message.starts_with("invalid request-target")
                || message.starts_with("invalid request line: invalid request-target") =>
        {
            "HPE_INVALID_URL"
        }
        Some(Error::InvalidData(message)) if message.ends_with("invalid protocol version") => {
            "HPE_INVALID_VERSION"
        }
        Some(Error::InvalidData(message)) if message.starts_with("invalid status line:") => {
            "HPE_INVALID_STATUS"
        }
        _ if error.to_string().contains("too large") => "HPE_HEADER_OVERFLOW",
        _ => "HPE_INVALID_CONSTANT",
    }
}

fn throw_head_error<'s>(
    scope: &mut PinScope<'s, '_>,
    error: &io::Error,
) -> Option<Local<'s, Value>> {
    let message = v8::String::new(scope, &error.to_string())?;
    let exception = v8::Exception::error(scope, message);
    set_str(
        scope,
        Local::<v8::Object>::try_from(exception).ok()?,
        "code",
        head_error_code(error),
    )?;
    Some(scope.throw_exception(exception))
}

fn chunk_decoder(trailer_lines: &[u8]) -> io::Result<RequestDecoder> {
    let mut decoder = RequestDecoder::with_limits(DecoderLimits {
        max_buffer_size: 4 * HEAD_LIMIT,
        max_header_line_size: 2 * HEAD_LIMIT,
        max_chunk_line_size: HEAD_LIMIT,
        max_body_size: u64::MAX,
        ..DecoderLimits::default()
    });
    let decode = io::Error::other;
    decoder
        .feed(b"POST / HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n")
        .map_err(decode)?;
    // Declare the observed names only in this private decoder. The original trailer
    // fields still go through the crate's syntax and prohibited-field checks.
    if !trailer_lines.is_empty() {
        let mut declaration = Vec::from(&b"Trailer: "[..]);
        for line in trailer_lines.split(|&b| b == b'\n') {
            let colon = memchr::memchr(b':', line)
                .ok_or_else(|| io::Error::other("Invalid chunk trailer"))?;
            let name = HeaderName::new(&line[..colon]).map_err(io::Error::other)?;
            declaration.extend_from_slice(name.as_bytes());
            declaration.push(b',');
        }
        declaration.extend_from_slice(b"\r\n");
        decoder.feed(&declaration).map_err(decode)?;
    }
    decoder.feed(b"\r\n").map_err(decode)?;
    decoder.decode_headers().map_err(decode)?;
    Ok(decoder)
}

fn decode_chunk_prefix(
    data: &[u8],
    after_data: bool,
) -> io::Result<Option<(usize, u64, HeaderFields)>> {
    let suffix = if after_data {
        if data.len() < 2 {
            return Ok(None);
        }
        if !data.starts_with(b"\r\n") {
            return Err(io::Error::other("Invalid chunk delimiter"));
        }
        2
    } else {
        0
    };
    let data = &data[suffix..];
    let limited = &data[..data.len().min(HEAD_LIMIT)];
    let incomplete = || {
        if data.len() < HEAD_LIMIT {
            Ok(None)
        } else {
            Err(io::Error::other("Chunk framing is too large"))
        }
    };
    let Some(line_end) = memchr::memmem::find(limited, b"\r\n") else {
        return incomplete();
    };
    let chunks_at = line_end + 2;
    let mut decoder = chunk_decoder(&[])?;
    decoder
        .feed(&limited[..chunks_at])
        .map_err(io::Error::other)?;
    decoder.progress().map_err(io::Error::other)?;
    // The public decoder validates the size line, but does not expose the length
    // needed by Node's streaming JS parser.
    let digits = limited[..line_end]
        .iter()
        .position(|b| !b.is_ascii_hexdigit())
        .unwrap_or(line_end);
    let digits = std::str::from_utf8(&limited[..digits]).map_err(io::Error::other)?;
    let size = u64::from_str_radix(digits, 16).map_err(io::Error::other)?;
    if size != 0 {
        return Ok(Some((suffix + chunks_at, size, Vec::new())));
    }
    let Some(end) = super::serve::http1::trailer_end(&limited[chunks_at..]) else {
        return incomplete();
    };
    let trailers = &limited[chunks_at..chunks_at + end];
    if end > 2 {
        decoder = chunk_decoder(&trailers[..end - 4])?;
        decoder
            .feed(&limited[..chunks_at])
            .map_err(io::Error::other)?;
    }
    let trailers = if trailers.is_ascii() {
        Cow::Borrowed(trailers)
    } else {
        Cow::Owned(
            trailers
                .iter()
                .copied()
                .map(char::from)
                .collect::<String>()
                .into_bytes(),
        )
    };
    decoder.feed(&trailers).map_err(io::Error::other)?;
    match decoder.progress().map_err(io::Error::other)? {
        BodyProgress::Complete { trailers } => Ok(Some((suffix + chunks_at + end, 0, trailers))),
        _ => Err(io::Error::other("Invalid chunk trailers")),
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
    let response_prefix = b"HTTP/";
    if !request && !response_prefix.starts_with(&data[..data.len().min(response_prefix.len())]) {
        return Err(io::Error::other("Invalid HTTP response prefix"));
    }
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

fn encode_request_head(
    version: String,
    method: String,
    target: String,
    fields: HeaderFields,
) -> Result<Vec<u8>, EncodeError> {
    let target_offset = method.len() + 1;
    // The crate classifies any target containing "://" as absolute-form.
    let origin = target.starts_with('/') && target.contains("://");
    let (encoded_target, original) = if origin {
        (target.replace("://", "~//"), Some(target))
    } else {
        (target, None)
    };
    let mut request = Request::with_version(Method::new(method)?, encoded_target, version)?;
    let mut length = None;
    for (name, value) in fields {
        if name == "Content-Length" {
            length = Some((name, value));
        } else {
            request.add_header(name, value)?;
        }
    }
    let mut output = request.encode_headers()?;
    if let Some(target) = original {
        output[target_offset..target_offset + target.len()].copy_from_slice(target.as_bytes());
    }
    // Node validates Content-Length and streams the body separately. The
    // request encoder requires an in-memory body of exactly that length.
    if let Some((name, value)) = length {
        output.truncate(output.len() - 2);
        output.extend_from_slice(name.as_bytes());
        output.extend_from_slice(b": ");
        output.extend_from_slice(value.as_bytes());
        output.extend_from_slice(b"\r\n\r\n");
    }
    Ok(output)
}

fn encode_head<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let version = string(scope, args.get(2))?;
    let kind = args.get(3);
    let target = string(scope, args.get(4))?;
    let pairs = Local::<v8::Array>::try_from(args.get(5)).ok()?;
    let mut fields = Vec::with_capacity(pairs.length() as usize);
    for i in 0..pairs.length() {
        let pair = Local::<v8::Array>::try_from(pairs.get_index(scope, i)?).ok()?;
        let name = string(scope, pair.get_index(scope, 0)?)?;
        let value = string(scope, pair.get_index(scope, 1)?)?;
        let name = match HeaderName::new(name) {
            Ok(name) => name,
            Err(error) => return Some(throw_error(scope, &error.to_string())),
        };
        fields.push((name, value));
    }
    let encoded = if kind.is_number() {
        Response::with_version(version, kind.uint32_value(scope)? as u16, target).and_then(
            |mut response| {
                response.set_omit_body(true);
                for (name, value) in fields {
                    response.add_header(name, value)?;
                }
                response.encode_headers()
            },
        )
    } else {
        encode_request_head(version, string(scope, kind)?, target, fields)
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

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    match crate::host::string(scope, args.get(1))?.as_str() {
        "encodeHead" => encode_head(scope, args),
        "parseHead" => {
            let data = bytes(scope, args.get(2))?;
            let (used, version, status, method, target, fields) =
                match decode_head(&data, args.get(3).is_true()) {
                    Ok(Some(head)) => head,
                    Ok(None) => return Some(v8::null(scope).into()),
                    Err(err) => return throw_head_error(scope, &err),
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
            match decode_chunk_prefix(&data, args.get(3).is_true()) {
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
    use super::{decode_chunk_prefix, decode_head, encode_request_head, head_error_code};
    use shiguredo_http11::HeaderName;

    #[test]
    fn invalid_response_prefix_fails_before_headers_are_complete() {
        for partial in [&b""[..], &b"H"[..], &b"HTTP/1.1 200 OK\r\n"[..]] {
            assert!(decode_head(partial, false).unwrap().is_none());
        }
        let error = decode_head(b"HTP", false).unwrap_err();
        assert_eq!(head_error_code(&error), "HPE_INVALID_CONSTANT");
    }

    #[test]
    fn request_target_can_contain_absolute_urls_in_its_query() {
        let target = "/?next=https://elsewhere.test/path&other=http://other.test/";
        let output = encode_request_head(
            "HTTP/1.1".into(),
            "GET".into(),
            target.into(),
            vec![(HeaderName::from_static(b"Host"), "localhost".into())],
        )
        .unwrap();
        assert_eq!(
            output,
            format!("GET {target} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes()
        );
    }

    #[test]
    fn node_trailer_opt_in_only_relaxes_the_declaration_requirement() {
        let fragment = b"0\r\nX-Trailer: caf\xe9\r\n\r\n";
        let (used, size, trailers) = decode_chunk_prefix(fragment, false).unwrap().unwrap();
        assert_eq!((used, size), (fragment.len(), 0));
        assert_eq!(trailers[0].0.as_str(), "X-Trailer");
        assert_eq!(trailers[0].1, "café");
        assert!(decode_chunk_prefix(b"0\r\nContent-Length: 1\r\n\r\n", false).is_err());
    }

    #[test]
    fn keeps_specific_node_header_errors() {
        let invalid = b"POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: invalid\r\n\r\n";
        assert_eq!(
            head_error_code(&decode_head(invalid, true).unwrap_err()),
            "HPE_INVALID_CONTENT_LENGTH"
        );
        let mut many = b"GET / HTTP/1.1\r\nHost: localhost\r\n".to_vec();
        for _ in 0..100 {
            many.extend_from_slice(b"X-Extra: yes\r\n");
        }
        many.extend_from_slice(b"\r\n");
        assert_eq!(
            head_error_code(&decode_head(&many, true).unwrap_err()),
            "HPE_HEADER_OVERFLOW"
        );
    }
}
