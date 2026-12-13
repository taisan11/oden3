use http::{
    HeaderMap, HeaderName, HeaderValue, Method, Response, StatusCode, Uri,
    header::{CONNECTION, CONTENT_LENGTH, DATE, EXPECT, HOST, TRANSFER_ENCODING},
    uri::Authority,
};
use std::{
    io::{self, Write},
    net::SocketAddr,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::{io::AsyncReadExt, net::tcp::OwnedReadHalf};

const HEAD_LIMIT: usize = 64 * 1024;
const READ_SIZE: usize = 8192;

pub(super) struct ReadBuffer {
    reader: OwnedReadHalf,
    bytes: Vec<u8>,
    start: usize,
}

impl ReadBuffer {
    pub(super) fn new(reader: OwnedReadHalf) -> Self {
        Self {
            reader,
            bytes: Vec::with_capacity(READ_SIZE),
            start: 0,
        }
    }

    fn available(&self) -> &[u8] {
        &self.bytes[self.start..]
    }

    async fn fill(&mut self) -> io::Result<bool> {
        if self.start != 0 {
            self.bytes.copy_within(self.start.., 0);
            self.bytes.truncate(self.bytes.len() - self.start);
            self.start = 0;
        }
        self.bytes.reserve(READ_SIZE);
        Ok(self.reader.read_buf(&mut self.bytes).await? != 0)
    }

    pub(super) async fn head(&mut self, address: SocketAddr) -> io::Result<Option<RequestHead>> {
        loop {
            if let Some((used, head)) = RequestHead::parse(self.available(), address)? {
                self.start += used;
                return Ok(Some(head));
            }
            if self.available().len() >= HEAD_LIMIT {
                return Err(invalid("Request headers are too large"));
            }
            if !self.fill().await? {
                return if self.available().is_empty() {
                    Ok(None)
                } else {
                    Err(eof())
                };
            }
        }
    }

    async fn require(&mut self) -> io::Result<()> {
        if self.fill().await? {
            Ok(())
        } else {
            Err(eof())
        }
    }

    async fn data(&mut self, remaining: &mut u64) -> io::Result<Vec<u8>> {
        if self.available().is_empty() {
            self.require().await?;
        }
        let len = self
            .available()
            .len()
            .min(READ_SIZE)
            .min(usize::try_from(*remaining).unwrap_or(usize::MAX));
        let data = self.available()[..len].to_vec();
        self.start += len;
        *remaining -= len as u64;
        Ok(data)
    }
}

#[derive(Clone, Copy)]
pub(super) enum Framing {
    Length(u64),
    Chunked,
}

impl Framing {
    pub(super) fn is_empty(self) -> bool {
        matches!(self, Self::Length(0))
    }
}

pub(super) struct RequestHead {
    pub(super) method: Method,
    pub(super) url: String,
    pub(super) headers: HeaderMap,
    pub(super) framing: Framing,
    pub(super) expect_continue: bool,
    pub(super) keep_alive: bool,
    pub(super) http10: bool,
}

impl RequestHead {
    fn parse(data: &[u8], address: SocketAddr) -> io::Result<Option<(usize, Self)>> {
        let mut raw = [httparse::EMPTY_HEADER; 100];
        let mut request = httparse::Request::new(&mut raw);
        let used = match request.parse(&data[..data.len().min(HEAD_LIMIT)]) {
            Ok(httparse::Status::Complete(used)) => used,
            Ok(httparse::Status::Partial) => return Ok(None),
            Err(_) => return Err(invalid("Invalid request headers")),
        };
        let method = Method::from_bytes(request.method.unwrap().as_bytes())
            .map_err(|_| invalid("Invalid request method"))?;
        let http10 = request.version == Some(0);
        let mut headers = HeaderMap::with_capacity(request.headers.len());
        for header in request.headers {
            let name = HeaderName::from_bytes(header.name.as_bytes())
                .map_err(|_| invalid("Invalid request header name"))?;
            let value = HeaderValue::from_bytes(header.value)
                .map_err(|_| invalid("Invalid request header value"))?;
            headers.append(name, value);
        }
        let length = content_length(&headers)?;
        let framing = if headers.contains_key(TRANSFER_ENCODING) {
            if http10 || length.is_some() || !only_chunked(&headers) {
                return Err(invalid("Invalid request transfer encoding"));
            }
            Framing::Chunked
        } else {
            Framing::Length(length.unwrap_or(0))
        };
        let expect_continue =
            !http10 && !framing.is_empty() && has_token(&headers, EXPECT, b"100-continue");
        let keep_alive = !has_token(&headers, CONNECTION, b"close")
            && (!http10 || has_token(&headers, CONNECTION, b"keep-alive"));
        let target: Uri = request
            .path
            .unwrap()
            .parse()
            .map_err(|_| invalid("Invalid request target"))?;
        let url = if method == Method::CONNECT {
            String::new()
        } else {
            let host = headers
                .get(HOST)
                .and_then(|value| Authority::try_from(value.as_bytes()).ok());
            let authority = target.authority().or(host.as_ref());
            let path = target.path_and_query().map_or("/", |path| path.as_str());
            let path = if path == "*" { "/" } else { path };
            let url = match authority {
                Some(authority) if !authority.as_str().contains('@') => {
                    format!("http://{authority}{path}")
                }
                Some(_) => return Err(invalid("Invalid authority")),
                None => format!("http://{address}{path}"),
            };
            let url = url::Url::parse(&url).map_err(|_| invalid("Invalid request URL"))?;
            if !url.username().is_empty()
                || url.password().is_some_and(|password| !password.is_empty())
            {
                return Err(invalid("Invalid request URL"));
            }
            url.into()
        };
        Ok(Some((
            used,
            Self {
                method,
                url,
                headers,
                framing,
                expect_continue,
                keep_alive,
                http10,
            },
        )))
    }
}

pub(super) enum BodyReader {
    Length(u64),
    Chunked { remaining: u64, crlf: bool },
    Done,
}

impl BodyReader {
    pub(super) fn new(framing: Framing) -> Self {
        match framing {
            Framing::Length(length) => Self::Length(length),
            Framing::Chunked => Self::Chunked {
                remaining: 0,
                crlf: false,
            },
        }
    }

    pub(super) fn is_done(&self) -> bool {
        matches!(self, Self::Length(0) | Self::Done)
    }

    pub(super) async fn read(&mut self, input: &mut ReadBuffer) -> io::Result<Option<Vec<u8>>> {
        match self {
            Self::Length(0) | Self::Done => Ok(None),
            Self::Length(remaining) => input.data(remaining).await.map(Some),
            Self::Chunked { remaining, crlf } => {
                if *remaining == 0 {
                    if *crlf {
                        while input.available().len() < 2 {
                            input.require().await?;
                        }
                        if !input.available().starts_with(b"\r\n") {
                            return Err(invalid("Invalid chunk delimiter"));
                        }
                        input.start += 2;
                        *crlf = false;
                    }
                    loop {
                        match httparse::parse_chunk_size(input.available()) {
                            Ok(httparse::Status::Complete((used, 0))) => {
                                // Do not consume the last chunk header until all trailers arrive.
                                loop {
                                    let mut headers = [httparse::EMPTY_HEADER; 100];
                                    match httparse::parse_headers(
                                        &input.available()[used..],
                                        &mut headers,
                                    ) {
                                        Ok(httparse::Status::Complete((offset, _)))
                                            if used + offset <= HEAD_LIMIT =>
                                        {
                                            input.start += used + offset;
                                            *self = Self::Done;
                                            return Ok(None);
                                        }
                                        Ok(httparse::Status::Partial)
                                            if input.available().len() < HEAD_LIMIT =>
                                        {
                                            input.require().await?
                                        }
                                        _ => return Err(invalid("Invalid chunk trailers")),
                                    }
                                }
                            }
                            Ok(httparse::Status::Complete((used, size))) if used <= HEAD_LIMIT => {
                                *remaining = size;
                                *crlf = true;
                                input.start += used;
                                break;
                            }
                            Ok(httparse::Status::Partial)
                                if input.available().len() < HEAD_LIMIT =>
                            {
                                input.require().await?
                            }
                            _ => return Err(invalid("Invalid chunk size")),
                        }
                    }
                }
                input.data(remaining).await.map(Some)
            }
        }
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn eof() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "unexpected EOF")
}

fn tokens(headers: &HeaderMap, name: HeaderName) -> impl Iterator<Item = &[u8]> {
    headers.get_all(name).into_iter().flat_map(|value| {
        value
            .as_bytes()
            .split(|&b| b == b',')
            .map(|token| token.trim_ascii())
    })
}

fn has_token(headers: &HeaderMap, name: HeaderName, token: &[u8]) -> bool {
    tokens(headers, name).any(|value| value.eq_ignore_ascii_case(token))
}

fn only_chunked(headers: &HeaderMap) -> bool {
    let mut encodings = tokens(headers, TRANSFER_ENCODING);
    encodings
        .next()
        .is_some_and(|token| token.eq_ignore_ascii_case(b"chunked"))
        && encodings.next().is_none()
}

fn content_length(headers: &HeaderMap) -> io::Result<Option<u64>> {
    let mut length = None;
    for value in tokens(headers, CONTENT_LENGTH) {
        let parsed = std::str::from_utf8(value)
            .ok()
            .filter(|value| !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|value| value.parse().ok())
            .ok_or_else(|| invalid("Invalid content length"))?;
        if length
            .replace(parsed)
            .is_some_and(|previous| previous != parsed)
        {
            return Err(invalid("Conflicting content lengths"));
        }
    }
    Ok(length)
}

pub(super) struct ResponseFraming {
    pub(super) close: bool,
    pub(super) body: bool,
    pub(super) chunked: bool,
    pub(super) length: Option<u64>,
}

thread_local! {
    static DATE_CACHE: std::cell::RefCell<(u64, String)> = const { std::cell::RefCell::new((u64::MAX, String::new())) };
}

pub(super) fn encode_head<T>(
    output: &mut Vec<u8>,
    response: &Response<T>,
    head_only: bool,
    http10: bool,
    close: bool,
    known_length: Option<u64>,
) -> io::Result<ResponseFraming> {
    let status = response.status();
    let headers = response.headers();
    let length_allowed = !matches!(status, StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED);
    let body = length_allowed && !head_only;
    let user_transfer = headers.contains_key(TRANSFER_ENCODING);
    let explicit_length = content_length(headers)?;
    let length = if length_allowed && !(user_transfer && body) {
        explicit_length.or(if body { known_length } else { None })
    } else {
        None
    };
    let chunked = body && length.is_none() && !http10;
    let close =
        close || has_token(headers, CONNECTION, b"close") || (body && length.is_none() && !chunked);
    output.clear();
    let version = if http10 { "HTTP/1.0" } else { "HTTP/1.1" };
    write!(
        output,
        "{version} {} {}\r\n",
        status.as_u16(),
        status.canonical_reason().unwrap_or("")
    )?;
    for (name, value) in headers {
        if matches!(*name, CONTENT_LENGTH | TRANSFER_ENCODING | CONNECTION) {
            continue;
        }
        output.extend_from_slice(name.as_str().as_bytes());
        output.extend_from_slice(b": ");
        output.extend_from_slice(value.as_bytes());
        output.extend_from_slice(b"\r\n");
    }
    if !headers.contains_key(DATE) {
        let now = SystemTime::now();
        let second = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        DATE_CACHE.with_borrow_mut(|cache| {
            if cache.0 != second {
                *cache = (second, httpdate::fmt_http_date(now));
            }
            output.extend_from_slice(b"date: ");
            output.extend_from_slice(cache.1.as_bytes());
            output.extend_from_slice(b"\r\n");
        });
    }
    if let Some(length) = length {
        write!(output, "content-length: {length}\r\n")?;
    } else if chunked {
        output.extend_from_slice(b"transfer-encoding: chunked\r\n");
    }
    if close {
        output.extend_from_slice(b"connection: close\r\n");
    } else if http10 {
        output.extend_from_slice(b"connection: keep-alive\r\n");
    }
    output.extend_from_slice(b"\r\n");
    Ok(ResponseFraming {
        close,
        body,
        chunked,
        length,
    })
}

pub(super) fn encode_chunk(output: &mut Vec<u8>, chunked: bool, data: &[u8]) -> io::Result<()> {
    if chunked {
        write!(output, "{:x}\r\n", data.len())?;
    }
    output.extend_from_slice(data);
    if chunked {
        output.extend_from_slice(b"\r\n");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::RequestHead;

    #[test]
    fn fragmented_head_and_pipeline_boundary() {
        let addr = "127.0.0.1:80".parse().unwrap();
        let first = b"GET /first HTTP/1.1\r\nHost: localhost\r\n\r\n";
        let second = b"GET /second HTTP/1.1\r\nHost: localhost\r\n\r\n";
        for end in 0..first.len() {
            assert!(RequestHead::parse(&first[..end], addr).unwrap().is_none());
        }
        let input = [first.as_slice(), second.as_slice()].concat();
        let (used, request) = RequestHead::parse(&input, addr).unwrap().unwrap();
        assert_eq!(request.url, "http://localhost/first");
        assert_eq!(&input[used..], second);
    }

    #[test]
    fn rejects_ambiguous_request_lengths() {
        let addr = "127.0.0.1:80".parse().unwrap();
        for headers in [
            "Content-Length: 2\r\nContent-Length: 3",
            "Content-Length: 2\r\nTransfer-Encoding: chunked",
            "Transfer-Encoding: chunked, chunked",
            "Content-Length: +2",
        ] {
            let head = format!("POST / HTTP/1.1\r\nHost: localhost\r\n{headers}\r\n\r\n");
            assert!(RequestHead::parse(head.as_bytes(), addr).is_err());
        }
    }
}
