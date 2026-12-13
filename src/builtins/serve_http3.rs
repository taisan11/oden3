use super::{
    Chunk, Exchange, ExchangeProtocol, RequestUpload, Runtime, SocketFeed, bytes, string,
    throw_error,
};
use http::{
    HeaderMap, Method, Response, StatusCode,
    header::{self, HeaderName, HeaderValue},
    uri::{Authority, PathAndQuery},
};
use shiguredo_http3::{
    Error, ErrorCode, Event, Header, ServerConnection, Settings, VarInt,
    limits::DEFAULT_MAX_RECEIVED_BODY_SIZE, varint,
};
use std::{
    io,
    net::ToSocketAddrs,
    sync::{Arc, Mutex as SyncMutex},
    time::Duration,
};
use tobi_http3::io::ControlStreams;
use tobi_quic::{
    Connection, IoConfig, PeerStream, ReceiveStream, SendStream, Server, ServerTlsConfig,
};
use tokio::{
    sync::{Mutex, mpsc},
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;
use v8::{Local, PinScope, Value};

const CHUNK_SIZE: usize = 16 * 1024;
type Protocol = Arc<SyncMutex<ServerConnection>>;

#[derive(Default)]
pub(super) struct Download {
    buffered: Option<Vec<u8>>,
    chunks: Option<mpsc::Receiver<Chunk>>,
}

fn empty(status: StatusCode) -> Response<Download> {
    let mut response = Response::new(Download::default());
    *response.status_mut() = status;
    response
}

pub(super) fn respond<'s>(
    scope: &mut PinScope<'s, '_>,
    id: u64,
    status: StatusCode,
    pairs: Local<'s, v8::Array>,
    body: Local<'s, Value>,
) -> Option<Local<'s, Value>> {
    let mut response = empty(status);
    for index in 0..pairs.length() {
        let pair = Local::<v8::Array>::try_from(pairs.get_index(scope, index)?).ok()?;
        let name = pair.get_index(scope, 0)?;
        let value = pair.get_index(scope, 1)?;
        let name = HeaderName::from_bytes(string(scope, name)?.as_bytes()).ok()?;
        let value = if let Ok(text) = Local::<v8::String>::try_from(value) {
            let view = v8::ValueView::new(scope, text);
            match view.data() {
                v8::ValueViewData::OneByte(data) => HeaderValue::from_bytes(data),
                v8::ValueViewData::TwoByte(data) => {
                    let data: Vec<_> = data.iter().map(|&unit| unit as u8).collect();
                    HeaderValue::from_bytes(&data)
                }
            }
        } else {
            HeaderValue::from_bytes(&bytes(scope, value)?)
        };
        let Ok(value) = value else {
            return Some(throw_error(scope, "Invalid HTTP response header"));
        };
        response.headers_mut().append(name, value);
    }
    if body.is_uint8_array() || body.is_string() {
        response.body_mut().buffered = Some(bytes(scope, body)?);
    }
    let runtime = scope.get_slot_mut::<Runtime>()?;
    let mut sent = false;
    if let Some(exchange) = runtime.servers.exchanges.get_mut(&id)
        && let ExchangeProtocol::Http3(head) = &mut exchange.protocol
        && let Some(head) = head.take()
    {
        if body.is_true() {
            let (send, recv) = mpsc::channel(1);
            exchange.download = Some(send);
            response.body_mut().chunks = Some(recv);
        }
        sent = head.send(response).is_ok();
    }
    Some(v8::Integer::new(scope, i32::from(sent)).into())
}

pub(super) struct Upload {
    chunks: Mutex<mpsc::Receiver<Chunk>>,
    discard: CancellationToken,
    expect_continue: Option<CancellationToken>,
}

impl Upload {
    pub(super) async fn read(&self) -> io::Result<Option<Vec<u8>>> {
        let mut chunks = self.chunks.lock().await;
        if let Some(expect_continue) = &self.expect_continue
            && !self.discard.is_cancelled()
        {
            expect_continue.cancel();
        }
        tokio::select! {
            biased;
            _ = self.discard.cancelled() => Err(io::Error::other("Request body is closed")),
            chunk = chunks.recv() => chunk.transpose(),
        }
    }

    pub(super) fn discard(&self) {
        self.discard.cancel();
    }
}

