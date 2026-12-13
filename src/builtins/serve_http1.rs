use http::{Method, StatusCode, Uri, uri::Authority};
use std::{
    io::{self, Write},
    net::SocketAddr,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::net::TcpStream;

const HEAD_LIMIT: usize = 64 * 1024;
const READ_SIZE: usize = 8192;

pub(super) struct ReadBuffer {
    stream: Arc<TcpStream>,
    bytes: Vec<u8>,
    start: usize,
}

impl ReadBuffer {
    pub(super) fn new(stream: Arc<TcpStream>) -> Self {
        Self {
            stream,
            bytes: Vec::with_capacity(READ_SIZE),
            start: 0,
        }
    }

    pub(super) fn available(&self) -> &[u8] {
        &self.bytes[self.start..]
    }

    fn compact(&mut self) {
        if self.start != 0 {
            if self.start == self.bytes.len() {
                self.bytes.clear();
            } else {
                self.bytes.copy_within(self.start.., 0);
                self.bytes.truncate(self.bytes.len() - self.start);
            }
            self.start = 0;
        }
    }

    async fn fill(&mut self) -> io::Result<bool> {
        self.compact();
        self.bytes.reserve(READ_SIZE);
        loop {
            match self.stream.try_read_buf(&mut self.bytes) {
                Ok(0) => return Ok(false),
                Ok(_) => return Ok(true),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    self.stream.readable().await?;
                }
                Err(error) => return Err(error),
            }
        }
    }

    pub(super) fn try_head(
        &mut self,
        address: SocketAddr,
    ) -> io::Result<Option<Option<RequestHead>>> {
        loop {
            if !self.available().is_empty()
                && let Some((used, head)) = RequestHead::parse(self.available(), address)?
            {
                self.start += used;
                return Ok(Some(Some(head)));
            }
            if self.available().len() >= HEAD_LIMIT {
                return Err(invalid("Request headers are too large"));
            }
            self.compact();
            self.bytes.reserve(READ_SIZE);
            match self.stream.try_read_buf(&mut self.bytes) {
                Ok(0) => {
                    return if self.available().is_empty() {
                        Ok(Some(None))
                    } else {
                        Err(eof())
                    };
                }
                Ok(_) => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(error) => return Err(error),
            }
        }
    }

    pub(super) async fn head(&mut self, address: SocketAddr) -> io::Result<Option<RequestHead>> {
        loop {
            if !self.available().is_empty()
                && let Some((used, head)) = RequestHead::parse(self.available(), address)?
            {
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
    pub(super) metadata: Box<[u8]>,
    pub(super) websocket_head: Option<Vec<u8>>,
    pub(super) is_connect: bool,
    pub(super) is_head: bool,
    pub(super) allows_body: bool,
    pub(super) framing: Framing,
    pub(super) expect_continue: bool,
    pub(super) keep_alive: bool,
    pub(super) http10: bool,
}

#[inline]
pub(super) fn is_header_name_byte(b: u8) -> bool {
    matches!(
        b,
        b'!' | b'#'..=b'\'' | b'*' | b'+' | b'-' | b'.' | b'0'..=b'9'
        | b'A'..=b'Z' | b'^'..=b'z' | b'|' | b'~'
    )
}

#[inline]
pub(super) fn is_header_value_byte(b: u8) -> bool {
    b == b'\t' || (b >= 0x20 && b != 0x7f)
}

fn parse_content_length_value(raw: &[u8], length: &mut Option<u64>) -> io::Result<()> {
    for value in raw.split(|&b| b == b',').map(|token| token.trim_ascii()) {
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
    Ok(())
}

fn has_token_bytes(raw: &[u8], token: &[u8]) -> bool {
    raw.split(|&b| b == b',')
        .any(|part| part.trim_ascii().eq_ignore_ascii_case(token))
}

fn is_canonical_ipv4(host: &[u8]) -> bool {
    let mut octets = 0u8;
    for part in host.split(|&b| b == b'.') {
        if part.is_empty() || part.len() > 3 || (part.len() > 1 && part[0] == b'0') {
            return false;
        }
        let mut val = 0u16;
        for &b in part {
            if !b.is_ascii_digit() {
                return false;
            }
            val = val * 10 + u16::from(b - b'0');
        }
        if val > 255 {
            return false;
        }
        octets += 1;
        if octets > 4 {
            return false;
        }
    }
    octets == 4
}

fn is_simple_authority(authority: &[u8]) -> bool {
    if authority.is_empty() {
        return false;
    }
    let (host, port) = match memchr::memchr(b':', authority) {
        Some(idx) => (&authority[..idx], Some(&authority[idx + 1..])),
        None => (authority, None),
    };
    if host.is_empty() {
        return false;
    }
    if let Some(port) = port {
        if port.is_empty() || port.len() > 5 || port[0] == b'0' {
            return false;
        }
        let mut value = 0u32;
        for &b in port {
            if !b.is_ascii_digit() {
                return false;
            }
            value = value * 10 + u32::from(b - b'0');
        }
        if value > 65535 || value == 80 {
            return false;
        }
    }
    if host.starts_with(b".") || host.ends_with(b".") {
        return false;
    }
    let mut all_digit_or_dot = true;
    let mut prev_dot = false;
    let mut last_label_start = 0;
    for (i, &b) in host.iter().enumerate() {
        match b {
            b'0'..=b'9' => prev_dot = false,
            b'.' => {
                if prev_dot {
                    return false;
                }
                prev_dot = true;
                last_label_start = i + 1;
            }
            b'a'..=b'z' | b'-' => {
                all_digit_or_dot = false;
                prev_dot = false;
            }
            _ => return false,
        }
    }
    if all_digit_or_dot {
        is_canonical_ipv4(host)
    } else {
        !host[last_label_start].is_ascii_digit()
    }
}

fn is_simple_path_and_query(path: &[u8]) -> bool {
    if !path.starts_with(b"/") {
        return false;
    }
    let mut in_query = false;
    let mut prev_slash = false;
    for &b in path {
        if b < 0x21
            || b > 0x7e
            || matches!(
                b,
                b'\\' | b'#' | b'"' | b'\'' | b'<' | b'>' | b'`' | b'{' | b'}'
            )
        {
            return false;
        }
        if !in_query {
            if b == b'?' {
                in_query = true;
            } else if b == b'%' || (prev_slash && b == b'.') {
                return false;
            } else {
                prev_slash = b == b'/';
            }
        }
    }
    true
}

fn parse_url_slow(raw_path: &str, host: Option<&[u8]>, address: SocketAddr) -> io::Result<String> {
    let target: Uri = raw_path
        .parse()
        .map_err(|_| invalid("Invalid request target"))?;
    let host_auth = host.and_then(|value| Authority::try_from(value).ok());
    let authority = target.authority().or(host_auth.as_ref());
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
    if !url.username().is_empty() || url.password().is_some_and(|password| !password.is_empty()) {
        return Err(invalid("Invalid request URL"));
    }
    Ok(url.into())
}

impl RequestHead {
    fn parse(data: &[u8], address: SocketAddr) -> io::Result<Option<(usize, Self)>> {
        let mut raw = [httparse::EMPTY_HEADER; 100];
        let mut request = httparse::Request::new(&mut raw);
        let Some(used) = parse_head(data, HEAD_LIMIT, |data| request.parse(data))? else {
            return Ok(None);
        };
        let method_str = request.method.unwrap();
        let (is_connect, is_head, allows_body) = match method_str {
            "GET" => (false, false, false),
            "POST" | "PUT" | "DELETE" | "PATCH" | "OPTIONS" => (false, false, true),
            "HEAD" => (false, true, false),
            "CONNECT" => (true, false, true),
            other => {
                Method::from_bytes(other.as_bytes())
                    .map_err(|_| invalid("Invalid request method"))?;
                (false, false, true)
            }
        };
        let http10 = request.version == Some(0);

        let mut length: Option<u64> = None;
        let mut te_count: u8 = 0;
        let mut te_chunked = false;
        let mut has_expect_continue = false;
        let mut has_conn_close = false;
        let mut has_conn_keep_alive = false;
        let mut websocket = false;
        let mut host: Option<&[u8]> = None;
        let mut header_bytes = 0usize;

        for header in request.headers.iter() {
            let name = header.name.as_bytes();
            if name.is_empty()
                || name.len() > 32768
                || !name.iter().all(|&b| is_header_name_byte(b))
            {
                return Err(invalid("Invalid request header name"));
            }
            let value = header.value;
            if !value.iter().all(|&b| is_header_value_byte(b)) {
                return Err(invalid("Invalid request header value"));
            }
            header_bytes += name.len() + value.len() + 2;
            match name.len() {
                4 if name.eq_ignore_ascii_case(b"host") => {
                    if host.is_none() {
                        host = Some(value);
                    }
                }
                6 if name.eq_ignore_ascii_case(b"expect") => {
                    if !has_expect_continue && has_token_bytes(value, b"100-continue") {
                        has_expect_continue = true;
                    }
                }
                7 if name.eq_ignore_ascii_case(b"upgrade") => {
                    websocket |= has_token_bytes(value, b"websocket");
                }
                10 if name.eq_ignore_ascii_case(b"connection") => {
                    if !has_conn_close && has_token_bytes(value, b"close") {
                        has_conn_close = true;
                    }
                    if http10 && !has_conn_keep_alive && has_token_bytes(value, b"keep-alive") {
                        has_conn_keep_alive = true;
                    }
                }
                14 if name.eq_ignore_ascii_case(b"content-length") => {
                    parse_content_length_value(value, &mut length)?;
                }
                17 if name.eq_ignore_ascii_case(b"transfer-encoding") => {
                    for token in value.split(|&b| b == b',').map(|t| t.trim_ascii()) {
                        te_count = te_count.saturating_add(1);
                        if te_count == 1 && token.eq_ignore_ascii_case(b"chunked") {
                            te_chunked = true;
                        } else {
                            te_chunked = false;
                        }
                    }
                }
                _ => {}
            }
        }

        let framing = if te_count > 0 {
            if http10 || length.is_some() || !te_chunked {
                return Err(invalid("Invalid request transfer encoding"));
            }
            Framing::Chunked
        } else {
            Framing::Length(length.unwrap_or(0))
        };
        let expect_continue = !http10 && !framing.is_empty() && has_expect_continue;
        let keep_alive = !has_conn_close && (!http10 || has_conn_keep_alive);
        let raw_path = request.path.unwrap();

        let metadata = if is_connect {
            Box::default()
        } else {
            let fast_auth = host.filter(|h| is_simple_authority(h));
            if let Some(auth) = fast_auth
                && is_simple_path_and_query(raw_path.as_bytes())
            {
                let url_len = 7 + auth.len() + raw_path.len();
                let mut metadata =
                    Vec::with_capacity(method_str.len() + 1 + url_len + 1 + header_bytes);
                metadata.extend_from_slice(method_str.as_bytes());
                metadata.push(0);
                metadata.extend_from_slice(b"http://");
                metadata.extend_from_slice(auth);
                metadata.extend_from_slice(raw_path.as_bytes());
                metadata.push(0);
                for header in request.headers.iter() {
                    for &b in header.name.as_bytes() {
                        metadata.push(b.to_ascii_lowercase());
                    }
                    metadata.push(0);
                    metadata.extend_from_slice(header.value);
                    metadata.push(0);
                }
                metadata.into_boxed_slice()
            } else {
                let url = parse_url_slow(raw_path, host, address)?;
                let mut metadata =
                    Vec::with_capacity(method_str.len() + 1 + url.len() + 1 + header_bytes);
                metadata.extend_from_slice(method_str.as_bytes());
                metadata.push(0);
                metadata.extend_from_slice(url.as_bytes());
                metadata.push(0);
                for header in request.headers.iter() {
                    for &b in header.name.as_bytes() {
                        metadata.push(b.to_ascii_lowercase());
                    }
                    metadata.push(0);
                    metadata.extend_from_slice(header.value);
                    metadata.push(0);
                }
                metadata.into_boxed_slice()
            }
        };

        Ok(Some((
            used,
            Self {
                metadata,
                websocket_head: (websocket && method_str == "GET" && !http10 && framing.is_empty())
                    .then(|| data[..used].to_vec()),
                is_connect,
                is_head,
                allows_body,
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
                    loop {
                        let mut trailers = [httparse::EMPTY_HEADER; 100];
                        match parse_chunk(input.available(), *crlf, HEAD_LIMIT, &mut trailers)? {
                            Some((used, 0, _)) => {
                                input.start += used;
                                *self = Self::Done;
                                return Ok(None);
                            }
                            Some((used, size, _)) => {
                                *remaining = size;
                                *crlf = true;
                                input.start += used;
                                break;
                            }
                            None => input.require().await?,
                        }
                    }
                }
                input.data(remaining).await.map(Some)
            }
        }
    }
}

pub(super) fn parse_head<'a>(
    data: &'a [u8],
    limit: usize,
    parse: impl FnOnce(&'a [u8]) -> Result<httparse::Status<usize>, httparse::Error>,
) -> io::Result<Option<usize>> {
    match parse(&data[..data.len().min(limit)]) {
        Ok(httparse::Status::Complete(used)) => Ok(Some(used)),
        Ok(httparse::Status::Partial) if data.len() < limit => Ok(None),
        Ok(httparse::Status::Partial) | Err(httparse::Error::TooManyHeaders) => {
            Err(invalid("HTTP headers are too large"))
        }
        Err(_) => Err(invalid("Invalid HTTP headers")),
    }
}

pub(super) fn parse_chunk<'data, 'headers>(
    data: &'data [u8],
    crlf: bool,
    limit: usize,
    trailers: &'headers mut [httparse::Header<'data>],
) -> io::Result<Option<(usize, u64, &'headers [httparse::Header<'data>])>> {
    let (data, prefix) = if crlf {
        if data.len() < 2 {
            return Ok(None);
        }
        if !data.starts_with(b"\r\n") {
            return Err(invalid("Invalid chunk delimiter"));
        }
        (&data[2..], 2)
    } else {
        (data, 0)
    };
    let data = &data[..data.len().min(limit)];
    match httparse::parse_chunk_size(data) {
        Ok(httparse::Status::Complete((used, 0))) => {
            match httparse::parse_headers(&data[used..], trailers) {
                Ok(httparse::Status::Complete((end, trailers))) => {
                    Ok(Some((prefix + used + end, 0, trailers)))
                }
                Ok(httparse::Status::Partial) if data.len() < limit => Ok(None),
                _ => Err(invalid("Invalid chunk trailers")),
            }
        }
        Ok(httparse::Status::Complete((used, size))) => Ok(Some((prefix + used, size, &[]))),
        Ok(httparse::Status::Partial) if data.len() < limit => Ok(None),
        _ => Err(invalid("Invalid chunk size")),
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn eof() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "unexpected EOF")
}

pub(super) struct ResponseFraming {
    pub(super) close: bool,
    pub(super) body: bool,
    pub(super) chunked: bool,
    pub(super) length: Option<u64>,
}

#[derive(Default)]
pub(super) struct ResponseHeadersMeta {
    pub(super) user_transfer: bool,
    pub(super) explicit_length: Option<u64>,
    pub(super) header_close: bool,
    pub(super) has_date: bool,
}

impl ResponseHeadersMeta {
    pub(super) fn record_header(
        &mut self,
        output: &mut Vec<u8>,
        name: &[u8],
        value: &[u8],
    ) -> io::Result<()> {
        if name.is_empty() || name.len() > 32768 || !name.iter().all(|&b| is_header_name_byte(b)) {
            return Err(invalid("Invalid HTTP response header"));
        }
        if !value.iter().all(|&b| is_header_value_byte(b)) {
            return Err(invalid("Invalid HTTP response header"));
        }
        match name.len() {
            4 if name.eq_ignore_ascii_case(b"date") => {
                self.has_date = true;
            }
            10 if name.eq_ignore_ascii_case(b"connection") => {
                if has_token_bytes(value, b"close") {
                    self.header_close = true;
                }
                return Ok(());
            }
            14 if name.eq_ignore_ascii_case(b"content-length") => {
                parse_content_length_value(value, &mut self.explicit_length)?;
                return Ok(());
            }
            17 if name.eq_ignore_ascii_case(b"transfer-encoding") => {
                self.user_transfer = true;
                return Ok(());
            }
            _ => {}
        }
        for &b in name {
            output.push(b.to_ascii_lowercase());
        }
        output.extend_from_slice(b": ");
        output.extend_from_slice(value);
        output.extend_from_slice(b"\r\n");
        Ok(())
    }
}

thread_local! {
    static DATE_CACHE: std::cell::RefCell<(u64, String)> = const { std::cell::RefCell::new((u64::MAX, String::new())) };
}

fn append_date(output: &mut Vec<u8>) {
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

pub(super) fn write_status_line(output: &mut Vec<u8>, status: StatusCode, http10: bool) {
    output.clear();
    if !http10 && status == StatusCode::OK {
        output.extend_from_slice(b"HTTP/1.1 200 OK\r\n");
        return;
    }
    let version = if http10 { "HTTP/1.0" } else { "HTTP/1.1" };
    let _ = write!(
        output,
        "{version} {} {}\r\n",
        status.as_u16(),
        status.canonical_reason().unwrap_or("")
    );
}

pub(super) fn finish_head(
    output: &mut Vec<u8>,
    status: StatusCode,
    head_only: bool,
    http10: bool,
    close: bool,
    known_length: Option<u64>,
    meta: ResponseHeadersMeta,
) -> ResponseFraming {
    let length_allowed = !matches!(status, StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED);
    let body = length_allowed && !head_only;
    let length = if length_allowed && !(meta.user_transfer && body) {
        meta.explicit_length
            .or(if body { known_length } else { None })
    } else {
        None
    };
    let chunked = body && length.is_none() && !http10;
    let close = close || meta.header_close || (body && length.is_none() && !chunked);
    if !meta.has_date {
        append_date(output);
    }
    if let Some(length) = length {
        let _ = write!(output, "content-length: {length}\r\n");
    } else if chunked {
        output.extend_from_slice(b"transfer-encoding: chunked\r\n");
    }
    if close {
        output.extend_from_slice(b"connection: close\r\n");
    } else if http10 {
        output.extend_from_slice(b"connection: keep-alive\r\n");
    }
    output.extend_from_slice(b"\r\n");
    ResponseFraming {
        close,
        body,
        chunked,
        length,
    }
}

pub(super) fn write_empty_response(
    output: &mut Vec<u8>,
    status: StatusCode,
    head_only: bool,
    http10: bool,
    close: bool,
) -> ResponseFraming {
    write_status_line(output, status, http10);
    finish_head(
        output,
        status,
        head_only,
        http10,
        close,
        Some(0),
        ResponseHeadersMeta::default(),
    )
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
    use super::{RequestHead, is_simple_authority, is_simple_path_and_query, parse_url_slow};

    fn extract_url(metadata: &[u8]) -> &str {
        let mut parts = metadata.split(|&b| b == 0);
        let _method = parts.next().unwrap();
        std::str::from_utf8(parts.next().unwrap()).unwrap()
    }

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
        assert_eq!(extract_url(&request.metadata), "http://localhost/first");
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

    #[test]
    fn fast_url_path_matches_slow_parser() {
        let addr = "127.0.0.1:3000".parse().unwrap();
        let cases = [
            ("127.0.0.1:3000", "/text", true),
            ("localhost:8080", "/users/42?a=1&b=%C3%A9", true),
            ("localhost", "/json", true),
            ("127.0.0.1:80", "/text", false),
            ("LOCALHOST:3000", "/text", false),
            ("[::1]:3000", "/text", false),
            ("127.0.0.1:3000", "/a/../b", false),
            ("127.0.0.1:3000", "/a/./b", false),
            ("127.0.0.1:3000", "/a/%2e/b", false),
            ("127.0.0.1:3000", "/a?x='1'", false),
            ("0x7f000001:3000", "/text", false),
            ("127.0.0.0x1:3000", "/text", false),
            ("127.0.0.1:3000", "/a?b=1#frag", false),
            ("127.0.0.1:3000", "http://example.com/a", false),
        ];
        for (host, path, expect_fast) in cases {
            let is_fast =
                is_simple_authority(host.as_bytes()) && is_simple_path_and_query(path.as_bytes());
            assert_eq!(is_fast, expect_fast, "host={host} path={path}");
            let raw = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n");
            let (_, parsed) = RequestHead::parse(raw.as_bytes(), addr).unwrap().unwrap();
            let slow = parse_url_slow(path, Some(host.as_bytes()), addr).unwrap();
            assert_eq!(extract_url(&parsed.metadata), slow);
        }
    }
}
