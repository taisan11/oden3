use crate::builtins::net::tls::TlsIo;
use http::{StatusCode, Uri, uri::Authority};
use shiguredo_http11::{
    BodyKind, BodyProgress, DecoderLimits, HeaderName, RequestDecoder, Response,
};
use std::{
    io,
    net::SocketAddr,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::net::TcpStream;

const HEAD_LIMIT: usize = 64 * 1024;
const READ_SIZE: usize = 8192;
const CACHED_HEAD_LIMIT: usize = 1024;

pub(crate) enum Stream {
    Tcp(TcpStream),
    Tls(TlsIo),
}

impl Stream {
    pub(crate) async fn write_all(&self, mut data: &[u8]) -> io::Result<()> {
        let Self::Tcp(stream) = self else {
            let Self::Tls(stream) = self else {
                unreachable!()
            };
            return stream.write_all(data).await;
        };
        while !data.is_empty() {
            match stream.try_write(data) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(written) => data = &data[written..],
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    stream.writable().await?
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

pub(crate) struct ReadBuffer {
    stream: Arc<Stream>,
    decoder: RequestDecoder,
    head_bytes: usize,
    cached_head: Option<(Vec<u8>, RequestHead)>,
}

impl ReadBuffer {
    pub(crate) fn new(stream: Arc<Stream>) -> Self {
        Self {
            stream,
            decoder: request_decoder(),
            head_bytes: 0,
            cached_head: None,
        }
    }

    pub(crate) fn with_prefix(stream: Arc<Stream>, prefix: &[u8]) -> io::Result<Self> {
        let mut input = Self::new(stream);
        input.decoder.feed(prefix).map_err(decode_error)?;
        Ok(input)
    }

    fn decode_head(&mut self, address: SocketAddr) -> io::Result<Option<RequestHead>> {
        let scheme = match &*self.stream {
            Stream::Tcp(_) => "http://",
            Stream::Tls(_) => "https://",
        };
        let wire = self.decoder.remaining();
        if self.head_bytes == 0 {
            if let Some((previous, head)) = &self.cached_head
                && wire == previous
            {
                // A whole, identical bodyless request needs no new parsing.
                self.decoder.reset();
                return Ok(Some(head.clone()));
            }
            if wire.len() <= CACHED_HEAD_LIMIT && wire.ends_with(b"\r\n\r\n") {
                let mut candidate = self
                    .cached_head
                    .take()
                    .map_or_else(Vec::new, |(wire, _)| wire);
                candidate.clear();
                candidate.extend_from_slice(wire);
                let head = decode_head_with_scheme(
                    &mut self.decoder,
                    &mut self.head_bytes,
                    address,
                    scheme,
                )?;
                if let Some(head) = &head
                    && head.keep_alive
                    && !head.has_body
                    && !head.is_connect
                    && self.decoder.remaining().is_empty()
                {
                    self.cached_head = Some((candidate, head.clone()));
                }
                return Ok(head);
            }
        }
        decode_head_with_scheme(&mut self.decoder, &mut self.head_bytes, address, scheme)
    }

    fn try_fill(&mut self) -> io::Result<usize> {
        let Stream::Tcp(stream) = &*self.stream else {
            return Err(io::ErrorKind::WouldBlock.into());
        };
        let size = HEAD_LIMIT
            .saturating_sub(self.decoder.remaining().len())
            .min(READ_SIZE);
        if size == 0 {
            return Err(invalid("HTTP decoder buffer is full"));
        }
        let buffer = self.decoder.mut_buf(size).map_err(decode_error)?;
        let result = stream.try_read(buffer);
        self.decoder
            .advance_buf(result.as_ref().copied().unwrap_or(0));
        result
    }

    async fn fill(&mut self) -> io::Result<bool> {
        if let Stream::Tls(stream) = &*self.stream {
            let Some(bytes) = stream.read().await? else {
                return Ok(false);
            };
            self.decoder.feed(&bytes).map_err(decode_error)?;
            return Ok(true);
        }
        loop {
            match self.try_fill() {
                Ok(0) => return Ok(false),
                Ok(_) => return Ok(true),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    let Stream::Tcp(stream) = &*self.stream else {
                        unreachable!()
                    };
                    stream.readable().await?;
                }
                Err(error) => return Err(error),
            }
        }
    }

    pub(crate) async fn watch_tls_read(&mut self) -> io::Result<()> {
        while self.decoder.remaining().len() < HEAD_LIMIT && self.fill().await? {}
        // A close_notify only closes the peer's write side. It can still read the response.
        Ok(())
    }

    pub(crate) fn try_head(
        &mut self,
        address: SocketAddr,
    ) -> io::Result<Option<Option<RequestHead>>> {
        loop {
            if let Some(head) = self.decode_head(address)? {
                return Ok(Some(Some(head)));
            }
            match self.try_fill() {
                Ok(0) => {
                    self.end_of_heads()?;
                    return Ok(Some(None));
                }
                Ok(_) => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(error) => return Err(error),
            }
        }
    }

    pub(crate) async fn head(&mut self, address: SocketAddr) -> io::Result<Option<RequestHead>> {
        loop {
            if let Some(head) = self.decode_head(address)? {
                return Ok(Some(head));
            }
            if !self.fill().await? {
                self.end_of_heads()?;
                return Ok(None);
            }
        }
    }

    fn end_of_heads(&self) -> io::Result<()> {
        if self.head_bytes == 0 && self.decoder.remaining().is_empty() {
            Ok(())
        } else {
            Err(eof())
        }
    }
}

fn request_decoder() -> RequestDecoder {
    RequestDecoder::with_limits(DecoderLimits {
        max_buffer_size: 2 * HEAD_LIMIT,
        max_header_line_size: 2 * HEAD_LIMIT,
        max_start_line_size: HEAD_LIMIT,
        max_body_size: u64::MAX,
        max_chunk_line_size: HEAD_LIMIT,
        ..DecoderLimits::default()
    })
}

#[cfg(test)]
fn decode_head(
    decoder: &mut RequestDecoder,
    head_bytes: &mut usize,
    address: SocketAddr,
) -> io::Result<Option<RequestHead>> {
    decode_head_with_scheme(decoder, head_bytes, address, "http://")
}

fn decode_head_with_scheme(
    decoder: &mut RequestDecoder,
    head_bytes: &mut usize,
    address: SocketAddr,
    scheme: &str,
) -> io::Result<Option<RequestHead>> {
    let data = decoder.remaining();
    let available = data.len();
    let transcode = if data.is_ascii() {
        None
    } else {
        let end = if *head_bytes != 0 && data.starts_with(b"\r\n") {
            Some(2)
        } else {
            memchr::memmem::find(data, b"\r\n\r\n").map(|start| start + 4)
        };
        match end {
            Some(end) if *head_bytes + end <= HEAD_LIMIT => {
                (!data[..end].is_ascii()).then_some(end)
            }
            None if *head_bytes + available < HEAD_LIMIT => return Ok(None),
            _ => return Err(invalid("Request headers are too large")),
        }
    };
    if let Some(end) = transcode {
        // Keep wire header bytes reversible across the decoder's UTF-8 API, without touching the body.
        let data = decoder.take_remaining();
        let mut head = String::with_capacity(end);
        head.extend(data[..end].iter().copied().map(char::from));
        decoder.feed(head.as_bytes()).map_err(decode_error)?;
        decoder.feed(&data[end..]).map_err(decode_error)?;
    }
    let head = decoder.decode_headers().map_err(decode_error)?;
    if transcode.is_some() && head.is_none() {
        return Err(invalid("Incomplete request headers"));
    }
    let remaining = decoder.remaining().len();
    *head_bytes += available - remaining;
    match head {
        Some((head, body)) if *head_bytes <= HEAD_LIMIT => {
            *head_bytes = 0;
            RequestHead::from_decoded(head, body, address, scheme).map(Some)
        }
        None if *head_bytes + remaining < HEAD_LIMIT => Ok(None),
        _ => Err(invalid("Request headers are too large")),
    }
}

#[derive(Clone)]
pub(crate) struct RequestHead {
    pub(crate) metadata: Arc<Vec<u8>>,
    pub(crate) is_connect: bool,
    pub(crate) is_head: bool,
    pub(crate) allows_body: bool,
    pub(crate) has_body: bool,
    pub(crate) expect_continue: bool,
    pub(crate) keep_alive: bool,
    pub(crate) http10: bool,
}

#[inline]
pub(crate) fn is_header_name_byte(b: u8) -> bool {
    matches!(
        b,
        b'!' | b'#'..=b'\'' | b'*' | b'+' | b'-' | b'.' | b'0'..=b'9'
        | b'A'..=b'Z' | b'^'..=b'z' | b'|' | b'~'
    )
}

#[inline]
pub(crate) fn is_header_value_byte(b: u8) -> bool {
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

fn append_header_value(metadata: &mut Vec<u8>, value: &str) {
    if value.is_ascii() {
        metadata.extend_from_slice(value.as_bytes());
    } else {
        metadata.extend(value.chars().map(|ch| ch as u8));
    }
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

#[cfg(test)]
fn parse_url_slow(raw_path: &str, host: Option<&[u8]>, address: SocketAddr) -> io::Result<String> {
    parse_url_with_scheme(raw_path, host, address, "http://")
}

fn parse_url_with_scheme(
    raw_path: &str,
    host: Option<&[u8]>,
    address: SocketAddr,
    scheme: &str,
) -> io::Result<String> {
    let target: Uri = raw_path
        .parse()
        .map_err(|_| invalid("Invalid request target"))?;
    let host_auth = host.and_then(|value| Authority::try_from(value).ok());
    let authority = target.authority().or(host_auth.as_ref());
    let path = target.path_and_query().map_or("/", |path| path.as_str());
    let path = if path == "*" { "/" } else { path };
    let url = match authority {
        Some(authority) if !authority.as_str().contains('@') => {
            format!("{scheme}{authority}{path}")
        }
        Some(_) => return Err(invalid("Invalid authority")),
        None => format!("{scheme}{address}{path}"),
    };
    let url = crate::builtins::url::parse_url(&url, None).ok_or_else(|| invalid("Invalid request URL"))?;
    if url.has_credentials() {
        return Err(invalid("Invalid request URL"));
    }
    Ok(url.href().to_owned())
}

impl RequestHead {
    fn from_decoded(
        request: shiguredo_http11::RequestHead,
        body: BodyKind,
        address: SocketAddr,
        scheme: &str,
    ) -> io::Result<Self> {
        let method_str = request.method();
        let (is_connect, is_head, allows_body) = match method_str {
            "GET" => (false, false, false),
            "HEAD" => (false, true, false),
            "CONNECT" => (true, false, true),
            _ => (false, false, true),
        };
        let http10 = match request.version() {
            "HTTP/1.0" => true,
            "HTTP/1.1" => false,
            _ => return Err(invalid("Unsupported HTTP version")),
        };
        let has_body = matches!(body, BodyKind::ContentLength(1..) | BodyKind::Chunked);

        let mut has_transfer_encoding = false;
        let mut has_expect_continue = false;
        let mut has_conn_close = false;
        let mut has_conn_keep_alive = false;
        let mut host: Option<&[u8]> = None;
        let mut header_bytes = 0usize;

        for (name, value) in request.headers() {
            let name = name.as_bytes();
            if name.len() > 32768 {
                return Err(invalid("Invalid request header name"));
            }
            let value = value.as_bytes();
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
                10 if name.eq_ignore_ascii_case(b"connection") => {
                    if !has_conn_close && has_token_bytes(value, b"close") {
                        has_conn_close = true;
                    }
                    if http10 && !has_conn_keep_alive && has_token_bytes(value, b"keep-alive") {
                        has_conn_keep_alive = true;
                    }
                }
                17 if name.eq_ignore_ascii_case(b"transfer-encoding") => {
                    if has_transfer_encoding
                        || !matches!(body, BodyKind::Chunked)
                        || !value.eq_ignore_ascii_case(b"chunked")
                    {
                        return Err(invalid("Invalid request transfer encoding"));
                    }
                    has_transfer_encoding = true;
                }
                _ => {}
            }
        }

        let expect_continue = !http10 && has_body && has_expect_continue;
        let keep_alive = !has_conn_close && (!http10 || has_conn_keep_alive);
        let raw_path = request.uri();

        let metadata = if is_connect {
            Arc::default()
        } else {
            let fast_auth = host.filter(|h| is_simple_authority(h));
            if let Some(auth) = fast_auth
                && is_simple_path_and_query(raw_path.as_bytes())
            {
                let url_len = scheme.len() + auth.len() + raw_path.len();
                let mut metadata =
                    Vec::with_capacity(method_str.len() + 1 + url_len + 1 + header_bytes);
                metadata.extend_from_slice(method_str.as_bytes());
                metadata.push(0);
                metadata.extend_from_slice(scheme.as_bytes());
                metadata.extend_from_slice(auth);
                metadata.extend_from_slice(raw_path.as_bytes());
                metadata.push(0);
                for (name, value) in request.headers() {
                    for &b in name.as_bytes() {
                        metadata.push(b.to_ascii_lowercase());
                    }
                    metadata.push(0);
                    append_header_value(&mut metadata, value);
                    metadata.push(0);
                }
                Arc::new(metadata)
            } else {
                let url = parse_url_with_scheme(raw_path, host, address, scheme)?;
                let mut metadata =
                    Vec::with_capacity(method_str.len() + 1 + url.len() + 1 + header_bytes);
                metadata.extend_from_slice(method_str.as_bytes());
                metadata.push(0);
                metadata.extend_from_slice(url.as_bytes());
                metadata.push(0);
                for (name, value) in request.headers() {
                    for &b in name.as_bytes() {
                        metadata.push(b.to_ascii_lowercase());
                    }
                    metadata.push(0);
                    append_header_value(&mut metadata, value);
                    metadata.push(0);
                }
                Arc::new(metadata)
            }
        };

        Ok(Self {
            metadata,
            is_connect,
            is_head,
            allows_body,
            has_body,
            expect_continue,
            keep_alive,
            http10,
        })
    }
}

pub(crate) enum BodyReader {
    Active,
    Done,
}

pub(crate) fn trailer_end(data: &[u8]) -> Option<usize> {
    if data.starts_with(b"\r\n") {
        Some(2)
    } else {
        memchr::memmem::find(data, b"\r\n\r\n").map(|offset| offset + 4)
    }
}

fn prepare_chunk_trailers(decoder: &mut RequestDecoder) -> io::Result<bool> {
    let data = decoder.remaining();
    if data.first() != Some(&b'0')
        || !data
            .iter()
            .take_while(|b| b.is_ascii_hexdigit())
            .all(|b| *b == b'0')
    {
        return Ok(true);
    }
    // Keep the terminal chunk together so the wire-byte limit applies to the
    // whole trailer section, not to each line the decoder consumes.
    let limited = &data[..data.len().min(HEAD_LIMIT)];
    let end = memchr::memmem::find(limited, b"\r\n").and_then(|offset| {
        let start = offset + 2;
        trailer_end(&limited[start..]).map(|end| (start, start + end))
    });
    let Some((start, end)) = end else {
        if data.len() >= HEAD_LIMIT {
            return Err(invalid("Request trailers are too large"));
        }
        return Ok(false);
    };
    if !data[start..end].is_ascii() {
        let data = decoder.take_remaining();
        let trailers: String = data[start..end].iter().copied().map(char::from).collect();
        decoder.feed(&data[..start]).map_err(decode_error)?;
        decoder.feed(trailers.as_bytes()).map_err(decode_error)?;
        decoder.feed(&data[end..]).map_err(decode_error)?;
    }
    Ok(true)
}

impl BodyReader {
    pub(crate) fn is_done(&self) -> bool {
        matches!(self, Self::Done)
    }

    pub(crate) async fn read(&mut self, input: &mut ReadBuffer) -> io::Result<Option<Vec<u8>>> {
        loop {
            if self.is_done() {
                return Ok(None);
            }
            if let Some(data) = input.decoder.peek_body().filter(|data| !data.is_empty()) {
                let chunk = data[..data.len().min(READ_SIZE)].to_vec();
                let progress = input
                    .decoder
                    .consume_body(chunk.len())
                    .map_err(decode_error)?;
                if matches!(progress, BodyProgress::Complete { .. }) {
                    *self = Self::Done;
                }
                return Ok(Some(chunk));
            }
            let progress = if prepare_chunk_trailers(&mut input.decoder)? {
                input.decoder.progress().map_err(decode_error)?
            } else {
                BodyProgress::NeedData
            };
            match progress {
                BodyProgress::Advanced => {}
                BodyProgress::Complete { .. } => *self = Self::Done,
                BodyProgress::NeedData => {
                    if !input.fill().await? {
                        return Err(eof());
                    }
                }
            }
        }
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn decode_error(error: shiguredo_http11::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}

fn eof() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "unexpected EOF")
}

pub(crate) struct ResponseFraming {
    pub(crate) close: bool,
    pub(crate) body: bool,
    pub(crate) chunked: bool,
    pub(crate) length: Option<u64>,
}

#[derive(Default)]
pub(crate) struct ResponseHeadersMeta {
    pub(crate) user_transfer: bool,
    pub(crate) explicit_length: Option<u64>,
    pub(crate) header_close: bool,
    pub(crate) has_date: bool,
}

const DATE: HeaderName = HeaderName::from_static(b"date");
const CONTENT_LENGTH: HeaderName = HeaderName::from_static(b"content-length");
const TRANSFER_ENCODING: HeaderName = HeaderName::from_static(b"transfer-encoding");
const CONNECTION: HeaderName = HeaderName::from_static(b"connection");
const CONTENT_TYPE: HeaderName = HeaderName::from_static(b"content-type");

impl ResponseHeadersMeta {
    pub(crate) fn record_header(
        &mut self,
        response: &mut Response,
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
        let name = match name {
            b"content-type" => CONTENT_TYPE,
            b"date" => DATE,
            _ if name.iter().any(u8::is_ascii_uppercase) => {
                HeaderName::new(name.to_ascii_lowercase()).map_err(io::Error::other)?
            }
            _ => HeaderName::new(name).map_err(io::Error::other)?,
        };
        let value = if value.is_ascii() {
            String::from_utf8(value.to_vec()).map_err(io::Error::other)?
        } else {
            value.iter().copied().map(char::from).collect()
        };
        response.add_header(name, value).map_err(io::Error::other)?;
        Ok(())
    }
}

thread_local! {
    static DATE_CACHE: std::cell::RefCell<(u64, String)> = const { std::cell::RefCell::new((u64::MAX, String::new())) };
}

fn response_date() -> String {
    let now = SystemTime::now();
    let second = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    DATE_CACHE.with_borrow_mut(|cache| {
        if cache.0 != second {
            *cache = (second, httpdate::fmt_http_date(now));
        }
        cache.1.clone()
    })
}

pub(crate) fn response(status: StatusCode, http10: bool) -> io::Result<Response> {
    Response::with_version(
        if http10 { "HTTP/1.0" } else { "HTTP/1.1" },
        status.as_u16(),
        status.canonical_reason().unwrap_or(""),
    )
    .map_err(io::Error::other)
}

pub(crate) fn finish_head(
    output: &mut Vec<u8>,
    mut response: Response,
    status: StatusCode,
    head_only: bool,
    http10: bool,
    close: bool,
    known_length: Option<u64>,
    meta: ResponseHeadersMeta,
) -> io::Result<ResponseFraming> {
    let length_allowed = !status.is_informational()
        && !matches!(
            status,
            StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED | StatusCode::RESET_CONTENT
        );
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
        response
            .add_header(DATE, response_date())
            .map_err(io::Error::other)?;
    }
    if let Some(length) = length {
        response
            .add_header(CONTENT_LENGTH, length.to_string())
            .map_err(io::Error::other)?;
    } else if status == StatusCode::RESET_CONTENT {
        response
            .add_header(CONTENT_LENGTH, "0")
            .map_err(io::Error::other)?;
    } else if chunked {
        response
            .add_header(TRANSFER_ENCODING, "chunked")
            .map_err(io::Error::other)?;
    }
    if close {
        response
            .add_header(CONNECTION, "close")
            .map_err(io::Error::other)?;
    } else if http10 {
        response
            .add_header(CONNECTION, "keep-alive")
            .map_err(io::Error::other)?;
    }
    response.set_omit_body(true);
    *output = response.encode_headers().map_err(io::Error::other)?;
    if !output.is_ascii() {
        *output = std::str::from_utf8(output)
            .map_err(io::Error::other)?
            .chars()
            .map(|ch| ch as u8)
            .collect();
    }
    Ok(ResponseFraming {
        close,
        body,
        chunked,
        length,
    })
}

pub(crate) fn write_empty_response(
    output: &mut Vec<u8>,
    status: StatusCode,
    head_only: bool,
    http10: bool,
    close: bool,
) -> io::Result<ResponseFraming> {
    finish_head(
        output,
        response(status, http10)?,
        status,
        head_only,
        http10,
        close,
        Some(0),
        ResponseHeadersMeta::default(),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        BodyReader, ReadBuffer, decode_head, is_simple_authority, is_simple_path_and_query,
        parse_url_slow, request_decoder,
    };
    use std::sync::Arc;
    use tokio::net::{TcpListener, TcpStream};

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
        let mut decoder = request_decoder();
        let mut head_bytes = 0;
        for byte in &first[..first.len() - 1] {
            decoder.feed(std::slice::from_ref(byte)).unwrap();
            assert!(
                decode_head(&mut decoder, &mut head_bytes, addr)
                    .unwrap()
                    .is_none()
            );
        }
        decoder.feed(&first[first.len() - 1..]).unwrap();
        decoder.feed(second).unwrap();
        let request = decode_head(&mut decoder, &mut head_bytes, addr)
            .unwrap()
            .unwrap();
        assert_eq!(extract_url(&request.metadata), "http://localhost/first");
        assert_eq!(decoder.remaining(), second);
        let request = decode_head(&mut decoder, &mut head_bytes, addr)
            .unwrap()
            .unwrap();
        assert_eq!(extract_url(&request.metadata), "http://localhost/second");
    }

    #[test]
    fn enforces_total_head_limit_across_fragmented_lines() {
        let addr = "127.0.0.1:80".parse().unwrap();
        let mut decoder = request_decoder();
        let mut head_bytes = 0;
        decoder
            .feed(b"GET / HTTP/1.1\r\nHost: localhost\r\n")
            .unwrap();
        let header = format!("X-Data: {}\r\n", "a".repeat(super::HEAD_LIMIT / 2));
        decoder.feed(header.as_bytes()).unwrap();
        assert!(
            decode_head(&mut decoder, &mut head_bytes, addr)
                .unwrap()
                .is_none()
        );
        decoder.feed(header.as_bytes()).unwrap();
        decoder.feed(b"\r\n").unwrap();
        assert!(decode_head(&mut decoder, &mut head_bytes, addr).is_err());
    }

    #[test]
    fn preserves_latin1_header_bytes_without_transcoding_the_upload() {
        let addr = "127.0.0.1:80".parse().unwrap();
        let mut decoder = request_decoder();
        let mut head_bytes = 0;
        decoder
            .feed(b"POST / HTTP/1.1\r\nHost: localhost\r\n")
            .unwrap();
        assert!(
            decode_head(&mut decoder, &mut head_bytes, addr)
                .unwrap()
                .is_none()
        );
        decoder.feed(b"X-Data: caf\xe9 #2 caf\xc3\xa9\r\n").unwrap();
        assert!(
            decode_head(&mut decoder, &mut head_bytes, addr)
                .unwrap()
                .is_none()
        );
        decoder.feed(b"Content-Length: 1\r\n\r\n\xff").unwrap();
        let request = decode_head(&mut decoder, &mut head_bytes, addr)
            .unwrap()
            .unwrap();
        assert!(request.has_body);
        assert!(
            request
                .metadata
                .ends_with(b"x-data\0caf\xe9 #2 caf\xc3\xa9\0content-length\x001\0")
        );
        assert_eq!(decoder.peek_body().unwrap(), b"\xff");
    }

    #[tokio::test]
    async fn caches_exact_bodyless_heads_without_consuming_pipelined_bytes() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _client = TcpStream::connect(addr).await.unwrap();
        let (stream, _) = listener.accept().await.unwrap();
        let mut input = ReadBuffer::new(Arc::new(super::Stream::Tcp(stream)));
        let get = b"GET /repeat HTTP/1.1\r\nHost: localhost\r\n\r\n";
        input.decoder.feed(get).unwrap();
        let first = input.decode_head(addr).unwrap().unwrap();
        input.decoder.feed(get).unwrap();
        let repeated = input.decode_head(addr).unwrap().unwrap();
        assert!(Arc::ptr_eq(&first.metadata, &repeated.metadata));
        input.decoder.feed(get).unwrap();
        input
            .decoder
            .feed(b"POST /upload HTTP/1.1\r\nHost: localhost\r\nContent-Length: 1\r\n\r\nx")
            .unwrap();
        let pipelined = input.decode_head(addr).unwrap().unwrap();
        assert_eq!(pipelined.metadata, first.metadata);
        let upload = input.decode_head(addr).unwrap().unwrap();
        assert!(upload.has_body);
        assert_eq!(input.decoder.peek_body(), Some(&b"x"[..]));
    }

    #[tokio::test]
    async fn chunked_body_preserves_next_request_after_trailers() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _client = TcpStream::connect(addr).await.unwrap();
        let (stream, _) = listener.accept().await.unwrap();
        let mut input = ReadBuffer::new(Arc::new(super::Stream::Tcp(stream)));
        input.decoder.feed(
            b"POST /upload HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\nTrailer: X-End\r\n\r\n\
              3;example=yes\r\nabc\r\n0\r\nX-End: done\r\n\r\n\
              GET /next HTTP/1.1\r\nHost: localhost\r\n\r\n",
        ).unwrap();
        assert!(input.head(addr).await.unwrap().unwrap().has_body);
        let mut body = BodyReader::Active;
        assert_eq!(body.read(&mut input).await.unwrap().unwrap(), b"abc");
        assert!(body.read(&mut input).await.unwrap().is_none());
        assert!(body.is_done());
        let next = input.head(addr).await.unwrap().unwrap();
        assert_eq!(extract_url(&next.metadata), "http://localhost/next");
    }

    #[test]
    fn chunk_trailer_limit_counts_all_lines() {
        let mut decoder = request_decoder();
        decoder.feed(b"0\r\n").unwrap();
        let line = format!("X-End: {}\r\n", "a".repeat(super::HEAD_LIMIT / 2));
        decoder.feed(line.as_bytes()).unwrap();
        assert!(!super::prepare_chunk_trailers(&mut decoder).unwrap());
        decoder.feed(line.as_bytes()).unwrap();
        decoder.feed(b"\r\n").unwrap();
        assert!(super::prepare_chunk_trailers(&mut decoder).is_err());
    }

    #[test]
    fn chunk_trailer_preserves_latin1_without_relaxing_declarations() {
        for declaration in [&b"Trailer: X-End\r\n"[..], &b""[..]] {
            let mut decoder = request_decoder();
            decoder
                .feed(b"POST / HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n")
                .unwrap();
            decoder.feed(declaration).unwrap();
            decoder.feed(b"\r\n0\r\nX-End: caf\xe9\r\n").unwrap();
            decoder.decode_headers().unwrap().unwrap();
            assert!(!super::prepare_chunk_trailers(&mut decoder).unwrap());
            decoder.feed(b"\r\n").unwrap();
            assert!(super::prepare_chunk_trailers(&mut decoder).unwrap());
            if declaration.is_empty() {
                assert!(decoder.progress().is_err());
            } else {
                assert!(matches!(
                    decoder.progress(),
                    Ok(shiguredo_http11::BodyProgress::Complete { .. })
                ));
            }
        }
    }

    #[test]
    fn rejects_ambiguous_request_lengths() {
        let addr = "127.0.0.1:80".parse().unwrap();
        for headers in [
            "Content-Length: 2\r\nContent-Length: 3",
            "Content-Length: 2\r\nTransfer-Encoding: chunked",
            "Transfer-Encoding: chunked, chunked",
            "Content-Length: +2",
            "Transfer-Encoding: ,chunked",
            "Transfer-Encoding: ,",
        ] {
            let head = format!("POST / HTTP/1.1\r\nHost: localhost\r\n{headers}\r\n\r\n");
            let mut decoder = request_decoder();
            decoder.feed(head.as_bytes()).unwrap();
            assert!(decode_head(&mut decoder, &mut 0, addr).is_err());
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
            ("LOCALHOST:80", "/a%5Eb?x=%5E", false),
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
            let mut decoder = request_decoder();
            decoder.feed(raw.as_bytes()).unwrap();
            let parsed = decode_head(&mut decoder, &mut 0, addr);
            if path.contains('#') {
                assert!(parsed.is_err());
                continue;
            }
            let parsed = parsed.unwrap().unwrap();
            let slow = parse_url_slow(path, Some(host.as_bytes()), addr).unwrap();
            assert_eq!(extract_url(&parsed.metadata), slow);
        }
        assert_eq!(
            parse_url_slow("/a%5Eb?x=%5E", Some(b"LOCALHOST:80"), addr).unwrap(),
            "http://localhost/a%5Eb?x=%5E"
        );
    }
}