pub(super) fn bind(
    address: impl ToSocketAddrs,
    config: Arc<rustls::ServerConfig>,
) -> io::Result<Server> {
    let mut error = io::Error::new(io::ErrorKind::AddrNotAvailable, "No address for HTTP/3");
    let tls = ServerTlsConfig::new(config);
    for address in address.to_socket_addrs()? {
        match Server::builder()
            .with_io(IoConfig::new(address))
            .with_tls(tls.clone())
            .start()
        {
            Ok(server) => return Ok(server),
            Err(cause) => error = io::Error::other(cause),
        }
    }
    Err(error)
}

pub(super) async fn listen(
    mut server: Server,
    stop: CancellationToken,
    feed: SocketFeed,
) -> io::Result<()> {
    let mut connections = JoinSet::new();
    let result = loop {
        tokio::select! {
            biased;
            _ = stop.cancelled() => break Ok(()),
            _ = connections.join_next(), if !connections.is_empty() => {}
            result = server.accept() => match result {
                Ok(quic) => {
                    connections.spawn(connection(quic, stop.clone(), feed.clone()));
                }
                Err(error @ (tobi_quic::Error::Io(_) | tobi_quic::Error::Internal(_))) => break Err(io::Error::other(error)),
                Err(_) => {}
            }
        }
    };
    stop.cancel();
    while connections.join_next().await.is_some() {}
    let shutdown = server
        .shutdown(ErrorCode::NoError.code(), b"", Some(Duration::from_secs(1)))
        .await
        .map_err(io::Error::other);
    result.and(shutdown)
}

async fn connection(quic: Connection, stop: CancellationToken, feed: SocketFeed) {
    // No QPACK blocking: feeding a stream only produces events for that stream.
    let settings = Settings {
        qpack_max_table_capacity: Some(VarInt::new(0).unwrap()),
        qpack_blocked_streams: Some(VarInt::new(0).unwrap()),
        ..Settings::default()
    };
    let mut protocol = ServerConnection::new(settings);
    let setup = async {
        if quic.application_protocol().await.ok().flatten().as_deref() != Some(b"h3") {
            return None;
        }
        let mut streams = ControlStreams::open(&quic).await.ok()?;
        let [control, encoder, decoder] = streams.ids();
        let init = protocol.init_h3_streams(control, encoder, decoder).ok()?;
        streams.send_initial(&init).await.ok()?;
        Some(streams.into_streams())
    };
    let streams = tokio::select! {
        _ = stop.cancelled() => None,
        streams = setup => streams,
    };
    if let Some([mut control, encoder, decoder]) = streams {
        let protocol = Arc::new(SyncMutex::new(protocol));
        let disconnected = CancellationToken::new();
        let mut requests = JoinSet::new();
        let mut critical = JoinSet::new();
        let mut draining = false;
        let mut next_stream_id = 0;
        let control_stopped = control.stopped();
        let encoder_stopped = encoder.stopped();
        let decoder_stopped = decoder.stopped();
        tokio::pin!(control_stopped, encoder_stopped, decoder_stopped);
        let code = loop {
            if draining && requests.is_empty() {
                break ErrorCode::NoError;
            }
            tokio::select! {
                biased;
                _ = stop.cancelled(), if !draining => {
                    draining = true;
                    if !requests.is_empty() {
                        let goaway = protocol.lock().unwrap().send_goaway(VarInt::new(next_stream_id).unwrap());
                        if goaway.is_err() || flush(&protocol, &mut control).await.is_err() {
                            break ErrorCode::ClosedCriticalStream;
                        }
                    }
                }
                _ = quic.closed() => break ErrorCode::NoError,
                _ = &mut control_stopped => break ErrorCode::ClosedCriticalStream,
                _ = &mut encoder_stopped => break ErrorCode::ClosedCriticalStream,
                _ = &mut decoder_stopped => break ErrorCode::ClosedCriticalStream,
                Some(result) = critical.join_next() => {
                    if let Ok(Err(code)) = result {
                        break code;
                    }
                }
                Some(result) = requests.join_next() => {
                    if let Ok(Err(code)) = result {
                        break code;
                    }
                }
                accepted = quic.accept_stream() => match accepted {
                    Ok(PeerStream::Bidirectional(stream)) => {
                        let id = stream.id();
                        let (mut send, mut recv) = stream.split();
                        if draining {
                            let code = ErrorCode::RequestRejected.code();
                            let _ = send.reset_stream(code).await;
                            let _ = recv.stop_sending(code).await;
                        } else {
                            next_stream_id = next_stream_id.max(id + 4);
                            requests.spawn(request(send, recv, protocol.clone(), stop.clone(), disconnected.child_token(), feed.clone()));
                        }
                    }
                    Ok(PeerStream::Receive(recv)) => {
                        critical.spawn(receive_control(protocol.clone(), recv));
                    }
                    Err(_) => break ErrorCode::NoError,
                }
            }
        };
        disconnected.cancel();
        let _ = quic.close_application(code.code(), b"").await;
        requests.shutdown().await;
    } else {
        let _ = quic.close_application(ErrorCode::NoError.code(), b"").await;
    }
}

fn feed_stream(protocol: &Protocol, id: u64, data: &[u8], fin: bool) -> Result<Vec<Event>, Error> {
    let mut protocol = protocol.lock().unwrap();
    protocol.feed_stream(id, data, fin)?;
    protocol.drain_events()
}

async fn receive_control(protocol: Protocol, mut recv: ReceiveStream) -> Result<(), ErrorCode> {
    let id = recv.id();
    loop {
        match recv.receive_vec(CHUNK_SIZE).await {
            Ok(chunk) => {
                feed_stream(&protocol, id, &chunk.data, chunk.fin).map_err(connection_error)?;
                if chunk.fin {
                    return Ok(());
                }
            }
            Err(tobi_quic::Error::Stream(tobi_quic::StreamError::Reset {
                error_code,
                final_size,
                ..
            })) => {
                protocol
                    .lock()
                    .unwrap()
                    .stream_reset(id, error_code, final_size)
                    .map_err(connection_error)?;
                return Ok(());
            }
            Err(_) => return Ok(()),
        }
    }
}

fn connection_error(error: Error) -> ErrorCode {
    match error {
        Error::ConnectionError(code) => code,
        _ => ErrorCode::GeneralProtocolError,
    }
}

enum RequestError {
    Stream(ErrorCode),
    Connection(ErrorCode),
}

impl From<Error> for RequestError {
    fn from(error: Error) -> Self {
        match error {
            Error::ConnectionError(code) => Self::Connection(code),
            Error::StreamError(code)
            | Error::StreamErrorWithId {
                error_code: code, ..
            } => Self::Stream(code),
            _ => Self::Stream(ErrorCode::MessageError),
        }
    }
}

struct RequestFrameLimits {
    header: [u8; 16],
    header_len: usize,
    payload_remaining: u64,
    body_remaining: u64,
    fin: bool,
}

impl Default for RequestFrameLimits {
    fn default() -> Self {
        Self {
            header: [0; 16],
            header_len: 0,
            payload_remaining: 0,
            body_remaining: DEFAULT_MAX_RECEIVED_BODY_SIZE,
            fin: false,
        }
    }
}

impl RequestFrameLimits {
    fn check(&mut self, mut data: &[u8]) -> Result<(), RequestError> {
        while let Some((&byte, rest)) = data.split_first() {
            if self.payload_remaining != 0 {
                let skip = self.payload_remaining.min(data.len() as u64);
                self.payload_remaining -= skip;
                data = &data[skip as usize..];
                continue;
            }

            self.header[self.header_len] = byte;
            self.header_len += 1;
            data = rest;
            let header = &self.header[..self.header_len];
            let Ok((kind, offset)) = varint::decode(header) else {
                continue;
            };
            let Ok((length, _)) = varint::decode(&header[offset..]) else {
                continue;
            };

            let length = length.get();
            let overflow = || RequestError::Stream(ErrorCode::ExcessiveLoad);
            if kind.get() == 0 {
                self.body_remaining = self
                    .body_remaining
                    .checked_sub(length)
                    .ok_or_else(overflow)?;
            } else if length > DEFAULT_MAX_RECEIVED_BODY_SIZE {
                return Err(overflow());
            }
            self.header_len = 0;
            self.payload_remaining = length;
        }
        Ok(())
    }
}

async fn receive_request(
    protocol: &Protocol,
    recv: &mut ReceiveStream,
    limits: &mut RequestFrameLimits,
) -> Result<(Vec<Event>, bool), RequestError> {
    let chunk = recv
        .receive_vec(CHUNK_SIZE)
        .await
        .map_err(|_| RequestError::Stream(ErrorCode::RequestCancelled))?;
    limits.fin = chunk.fin;
    limits.check(&chunk.data)?;
    Ok((
        feed_stream(protocol, recv.id(), &chunk.data, chunk.fin)?,
        chunk.fin,
    ))
}

struct RequestHead {
    headers: HeaderMap,
    method: Method,
    url: String,
    has_body: bool,
}

impl RequestHead {
    fn expects_continue(&self) -> bool {
        self.has_body
            && self.headers.get_all(header::EXPECT).iter().any(|value| {
                value
                    .as_bytes()
                    .split(|&byte| byte == b',')
                    .any(|token| token.trim_ascii().eq_ignore_ascii_case(b"100-continue"))
            })
    }

    fn metadata(&self) -> Box<[u8]> {
        let mut bytes = Vec::new();
        for field in [self.method.as_str(), &self.url] {
            bytes.extend_from_slice(field.as_bytes());
            bytes.push(0);
        }
        for (name, value) in &self.headers {
            if name == header::COOKIE {
                continue;
            }
            bytes.extend_from_slice(name.as_str().as_bytes());
            bytes.push(0);
            bytes.extend_from_slice(value.as_bytes());
            bytes.push(0);
        }
        let cookies = self.headers.get_all(header::COOKIE);
        let mut cookies = cookies.iter();
        if let Some(first) = cookies.next() {
            bytes.extend_from_slice(b"cookie\0");
            bytes.extend_from_slice(first.as_bytes());
            for value in cookies {
                bytes.extend_from_slice(b"; ");
                bytes.extend_from_slice(value.as_bytes());
            }
            bytes.push(0);
        }
        bytes.into_boxed_slice()
    }
}

async fn read_head(
    protocol: &Protocol,
    recv: &mut ReceiveStream,
    limits: &mut RequestFrameLimits,
) -> Result<(RequestHead, Vec<Event>), RequestError> {
    let bad = RequestError::Stream(ErrorCode::MessageError);
    let mut headers = HeaderMap::new();
    let (mut method, mut scheme, mut authority, mut path) = (None, None, None, None);
    loop {
        let (events, fin) = receive_request(protocol, recv, limits).await?;
        let mut events = events.into_iter();
        while let Some(event) = events.next() {
            match event {
                Event::Header { name, value, .. } => match name.as_slice() {
                    b":method" => method = Some(value),
                    b":scheme" => scheme = Some(value),
                    b":authority" => authority = Some(value),
                    b":path" => path = Some(value),
                    _ if !name.starts_with(b":") => {
                        headers.append(
                            HeaderName::from_bytes(&name)
                                .map_err(|_| RequestError::Stream(ErrorCode::MessageError))?,
                            HeaderValue::from_bytes(&value)
                                .map_err(|_| RequestError::Stream(ErrorCode::MessageError))?,
                        );
                    }
                    _ => {}
                },
                Event::HeadersEnd { .. } => {
                    let method = method
                        .and_then(|method| Method::from_bytes(&method).ok())
                        .ok_or(bad)?;
                    let (url, has_body) = if method == Method::CONNECT {
                        (String::new(), false)
                    } else {
                        let authority = authority
                            .as_deref()
                            .or_else(|| headers.get(header::HOST).map(HeaderValue::as_bytes))
                            .and_then(|value| Authority::try_from(value).ok())
                            .filter(|authority| !authority.as_str().contains('@'))
                            .ok_or(RequestError::Stream(ErrorCode::MessageError))?;
                        let path = path
                            .as_deref()
                            .and_then(|value| PathAndQuery::try_from(value).ok())
                            .ok_or(RequestError::Stream(ErrorCode::MessageError))?;
                        if scheme.as_deref() != Some(b"https") {
                            return Err(RequestError::Stream(ErrorCode::MessageError));
                        }
                        let path = if path.as_str() == "*" {
                            "/"
                        } else {
                            path.as_str()
                        };
                        if !path.starts_with('/') {
                            return Err(RequestError::Stream(ErrorCode::MessageError));
                        }
                        let url = url::Url::parse(&format!("https://{authority}{path}"))
                            .map_err(|_| RequestError::Stream(ErrorCode::MessageError))?;
                        let has_body = method != Method::GET && method != Method::HEAD
                            && (!fin || events.as_slice().iter().any(|event| matches!(event, Event::Data { data, .. } if !data.is_empty())));
                        (url.into(), has_body)
                    };
                    return Ok((
                        RequestHead {
                            headers,
                            method,
                            url,
                            has_body,
                        },
                        events.collect(),
                    ));
                }
                _ => {}
            }
        }
        if fin {
            return Err(RequestError::Stream(ErrorCode::RequestIncomplete));
        }
    }
}

async fn upload_body(
    protocol: &Protocol,
    recv: &mut ReceiveStream,
    limits: &mut RequestFrameLimits,
    mut events: Vec<Event>,
    chunks: Option<mpsc::Sender<Chunk>>,
    discard: CancellationToken,
) -> Result<(), RequestError> {
    let receive = async {
        loop {
            for event in events.drain(..) {
                match event {
                    Event::Data { data, .. } if !data.is_empty() => {
                        if let Some(chunks) = &chunks
                            && chunks.send(Ok(data)).await.is_err()
                        {
                            return Ok(());
                        }
                    }
                    Event::StreamEnd { .. } => return Ok(()),
                    _ => {}
                }
            }
            (events, _) = receive_request(protocol, recv, limits).await?;
        }
    };
    tokio::select! {
        _ = discard.cancelled() => Ok(()),
        result = receive => result,
    }
}

async fn request(
    mut send: SendStream,
    mut recv: ReceiveStream,
    protocol: Protocol,
    stop: CancellationToken,
    disconnected: CancellationToken,
    feed: SocketFeed,
) -> Result<(), ErrorCode> {
    let id = send.id();
    let mut guard = None;
    let mut limits = RequestFrameLimits::default();
    let stopped = send.stopped();
    tokio::pin!(stopped);
    let serve = async {
        let (head, events) = tokio::select! {
            biased;
            _ = stop.cancelled() => return Err(RequestError::Stream(ErrorCode::RequestRejected)),
            head = read_head(&protocol, &mut recv, &mut limits) => head?,
        };
        let head_only = head.method == Method::HEAD;
        let connect = head.method == Method::CONNECT;
        let (tx, rx) = mpsc::channel(1);
        let discard = CancellationToken::new();
        let expect_continue = head.expects_continue().then(CancellationToken::new);
        let upload = head.has_body.then(|| {
            RequestUpload::Http3(Arc::new(Upload {
                chunks: Mutex::new(rx),
                discard: discard.clone(),
                expect_continue: expect_continue.clone(),
            }))
        });
        let (exchange, response, close) = Exchange::http3(
            &feed,
            head.metadata(),
            head_only,
            upload,
            disconnected.clone(),
        );
        guard = Some(close);
        let write = async {
            let response = if connect {
                empty(StatusCode::NOT_IMPLEMENTED)
            } else {
                feed.incoming
                    .send(exchange)
                    .await
                    .map_err(|_| RequestError::Stream(ErrorCode::RequestCancelled))?;
                let mut response = response;
                if let Some(expect_continue) = expect_continue {
                    tokio::select! {
                        biased;
                        result = &mut response => result,
                        _ = expect_continue.cancelled() => {
                            let headers = [Header::new(":status", "100").unwrap()];
                            protocol.lock().unwrap().send_response(id, &headers, false)?;
                            flush(&protocol, &mut send).await?;
                            response.await
                        }
                    }
                } else {
                    response.await
                }
                .unwrap_or_else(|_| empty(StatusCode::INTERNAL_SERVER_ERROR))
            };
            write_response(&protocol, &mut send, response, head_only).await
        };
        let upload = upload_body(
            &protocol,
            &mut recv,
            &mut limits,
            events,
            head.has_body.then_some(tx),
            discard,
        );
        tokio::pin!(write, upload);
        tokio::select! {
            result = &mut write => result,
            result = &mut upload => {
                result?;
                write.await
            }
        }
    };
    let sent = tokio::select! {
        result = serve => result.map(|()| false),
        result = &mut stopped => match result {
            Ok(None) => Ok(true),
            _ => Err(RequestError::Stream(ErrorCode::RequestCancelled)),
        },
    };
    let result = match sent {
        Ok(acknowledged) => {
            if !limits.fin {
                let _ = recv.stop_sending(ErrorCode::NoError.code()).await;
            }
            if acknowledged || matches!(stopped.await, Ok(None)) {
                Ok(())
            } else {
                Err(RequestError::Stream(ErrorCode::RequestCancelled))
            }
        }
        Err(error) => Err(error),
    };
    let code = match result {
        Ok(()) => ErrorCode::NoError,
        Err(RequestError::Stream(code)) => {
            disconnected.cancel();
            let _ = send.reset_stream(code.code()).await;
            let _ = recv.stop_sending(code.code()).await;
            code
        }
        Err(RequestError::Connection(code)) => {
            disconnected.cancel();
            return Err(code);
        }
    };
    let mut protocol = protocol.lock().unwrap();
    protocol
        .stream_reset(id, code.code(), 0)
        .map_err(connection_error)?;
    protocol.drain_events().map_err(connection_error)?;
    drop(guard);
    Ok(())
}

async fn flush(protocol: &Protocol, send: &mut SendStream) -> Result<(), RequestError> {
    let id = send.id();
    let (data, fin) = {
        let mut protocol = protocol.lock().unwrap();
        let Some((data, fin)) = protocol.take_stream_data(id) else {
            return Ok(());
        };
        // The codec exposes FIN separately, even when the last bytes are still pending.
        let fin = fin
            || protocol.take_stream_data(id).is_some_and(|(tail, fin)| {
                debug_assert!(tail.is_empty() && fin);
                fin
            });
        (data, fin)
    };
    if fin {
        send.send_all_fin(&data).await
    } else {
        send.send_all(&data).await
    }
    .map_err(|_| RequestError::Stream(ErrorCode::RequestCancelled))
}

async fn write_response(
    protocol: &Protocol,
    send: &mut SendStream,
    mut response: Response<Download>,
    head_only: bool,
) -> Result<(), RequestError> {
    let invalid = |_| RequestError::Stream(ErrorCode::MessageError);
    let status = response.status();
    let no_body = head_only || matches!(status, StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED);
    let mut headers = vec![Header::new(":status", status.as_str()).map_err(invalid)?];
    let connection = response.headers().get_all(header::CONNECTION);
    for (name, value) in response.headers() {
        if matches!(
            name.as_str(),
            "connection" | "keep-alive" | "proxy-connection" | "transfer-encoding" | "upgrade"
        ) || connection
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .any(|token| token.trim().eq_ignore_ascii_case(name.as_str()))
            || status == StatusCode::NO_CONTENT && name == header::CONTENT_LENGTH
        {
            continue;
        }
        headers.push(Header::new(name.as_str(), value.as_bytes()).map_err(invalid)?);
    }
    if !response.headers().contains_key(header::DATE) {
        headers.push(
            Header::new(
                "date",
                httpdate::fmt_http_date(std::time::SystemTime::now()),
            )
            .map_err(invalid)?,
        );
    }
    let id = send.id();
    let buffered = response.body_mut().buffered.take().unwrap_or_default();
    let chunks = response.body_mut().chunks.take();
    {
        let mut protocol = protocol.lock().unwrap();
        protocol.send_response(
            id,
            &headers,
            no_body || (buffered.is_empty() && chunks.is_none()),
        )?;
    }
    if no_body || (buffered.is_empty() && chunks.is_none()) {
        return flush(protocol, send).await;
    }
    if let Some(mut chunks) = chunks {
        flush(protocol, send).await?;
        while let Some(chunk) = chunks.recv().await {
            let chunk = chunk.map_err(|_| RequestError::Stream(ErrorCode::InternalError))?;
            send_body(protocol, send, &chunk).await?;
        }
        protocol.lock().unwrap().send_body(id, &[], true)?;
        return flush(protocol, send).await;
    }
    let mut chunks = buffered.chunks(CHUNK_SIZE).peekable();
    while let Some(chunk) = chunks.next() {
        protocol
            .lock()
            .unwrap()
            .send_body(id, chunk, chunks.peek().is_none())?;
        flush(protocol, send).await?;
    }
    Ok(())
}

async fn send_body(
    protocol: &Protocol,
    send: &mut SendStream,
    data: &[u8],
) -> Result<(), RequestError> {
    for chunk in data.chunks(CHUNK_SIZE) {
        protocol
            .lock()
            .unwrap()
            .send_body(send.id(), chunk, false)?;
        flush(protocol, send).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_frame_limits_account_for_lengths_before_payloads() {
        let mut limits = RequestFrameLimits {
            body_remaining: 3,
            ..RequestFrameLimits::default()
        };
        limits
            .check(&[1, 1, 0])
            .unwrap_or_else(|_| panic!("HEADERS do not consume the body budget"));
        assert!(limits.check(&[0, 2, 1]).is_ok());
        assert!(limits.check(&[2, 0]).is_ok());
        assert!(limits.check(&[0x40]).is_ok());
        assert!(matches!(
            limits.check(&[2]),
            Err(RequestError::Stream(ErrorCode::ExcessiveLoad))
        ));
    }
}
