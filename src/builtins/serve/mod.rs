pub(super) mod http1;

use super::{
    http2::{self, BodyChunk},
    net::{
        Transport,
        socket::{self, TcpTransport},
        tls::{self, Handshake},
    },
};
use crate::{
    Runtime,
    host::{byte_array, bytes, string},
    js_string, throw_error,
};
use http::{HeaderMap, HeaderName, HeaderValue, Method, Response, StatusCode};
use http1::{BodyReader, ReadBuffer, RequestHead, ResponseFraming, ResponseHeadersMeta, Stream};
use http2::Incoming;
use shiguredo_http11::{Response as Http1Response, encode_chunk};
use std::{
    collections::{HashMap, VecDeque},
    io,
    net::{SocketAddr, TcpListener},
    sync::{Arc, Mutex as SyncMutex},
};
use tokio::{
    sync::{Mutex, mpsc, oneshot},
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;
use v8::{Global, Local, PinScope, Value};

type Settled<'s> = Option<Result<Local<'s, Value>, Local<'s, Value>>>;
type Chunk = io::Result<Vec<u8>>;
const REQUEST_BATCH_SIZE: usize = 64;
const CHANNEL_CAPACITY: usize = 128;
const MAX_SAFE_ID: u64 = (1u64 << 53) - 1;

#[derive(Default)]
pub struct Servers {
    listeners: HashMap<u64, Listener>,
    exchanges: HashMap<u64, Exchange>,
    next: u64,
    write_buf: Vec<u8>,
}

impl Servers {
    fn next_id(&mut self) -> u64 {
        loop {
            let id = self.next;
            self.next = if id == MAX_SAFE_ID { 0 } else { id + 1 };
            if !self.listeners.contains_key(&id) && !self.exchanges.contains_key(&id) {
                return id;
            }
        }
    }
}

fn id_value<'s>(scope: &mut PinScope<'s, '_>, id: u64) -> Local<'s, Value> {
    if id <= u32::MAX as u64 {
        v8::Integer::new_from_unsigned(scope, id as u32).into()
    } else {
        v8::Number::new(scope, id as f64).into()
    }
}

fn parse_id(scope: &mut PinScope<'_, '_>, value: Local<Value>) -> Option<u64> {
    let n = value.number_value(scope)?;
    if !n.is_finite() || n < 0.0 || n > MAX_SAFE_ID as f64 || n.fract() != 0.0 {
        return None;
    }
    Some(n as u64)
}

struct Listener {
    stop: CancellationToken,
    events: Arc<Mutex<SocketEvents>>,
}

#[derive(Clone)]
struct SocketFeed {
    incoming: mpsc::Sender<Exchange>,
    closed: mpsc::UnboundedSender<u64>,
}

struct SocketEvents {
    incoming: mpsc::Receiver<Exchange>,
    closed: mpsc::UnboundedReceiver<u64>,
}

#[derive(Default)]
struct EventBatch {
    incoming: Vec<Exchange>,
    closed: Vec<u64>,
}

impl SocketEvents {
    fn drain(&mut self, batch: &mut EventBatch) {
        while batch.closed.len() < REQUEST_BATCH_SIZE {
            let Ok(id) = self.closed.try_recv() else {
                break;
            };
            batch.closed.push(id);
        }
        while batch.incoming.len() < REQUEST_BATCH_SIZE {
            let Ok(exchange) = self.incoming.try_recv() else {
                break;
            };
            batch.incoming.push(exchange);
        }
    }

    fn try_recv(&mut self) -> Option<EventBatch> {
        let mut batch = EventBatch::default();
        self.drain(&mut batch);
        (!batch.incoming.is_empty() || !batch.closed.is_empty()).then_some(batch)
    }

    async fn recv(&mut self) -> EventBatch {
        let mut batch = EventBatch::default();
        tokio::select! {
            biased;
            Some(id) = self.closed.recv() => batch.closed.push(id),
            Some(exchange) = self.incoming.recv() => batch.incoming.push(exchange),
            else => return batch,
        }
        if self.incoming.is_empty() && self.closed.is_empty() {
            tokio::task::yield_now().await;
        }
        self.drain(&mut batch);
        batch
    }
}

enum ResponseAction {
    H2(Response<Download>),
    Written {
        close: bool,
    },
    Flush {
        bytes: Vec<u8>,
        close: bool,
    },
    Stream {
        head: Vec<u8>,
        chunks: mpsc::Receiver<Chunk>,
        framing: ResponseFraming,
    },
    Error,
}

struct Exchange {
    metadata: Option<Arc<Vec<u8>>>,
    is_head: bool,
    http10: bool,
    keep_alive: bool,
    unconsumed: bool,
    stream: Option<Arc<Stream>>,
    stop: CancellationToken,
    upload: Option<ExchangeUpload>,
    head: Option<oneshot::Sender<ResponseAction>>,
    download: Option<mpsc::Sender<Chunk>>,
    closed: Arc<SyncMutex<CloseState>>,
    disconnected: CancellationToken,
}

#[derive(Clone)]
enum ExchangeUpload {
    Http1(Arc<Upload>),
    Http2(Arc<H2Upload>),
}

impl ExchangeUpload {
    async fn read(&self) -> io::Result<Option<Vec<u8>>> {
        match self {
            Self::Http1(upload) => upload.read().await,
            Self::Http2(upload) => upload.read().await,
        }
    }

    fn is_complete(&self) -> bool {
        match self {
            Self::Http1(upload) => upload.is_complete(),
            Self::Http2(_) => true,
        }
    }

    fn discard(&self) {
        match self {
            Self::Http1(upload) => upload.discard(),
            Self::Http2(upload) => upload.discard(),
        }
    }
}

enum CloseState {
    Pending,
    Registered(u64),
    Closed,
}

struct CloseGuard {
    state: Arc<SyncMutex<CloseState>>,
    closed: mpsc::UnboundedSender<u64>,
}

impl Drop for CloseGuard {
    fn drop(&mut self) {
        let state = std::mem::replace(&mut *self.state.lock().unwrap(), CloseState::Closed);
        if let CloseState::Registered(id) = state {
            let _ = self.closed.send(id);
        }
    }
}

struct Upload {
    body: Mutex<UploadBody>,
    input: Option<Arc<Mutex<ReadBuffer>>>,
    expect: Mutex<Option<Arc<Stream>>>,
    discard: CancellationToken,
    disconnected: CancellationToken,
    tls_body_complete: Option<CancellationToken>,
}

struct UploadBody {
    decoder: BodyReader,
    buffered: VecDeque<Vec<u8>>,
    error: Option<String>,
}

impl Upload {
    async fn frame(&self, body: &mut UploadBody) -> io::Result<Option<Vec<u8>>> {
        if body.decoder.is_done() {
            return Ok(None);
        }
        let mut input = self.input.as_ref().unwrap().lock().await;
        match tokio::select! {
            biased;
            _ = self.discard.cancelled() => return Ok(None),
            chunk = body.decoder.read(&mut input) => chunk,
        } {
            Ok(chunk) => {
                if body.decoder.is_done()
                    && let Some(complete) = &self.tls_body_complete
                {
                    complete.cancel();
                }
                Ok(chunk)
            }
            Err(error) => {
                body.error = Some(error.to_string());
                self.disconnected.cancel();
                Err(error)
            }
        }
    }

    async fn read(&self) -> io::Result<Option<Vec<u8>>> {
        let mut body = self.body.lock().await;
        if let Some(error) = &body.error {
            return Err(io::Error::other(error.clone()));
        }
        if self.discard.is_cancelled() || self.disconnected.is_cancelled() {
            return Err(io::Error::other("Request body is closed"));
        }
        {
            let mut expect = self.expect.lock().await;
            if let Some(stream) = expect.take() {
                let head = http1::response(StatusCode::CONTINUE, false)?
                    .encode_headers()
                    .map_err(io::Error::other)?;
                stream.write_all(&head).await?;
            }
        }
        match body.buffered.pop_front() {
            Some(chunk) => Ok(Some(chunk)),
            None => self.frame(&mut body).await,
        }
    }

    async fn complete_at_eof(&self) {
        let mut body = self.body.lock().await;
        while let Ok(Some(chunk)) = self.frame(&mut body).await {
            body.buffered.push_back(chunk);
        }
    }

    fn is_complete(&self) -> bool {
        self.body
            .try_lock()
            .is_ok_and(|body| body.decoder.is_done() && body.error.is_none())
    }

    fn discard(&self) {
        self.discard.cancel();
        if let Ok(mut body) = self.body.try_lock() {
            body.buffered.clear();
        }
    }
}

async fn write_empty(
    stream: &Stream,
    output: &mut Vec<u8>,
    status: StatusCode,
    head_only: bool,
    http10: bool,
    close: bool,
) -> io::Result<bool> {
    let framing = http1::write_empty_response(output, status, head_only, http10, close)?;
    stream.write_all(output).await?;
    Ok(framing.close)
}

async fn write_stream(
    stream: &Stream,
    output: &mut Vec<u8>,
    head: Vec<u8>,
    mut chunks: mpsc::Receiver<Chunk>,
    framing: ResponseFraming,
) -> io::Result<bool> {
    stream.write_all(&head).await?;
    if !framing.body {
        return Ok(framing.close);
    }
    let mut remaining = framing.length;
    while remaining != Some(0) {
        let Some(chunk) = chunks.recv().await else {
            break;
        };
        let chunk = chunk?;
        if chunk.is_empty() {
            continue;
        }
        if let Some(bytes) = &mut remaining {
            *bytes = bytes
                .checked_sub(chunk.len() as u64)
                .ok_or_else(|| io::Error::other("Response exceeds content-length"))?;
        }
        if framing.chunked {
            *output = encode_chunk(&chunk);
            stream.write_all(output).await?;
        } else {
            stream.write_all(&chunk).await?;
        }
    }
    if remaining.is_some_and(|bytes| bytes != 0) {
        return Err(io::Error::other("Response did not reach content-length"));
    }
    if framing.chunked {
        stream.write_all(&encode_chunk(&[])).await?;
    }
    Ok(framing.close)
}

enum ConnectionInput {
    Direct(ReadBuffer),
    Shared(Arc<Mutex<ReadBuffer>>),
}

impl ConnectionInput {
    fn try_head(&mut self, address: SocketAddr) -> io::Result<Option<Option<RequestHead>>> {
        match self {
            Self::Direct(buf) => buf.try_head(address),
            Self::Shared(_) => Ok(None),
        }
    }

    async fn head(&mut self, address: SocketAddr) -> io::Result<Option<RequestHead>> {
        match self {
            Self::Direct(buf) => buf.head(address).await,
            Self::Shared(buf) => buf.lock().await.head(address).await,
        }
    }

    async fn watch_tls_read(&mut self) -> io::Result<()> {
        match self {
            Self::Direct(buf) => buf.watch_tls_read().await,
            Self::Shared(buf) => buf.lock().await.watch_tls_read().await,
        }
    }
}

async fn serve_http1(
    stream: Arc<Stream>,
    prefix: Vec<u8>,
    address: SocketAddr,
    stop: &CancellationToken,
    feed: &SocketFeed,
    disconnected: &CancellationToken,
    read_eof: &CancellationToken,
) -> io::Result<()> {
    let tls = matches!(&*stream, Stream::Tls(_));
    let mut input = ConnectionInput::Direct(ReadBuffer::with_prefix(stream.clone(), &prefix)?);
    let mut output = Vec::new();
    loop {
        if stop.is_cancelled() {
            return Ok(());
        }
        let request = match input.try_head(address) {
            Ok(Some(head)) => Ok(Ok(head)),
            Ok(None) => tokio::select! {
                biased;
                _ = stop.cancelled() => return Ok(()),
                result = tokio::time::timeout(std::time::Duration::from_secs(30), input.head(address)) => result,
            },
            Err(error) => Ok(Err(error)),
        };
        let RequestHead {
            metadata,
            is_connect,
            is_head,
            allows_body,
            has_body,
            expect_continue,
            keep_alive,
            http10,
        } = match request {
            Ok(Ok(Some(request))) => request,
            Ok(Ok(None)) => return Ok(()),
            Ok(Err(error))
                if matches!(
                    error.kind(),
                    io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
                ) =>
            {
                write_empty(
                    &stream,
                    &mut output,
                    StatusCode::BAD_REQUEST,
                    false,
                    false,
                    true,
                )
                .await?;
                return Ok(());
            }
            Ok(Err(error)) => return Err(error),
            Err(_) => return Ok(()),
        };
        if is_connect {
            write_empty(
                &stream,
                &mut output,
                StatusCode::NOT_IMPLEMENTED,
                false,
                http10,
                true,
            )
            .await?;
            return Ok(());
        }
        let upload = (allows_body && has_body).then(|| {
            let shared = match std::mem::replace(
                &mut input,
                ConnectionInput::Direct(ReadBuffer::new(stream.clone())),
            ) {
                ConnectionInput::Direct(buf) => Arc::new(Mutex::new(buf)),
                ConnectionInput::Shared(buf) => buf,
            };
            input = ConnectionInput::Shared(shared.clone());
            Arc::new(Upload {
                body: Mutex::new(UploadBody {
                    decoder: BodyReader::Active,
                    buffered: VecDeque::new(),
                    error: None,
                }),
                input: Some(shared),
                expect: Mutex::new(expect_continue.then(|| stream.clone())),
                discard: CancellationToken::new(),
                disconnected: disconnected.clone(),
                tls_body_complete: tls.then(CancellationToken::new),
            })
        });
        let (head, response) = oneshot::channel();
        let closed = Arc::new(SyncMutex::new(CloseState::Pending));
        let guard = CloseGuard {
            state: closed.clone(),
            closed: feed.closed.clone(),
        };
        let exchange = Exchange {
            metadata: Some(metadata),
            is_head,
            http10,
            keep_alive,
            unconsumed: has_body && upload.is_none(),
            stream: Some(stream.clone()),
            stop: stop.clone(),
            upload: upload.clone().map(ExchangeUpload::Http1),
            head: Some(head),
            download: None,
            closed,
            disconnected: disconnected.clone(),
        };
        let serve = async {
            if feed.incoming.send(exchange).await.is_err() {
                return Ok(true);
            }
            let action = match response.await {
                Ok(action) => action,
                Err(_) => {
                    if let Some(upload) = &upload {
                        upload.expect.lock().await.take();
                    }
                    let unconsumed =
                        has_body && !upload.as_ref().is_some_and(|upload| upload.is_complete());
                    return write_empty(
                        &stream,
                        &mut output,
                        StatusCode::INTERNAL_SERVER_ERROR,
                        is_head,
                        http10,
                        !keep_alive || stop.is_cancelled() || unconsumed,
                    )
                    .await;
                }
            };
            if let Some(upload) = &upload {
                upload.expect.lock().await.take();
            }
            match action {
                ResponseAction::Written { close } => Ok(close),
                ResponseAction::Flush { bytes, close } => {
                    stream.write_all(&bytes).await?;
                    Ok(close)
                }
                ResponseAction::Stream {
                    head,
                    chunks,
                    framing,
                } => write_stream(&stream, &mut output, head, chunks, framing).await,
                ResponseAction::Error | ResponseAction::H2(_) => {
                    Err(io::Error::other("Response failed"))
                }
            }
        };
        let result = if tls {
            let watch = async {
                if let Some(complete) = upload
                    .as_ref()
                    .and_then(|upload| upload.tls_body_complete.as_ref())
                {
                    complete.cancelled().await;
                }
                input.watch_tls_read().await?;
                std::future::pending::<io::Result<bool>>().await
            };
            tokio::select! {
                biased;
                _ = disconnected.cancelled() => Err(io::Error::new(io::ErrorKind::ConnectionAborted, "Request disconnected")),
                result = serve => result,
                result = watch => result,
            }
        } else if let Some(upload) = &upload {
            let watch_upload = async {
                read_eof.cancelled().await;
                upload.complete_at_eof().await;
                std::future::pending::<io::Result<bool>>().await
            };
            tokio::select! { result = serve => result, result = watch_upload => result }
        } else {
            serve.await
        };
        let unconsumed = has_body && !upload.as_ref().is_some_and(|upload| upload.is_complete());
        if result.is_err() {
            disconnected.cancel();
        }
        if let Some(upload) = upload {
            upload.discard();
        }
        drop(guard);
        if result? || unconsumed {
            return Ok(());
        }
        if output.capacity() > 64 * 1024 {
            output = Vec::new();
        }
    }
}

#[derive(Default)]
struct Download {
    buffered: Option<Vec<u8>>,
    chunks: Option<mpsc::Receiver<Chunk>>,
}

fn empty(status: StatusCode) -> Response<Download> {
    Response::builder()
        .status(status)
        .body(Download::default())
        .unwrap()
}

struct H2Upload {
    incoming: Mutex<mpsc::UnboundedReceiver<BodyChunk>>,
    discard: CancellationToken,
    disconnected: CancellationToken,
}

impl H2Upload {
    fn discard(&self) {
        self.discard.cancel();
        if let Ok(mut incoming) = self.incoming.try_lock() {
            Self::drain(&mut incoming);
        }
    }

    fn drain(incoming: &mut mpsc::UnboundedReceiver<BodyChunk>) {
        incoming.close();
        while incoming.try_recv().is_ok() {}
    }

    async fn read(&self) -> io::Result<Option<Vec<u8>>> {
        let mut incoming = self.incoming.lock().await;
        tokio::select! {
            biased;
            _ = self.discard.cancelled() => {
                Self::drain(&mut incoming);
                Err(io::Error::other("Request body is closed"))
            }
            _ = self.disconnected.cancelled() => Err(io::Error::other("HTTP/2 stream was reset")),
            chunk = incoming.recv() => Ok(chunk.map(|mut chunk| std::mem::take(&mut chunk.bytes))),
        }
    }
}

struct H2Exchange {
    upload: Option<mpsc::UnboundedSender<BodyChunk>>,
    discard: CancellationToken,
    disconnected: CancellationToken,
}

async fn serve_h2_response(
    session: &http2::Session,
    id: shiguredo_http2::StreamId,
    response: Response<Download>,
    head_only: bool,
) -> io::Result<()> {
    let (parts, mut body) = response.into_parts();
    let field = |key: &[u8], value: &[u8]| {
        shiguredo_http2::HeaderField::new(key, value).map_err(io::Error::other)
    };
    let mut headers = vec![field(b":status", parts.status.as_str().as_bytes())?];
    for (name, value) in &parts.headers {
        if !matches!(
            name.as_str(),
            "connection" | "keep-alive" | "proxy-connection" | "transfer-encoding" | "upgrade"
        ) {
            headers.push(field(name.as_str().as_bytes(), value.as_bytes())?);
        }
    }
    let end = head_only
        || matches!(parts.status.as_u16(), 204 | 304)
        || body.chunks.is_none() && body.buffered.as_ref().is_none_or(Vec::is_empty);
    session.respond(id, headers, end).await?;
    if end {
        return Ok(());
    }
    if let Some(mut chunks) = body.chunks.take() {
        while let Some(chunk) = chunks.recv().await {
            session.data(id, chunk?, false).await?;
        }
        session.data(id, Vec::new(), true).await
    } else {
        session
            .data(id, body.buffered.take().unwrap_or_default(), true)
            .await
    }
}

fn h2_request(
    fields: http2::Headers,
    address: SocketAddr,
    secure: bool,
) -> Option<(Method, String, HeaderMap)> {
    let mut method = None;
    let mut authority = None;
    let mut path = None;
    let mut headers = HeaderMap::new();
    for header in &fields {
        match header.name() {
            b":method" => method = Method::from_bytes(header.value()).ok(),
            b":authority" => authority = std::str::from_utf8(header.value()).ok(),
            b":path" => path = std::str::from_utf8(header.value()).ok(),
            key if !key.starts_with(b":") => {
                headers.append(
                    HeaderName::from_bytes(key).ok()?,
                    HeaderValue::from_bytes(header.value()).ok()?,
                );
            }
            _ => {}
        }
    }
    let method = method?;
    let path = path?;
    let path = if path == "*" { "/" } else { path };
    let fallback = address.to_string();
    let authority = authority
        .or_else(|| headers.get("host")?.to_str().ok())
        .unwrap_or(&fallback);
    let authority: http::uri::Authority = authority.parse().ok()?;
    if authority.as_str().contains('@') {
        return None;
    }
    let scheme = if secure { "https" } else { "http" };
    let url = url::Url::parse(&format!("{scheme}://{authority}{path}")).ok()?;
    Some((method, url.into(), headers))
}

async fn serve_http2(
    transport: Transport,
    address: SocketAddr,
    stop: CancellationToken,
    feed: SocketFeed,
    prefix: Vec<u8>,
    secure: bool,
) -> io::Result<()> {
    use shiguredo_http2::ErrorCode;

    let (driver, session, mut events) = http2::Driver::new(transport, true);
    let mut driver = tokio::spawn(driver.run(stop.clone(), prefix));
    let mut responses = JoinSet::new();
    let mut active = HashMap::<u32, H2Exchange>::new();
    let result = loop {
        let event = tokio::select! {
            event = events.recv() => {
                let Some(event) = event else {
                    break (&mut driver).await.unwrap_or_else(|error| Err(io::Error::other(error)));
                };
                event
            }
            _ = responses.join_next(), if !responses.is_empty() => continue,
        };
        match event {
            Incoming::Headers(id, fields, end) => {
                let Some((method, url, headers)) = h2_request(fields, address, secure) else {
                    session.reset(id, ErrorCode::ProtocolError).await;
                    continue;
                };
                let discard = CancellationToken::new();
                let disconnected = CancellationToken::new();
                let (send, recv) = mpsc::unbounded_channel();
                let has_body = !end && !matches!(method, Method::GET | Method::HEAD);
                let upload = has_body.then(|| {
                    Arc::new(H2Upload {
                        incoming: Mutex::new(recv),
                        discard: discard.clone(),
                        disconnected: disconnected.clone(),
                    })
                });
                active.insert(
                    id.as_u32(),
                    H2Exchange {
                        upload: has_body.then_some(send),
                        discard: discard.clone(),
                        disconnected: disconnected.clone(),
                    },
                );
                let (head, response) = oneshot::channel();
                let closed = Arc::new(SyncMutex::new(CloseState::Pending));
                let guard = CloseGuard {
                    state: closed.clone(),
                    closed: feed.closed.clone(),
                };
                let head_only = method == Method::HEAD;
                let mut metadata = Vec::new();
                metadata.extend_from_slice(method.as_str().as_bytes());
                metadata.push(0);
                metadata.extend_from_slice(url.as_bytes());
                metadata.push(0);
                for (name, value) in &headers {
                    metadata.extend_from_slice(name.as_str().as_bytes());
                    metadata.push(0);
                    metadata.extend_from_slice(value.as_bytes());
                    metadata.push(0);
                }
                let exchange = Exchange {
                    metadata: Some(Arc::new(metadata)),
                    is_head: head_only,
                    http10: false,
                    keep_alive: true,
                    unconsumed: false,
                    stream: None,
                    stop: stop.clone(),
                    upload: upload.clone().map(ExchangeUpload::Http2),
                    head: Some(head),
                    download: None,
                    closed,
                    disconnected: disconnected.clone(),
                };
                let feed = feed.clone();
                let session = session.clone();
                responses.spawn(async move {
                    let _guard = guard;
                    let respond = async {
                        feed.incoming
                            .send(exchange)
                            .await
                            .map_err(io::Error::other)?;
                        let response = match response.await {
                            Ok(ResponseAction::H2(response)) => response,
                            Err(_) => empty(StatusCode::INTERNAL_SERVER_ERROR),
                            _ => return Err(io::Error::other("Invalid HTTP/2 response action")),
                        };
                        serve_h2_response(&session, id, response, head_only).await
                    };
                    tokio::select! {
                        biased;
                        _ = disconnected.cancelled() => {}
                        result = respond => {
                            if result.is_err() {
                                disconnected.cancel();
                                session.reset(id, ErrorCode::InternalError).await;
                            }
                        }
                    }
                    if let Some(upload) = upload {
                        upload.discard();
                    }
                });
            }
            Incoming::Data(id, data, end) => {
                if let Some(stream) = active.get_mut(&id.as_u32()) {
                    if !data.bytes.is_empty()
                        && !stream.discard.is_cancelled()
                        && let Some(upload) = &stream.upload
                    {
                        let _ = upload.send(data);
                    }
                    if end || stream.discard.is_cancelled() {
                        stream.upload = None;
                    }
                }
            }
            Incoming::Trailers(id, _) => {
                if let Some(stream) = active.get_mut(&id.as_u32()) {
                    stream.upload = None;
                }
            }
            Incoming::Reset(id, _) => {
                if let Some(stream) = active.remove(&id.as_u32()) {
                    stream.disconnected.cancel();
                }
            }
            Incoming::Closed(id) => {
                active.remove(&id.as_u32());
            }
            Incoming::Goaway(..) => {}
        }
    };
    for (_, stream) in active {
        stream.disconnected.cancel();
    }
    while responses.join_next().await.is_some() {}
    result
}

async fn serve_connection(
    stream: tokio::net::TcpStream,
    address: SocketAddr,
    stop: CancellationToken,
    feed: SocketFeed,
    tls: Option<Arc<rustls::ServerConfig>>,
) -> io::Result<()> {
    if let Some(config) = tls {
        stream.set_nodelay(true)?;
        let handshake = Handshake::Server(config);
        let (io, peer) = tokio::select! {
            _ = stop.cancelled() => return Ok(()),
            result = tokio::time::timeout(std::time::Duration::from_secs(30),
                handshake.run(TcpTransport::new(stream), Vec::new())) => result??,
        };
        if peer.alpn.as_deref() == Some(b"h2") {
            return serve_http2(
                Transport::Tls(Box::new(io)),
                address,
                stop,
                feed,
                Vec::new(),
                true,
            )
            .await;
        }
        let disconnected = CancellationToken::new();
        let stream = Arc::new(Stream::Tls(io));
        let result = serve_http1(
            stream.clone(),
            Vec::new(),
            address,
            &stop,
            &feed,
            &disconnected,
            &CancellationToken::new(),
        )
        .await;
        disconnected.cancel();
        if result.is_ok()
            && let Stream::Tls(io) = &*stream
        {
            return io.shutdown().await;
        }
        return result;
    }
    let (transport, peer) = TcpTransport::with_peer_monitor(stream)?;
    let stream = transport.into_stream();
    let preface = shiguredo_http2::CONNECTION_PREFACE;
    let mut prefix = Vec::with_capacity(8192);
    let is_h2 = tokio::select! {
        _ = stop.cancelled() => return Ok(()),
        result = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            while prefix.len() < preface.len() {
                match stream.try_read_buf(&mut prefix) {
                    Ok(0) => return Ok::<_, io::Error>(false),
                    Ok(_) if !preface.starts_with(&prefix[..prefix.len().min(preface.len())]) => return Ok(false),
                    Ok(_) => {}
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => stream.readable().await?,
                    Err(error) => return Err(error),
                }
            }
            Ok(true)
        }) => result??,
    };
    if is_h2 {
        drop(peer);
        return serve_http2(
            Transport::tcp(TcpTransport::new(stream)),
            address,
            stop,
            feed,
            prefix,
            false,
        )
        .await;
    }
    let stream = Arc::new(Stream::Tcp(stream));
    let disconnected = CancellationToken::new();
    let read_eof = CancellationToken::new();
    let serve = serve_http1(
        stream,
        prefix,
        address,
        &stop,
        &feed,
        &disconnected,
        &read_eof,
    );
    let watch = async {
        if peer.wait_for_error(read_eof.clone()).await.is_err() {
            std::future::pending::<()>().await;
        }
        disconnected.cancel();
    };
    tokio::select! {
        biased;
        _ = disconnected.cancelled() => Ok(()),
        _ = watch => Ok(()),
        result = serve => result,
    }
}

async fn listen(
    listener: TcpListener,
    address: SocketAddr,
    stop: CancellationToken,
    feed: SocketFeed,
    tls: Option<Arc<rustls::ServerConfig>>,
) -> io::Result<()> {
    let listener = socket::register(listener)?;
    let mut connections = JoinSet::new();
    let result = loop {
        tokio::select! {
            biased;
            _ = stop.cancelled() => break Ok(()),
            _ = connections.join_next(), if !connections.is_empty() => {}
            result = listener.accept() => {
                let (stream, _) = match result {
                    Ok(connection) => connection,
                    Err(error) => break Err(error),
                };
                connections.spawn(serve_connection(stream, address, stop.clone(), feed.clone(), tls.clone()));
            }
        }
    };
    drop(listener);
    stop.cancel();
    while connections.join_next().await.is_some() {}
    result
}

fn finish_listener<'s>(scope: &mut PinScope<'s, '_>, result: io::Result<()>) -> Settled<'s> {
    Some(match result {
        Ok(()) => Ok(v8::undefined(scope).into()),
        Err(error) => Err(exception(scope, &error.to_string())),
    })
}

fn push_request_info<'s>(
    scope: &mut PinScope<'s, '_>,
    mut exchange: Exchange,
    closed: &mut Vec<u64>,
    out: &mut Vec<Local<'s, Value>>,
) -> Option<()> {
    let metadata_bytes = exchange.metadata.take().unwrap_or_default();
    let metadata =
        v8::String::new_from_one_byte(scope, &metadata_bytes, v8::NewStringType::Normal)?.into();
    let flags = u32::from(exchange.upload.is_some()) | (u32::from(exchange.is_head) << 1);
    let flags = v8::Integer::new_from_unsigned(scope, flags).into();
    let servers = &mut scope.get_slot_mut::<Runtime>()?.servers;
    let id = servers.next_id();
    {
        let mut state = exchange.closed.lock().unwrap();
        if matches!(*state, CloseState::Closed) {
            closed.push(id);
        } else {
            *state = CloseState::Registered(id);
        }
    }
    servers.exchanges.insert(id, exchange);
    out.push(id_value(scope, id));
    out.push(metadata);
    out.push(flags);
    Some(())
}

fn finish_events<'s>(
    scope: &mut PinScope<'s, '_>,
    (id, mut batch): (u64, EventBatch),
) -> Settled<'s> {
    if batch.incoming.is_empty() && batch.closed.is_empty() {
        scope
            .get_slot_mut::<Runtime>()?
            .servers
            .listeners
            .remove(&id);
        return Some(Ok(v8::null(scope).into()));
    }
    let mut requests = Vec::with_capacity(batch.incoming.len() * 3);
    for exchange in batch.incoming {
        push_request_info(scope, exchange, &mut batch.closed, &mut requests)?;
    }
    let requests = v8::Array::new_with_elements(scope, &requests).into();
    let closed: Local<'s, Value> = if batch.closed.is_empty() {
        v8::null(scope).into()
    } else {
        let closed = batch
            .closed
            .into_iter()
            .map(|id| close_info(scope, id))
            .collect::<Option<Vec<_>>>()?;
        v8::Array::new_with_elements(scope, &closed).into()
    };
    Some(Ok(
        v8::Array::new_with_elements(scope, &[requests, closed]).into()
    ))
}

fn close_info<'s>(scope: &mut PinScope<'s, '_>, id: u64) -> Option<Local<'s, Value>> {
    let exchange = scope
        .get_slot_mut::<Runtime>()?
        .servers
        .exchanges
        .remove(&id)?;
    let disconnected = exchange.disconnected.is_cancelled();
    if let Some(upload) = exchange.upload {
        upload.discard();
    }
    let id = id_value(scope, id);
    let disconnected = v8::Boolean::new(scope, disconnected).into();
    Some(v8::Array::new_with_elements(scope, &[id, disconnected]).into())
}

fn finish_upload<'s>(
    scope: &mut PinScope<'s, '_>,
    chunk: io::Result<Option<Vec<u8>>>,
) -> Settled<'s> {
    Some(match chunk {
        Ok(Some(chunk)) => Ok(byte_array(scope, chunk)?),
        Ok(None) => Ok(v8::null(scope).into()),
        Err(error) => {
            let message = js_string(scope, &error.to_string());
            Err(v8::Exception::type_error(
                scope,
                message.try_into().unwrap(),
            ))
        }
    })
}

fn exception<'s>(scope: &mut PinScope<'s, '_>, message: &str) -> Local<'s, Value> {
    let message = js_string(scope, message);
    v8::Exception::error(scope, message.try_into().unwrap())
}

fn start<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let hostname = string(scope, args.get(2))?;
    let port = args.get(3).uint32_value(scope)? as u16;
    let tls = if let Ok(options) = Local::<v8::Object>::try_from(args.get(4)) {
        match tls::server_config(scope, options) {
            Ok(config) => Some(config),
            Err(error) => return Some(throw_error(scope, &error)),
        }
    } else {
        None
    };
    let runtime = scope.get_slot::<Runtime>()?;
    let bind = match hostname.parse::<std::net::IpAddr>() {
        Ok(ip) => socket::bind(SocketAddr::new(ip, port)),
        Err(_) => runtime
            .io
            .block_on(runtime.dns.resolver.socket_addrs(&hostname, port))
            .and_then(|addrs| socket::bind(addrs.as_slice())),
    };
    let (listener, address) = match bind {
        Ok(listener) => listener,
        Err(error) => return Some(throw_error(scope, &error.to_string())),
    };
    let resolver = v8::PromiseResolver::new(scope)?;
    let promise = resolver.get_promise(scope).into();
    let resolver = Global::new(scope, resolver);
    let runtime = scope.get_slot_mut::<Runtime>()?;
    let id = runtime.servers.next_id();
    let stop = CancellationToken::new();
    let (incoming, incoming_rx) = mpsc::channel(CHANNEL_CAPACITY);
    let (closed, closed_rx) = mpsc::unbounded_channel();
    runtime.servers.listeners.insert(
        id,
        Listener {
            stop: stop.clone(),
            events: Arc::new(Mutex::new(SocketEvents {
                incoming: incoming_rx,
                closed: closed_rx,
            })),
        },
    );
    runtime.io.submit(
        resolver,
        listen(
            listener,
            address,
            stop,
            SocketFeed { incoming, closed },
            tls,
        ),
        finish_listener,
    );
    let id = id_value(scope, id);
    let port = v8::Integer::new_from_unsigned(scope, address.port().into()).into();
    Some(v8::Array::new_with_elements(scope, &[id, port, promise]).into())
}

fn encode_js_headers(
    scope: &mut PinScope<'_, '_>,
    pairs: Local<v8::Array>,
    response: &mut Http1Response,
) -> Option<Result<ResponseHeadersMeta, &'static str>> {
    let mut meta = ResponseHeadersMeta::default();
    let len = pairs.length();
    for index in 0..len {
        let pair = Local::<v8::Array>::try_from(pairs.get_index(scope, index)?).ok()?;
        let name_val = pair.get_index(scope, 0)?;
        let value_val = pair.get_index(scope, 1)?;
        let name_str = name_val.to_string(scope)?;
        let name_owned;
        let name_bytes: &[u8] = if name_str.is_onebyte() {
            let view = v8::ValueView::new(scope, name_str);
            match view.data() {
                v8::ValueViewData::OneByte(data) => {
                    if let Ok(val_str) = Local::<v8::String>::try_from(value_val)
                        && val_str.is_onebyte()
                    {
                        let val_view = v8::ValueView::new(scope, val_str);
                        if let v8::ValueViewData::OneByte(val_data) = val_view.data() {
                            if meta.record_header(response, data, val_data).is_err() {
                                return Some(Err("Invalid HTTP response header"));
                            }
                            continue;
                        }
                    }
                    name_owned = data.to_vec();
                    &name_owned
                }
                v8::ValueViewData::TwoByte(_) => {
                    name_owned = name_str.to_rust_string_lossy(scope).into_bytes();
                    &name_owned
                }
            }
        } else {
            name_owned = name_str.to_rust_string_lossy(scope).into_bytes();
            &name_owned
        };
        let value_owned: Vec<u8> = if let Ok(text) = Local::<v8::String>::try_from(value_val) {
            let view = v8::ValueView::new(scope, text);
            match view.data() {
                v8::ValueViewData::OneByte(data) => data.to_vec(),
                v8::ValueViewData::TwoByte(data) => data.iter().map(|&unit| unit as u8).collect(),
            }
        } else {
            bytes(scope, value_val)?
        };
        if meta
            .record_header(response, name_bytes, &value_owned)
            .is_err()
        {
            return Some(Err("Invalid HTTP response header"));
        }
    }
    Some(Ok(meta))
}

fn respond_h2<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
    id: u64,
) -> Option<Local<'s, Value>> {
    let status = StatusCode::from_u16(args.get(3).uint32_value(scope)? as u16).ok()?;
    let pairs = Local::<v8::Array>::try_from(args.get(4)).ok()?;
    if scope
        .get_slot::<Runtime>()?
        .servers
        .exchanges
        .get(&id)
        .is_none_or(|exchange| {
            exchange.disconnected.is_cancelled()
                || exchange.head.as_ref().is_none_or(|head| head.is_closed())
        })
    {
        return Some(v8::Integer::new(scope, 0).into());
    }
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
    let body = args.get(5);
    if body.is_uint8_array() || body.is_string() {
        response.body_mut().buffered = Some(bytes(scope, body)?);
    }
    let runtime = scope.get_slot_mut::<Runtime>()?;
    let mut sent = false;
    if let Some(exchange) = runtime.servers.exchanges.get_mut(&id)
        && let Some(head) = exchange.head.take()
    {
        if body.is_true() {
            let (send, recv) = mpsc::channel(1);
            exchange.download = Some(send);
            response.body_mut().chunks = Some(recv);
        }
        sent = head.send(ResponseAction::H2(response)).is_ok();
    }
    Some(v8::Integer::new(scope, i32::from(sent)).into())
}

fn respond<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
    id: u64,
) -> Option<Local<'s, Value>> {
    if scope
        .get_slot::<Runtime>()?
        .servers
        .exchanges
        .get(&id)
        .is_some_and(|exchange| exchange.stream.is_none())
    {
        return respond_h2(scope, args, id);
    }
    let status = StatusCode::from_u16(args.get(3).uint32_value(scope)? as u16).ok()?;
    let pairs = Local::<v8::Array>::try_from(args.get(4)).ok()?;
    let body = args.get(5);
    let is_stream = body.is_true();

    let (is_head, http10, keep_alive, unconsumed, has_upload, stopped) = {
        let servers = &scope.get_slot::<Runtime>()?.servers;
        let Some(exchange) = servers.exchanges.get(&id) else {
            return Some(v8::Integer::new(scope, 0).into());
        };
        if exchange.head.as_ref().is_none_or(|head| head.is_closed())
            || exchange.disconnected.is_cancelled()
        {
            return Some(v8::Integer::new(scope, 0).into());
        }
        let unconsumed = exchange.unconsumed
            || (!is_stream && exchange.upload.as_ref().is_some_and(|u| !u.is_complete()));
        (
            exchange.is_head,
            exchange.http10,
            exchange.keep_alive,
            unconsumed,
            exchange.upload.is_some(),
            exchange.stop.is_cancelled(),
        )
    };

    let mut response = match http1::response(status, http10) {
        Ok(response) => response,
        Err(error) => return Some(throw_error(scope, &error.to_string())),
    };
    let meta = match encode_js_headers(scope, pairs, &mut response)? {
        Ok(meta) => meta,
        Err(message) => return Some(throw_error(scope, message)),
    };

    let mut owned_body: Option<Vec<u8>> = None;
    let known_length = if is_stream {
        None
    } else if let Ok(view) = Local::<v8::Uint8Array>::try_from(body) {
        Some(view.byte_length() as u64)
    } else if let Ok(text) = Local::<v8::String>::try_from(body) {
        if text.is_onebyte() {
            let view = v8::ValueView::new(scope, text);
            if let v8::ValueViewData::OneByte(data) = view.data()
                && data.is_ascii()
            {
                Some(data.len() as u64)
            } else {
                drop(view);
                let data = text.to_rust_string_lossy(scope).into_bytes();
                let len = data.len() as u64;
                owned_body = Some(data);
                Some(len)
            }
        } else {
            let data = text.to_rust_string_lossy(scope).into_bytes();
            let len = data.len() as u64;
            owned_body = Some(data);
            Some(len)
        }
    } else {
        Some(0)
    };

    let base_close = !keep_alive || stopped || unconsumed;
    let mut write_buf = std::mem::take(&mut scope.get_slot_mut::<Runtime>()?.servers.write_buf);
    let framing = match http1::finish_head(
        &mut write_buf,
        response,
        status,
        is_head,
        http10,
        base_close,
        known_length,
        meta,
    ) {
        Ok(framing) => framing,
        Err(error) => {
            scope.get_slot_mut::<Runtime>()?.servers.write_buf = write_buf;
            return Some(throw_error(scope, &error.to_string()));
        }
    };

    if !is_stream {
        let body_len = known_length.unwrap_or(0);
        if framing.body && framing.length.is_some_and(|l| l != body_len) {
            let servers = &mut scope.get_slot_mut::<Runtime>()?.servers;
            servers.write_buf = write_buf;
            if let Some(exchange) = servers.exchanges.get_mut(&id)
                && let Some(head) = exchange.head.take()
            {
                let _ = head.send(ResponseAction::Error);
            }
            return Some(v8::Integer::new(scope, 0).into());
        }
        if framing.body {
            let head_len = write_buf.len();
            if let Some(data) = owned_body {
                write_buf.extend_from_slice(&data);
            } else if let Ok(view) = Local::<v8::Uint8Array>::try_from(body) {
                let start = write_buf.len();
                write_buf.resize(start + view.byte_length(), 0);
                view.copy_contents(&mut write_buf[start..]);
            } else if let Ok(text) = Local::<v8::String>::try_from(body) {
                let view = v8::ValueView::new(scope, text);
                if let v8::ValueViewData::OneByte(data) = view.data() {
                    write_buf.extend_from_slice(data);
                }
            }
            if framing.chunked {
                if body_len > 0 {
                    let data = write_buf.split_off(head_len);
                    write_buf.extend(encode_chunk(&data));
                }
                write_buf.extend(encode_chunk(&[]));
            }
        }
    }

    let servers = &mut scope.get_slot_mut::<Runtime>()?.servers;
    let status_code = if let Some(exchange) = servers.exchanges.get_mut(&id)
        && let Some(head) = exchange.head.take()
    {
        if is_stream {
            let (send, recv) = mpsc::channel(1);
            exchange.download = Some(send);
            let sent = head
                .send(ResponseAction::Stream {
                    head: write_buf.clone(),
                    chunks: recv,
                    framing,
                })
                .is_ok();
            i32::from(sent)
        } else if !has_upload && let Some(Stream::Tcp(stream)) = exchange.stream.as_deref() {
            match stream.try_write(&write_buf) {
                Ok(written) if written == write_buf.len() => {
                    let sent = head
                        .send(ResponseAction::Written {
                            close: framing.close,
                        })
                        .is_ok();
                    if sent {
                        *exchange.closed.lock().unwrap() = CloseState::Closed;
                        servers.exchanges.remove(&id);
                        2
                    } else {
                        0
                    }
                }
                Ok(written) => {
                    let sent = head
                        .send(ResponseAction::Flush {
                            bytes: write_buf[written..].to_vec(),
                            close: framing.close,
                        })
                        .is_ok();
                    i32::from(sent)
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    let sent = head
                        .send(ResponseAction::Flush {
                            bytes: write_buf.clone(),
                            close: framing.close,
                        })
                        .is_ok();
                    i32::from(sent)
                }
                Err(_) => {
                    exchange.disconnected.cancel();
                    let _ = head.send(ResponseAction::Error);
                    0
                }
            }
        } else {
            let sent = head
                .send(ResponseAction::Flush {
                    bytes: write_buf.clone(),
                    close: framing.close,
                })
                .is_ok();
            i32::from(sent)
        }
    } else {
        0
    };

    if write_buf.capacity() > 64 * 1024 {
        servers.write_buf = Vec::with_capacity(1024);
    } else {
        servers.write_buf = write_buf;
    }
    Some(v8::Integer::new(scope, status_code).into())
}

enum ServeOp {
    Start,
    Fulfilled,
    Respond,
    Stop,
    Discard,
    Next,
    Read,
    Write,
    Error,
}

fn parse_op(scope: &mut PinScope<'_, '_>, value: Local<Value>) -> Option<ServeOp> {
    let text = Local::<v8::String>::try_from(value).ok()?;
    let view = v8::ValueView::new(scope, text);
    let v8::ValueViewData::OneByte(bytes) = view.data() else {
        return None;
    };
    Some(match bytes {
        b"respond" => ServeOp::Respond,
        b"next" => ServeOp::Next,
        b"fulfilled" => ServeOp::Fulfilled,
        b"read" => ServeOp::Read,
        b"write" => ServeOp::Write,
        b"discard" => ServeOp::Discard,
        b"error" => ServeOp::Error,
        b"stop" => ServeOp::Stop,
        b"start" => ServeOp::Start,
        _ => return None,
    })
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let op = parse_op(scope, args.get(1))?;
    match op {
        ServeOp::Start => return start(scope, args),
        ServeOp::Fulfilled => {
            let value = args.get(2);
            if let Ok(promise) = Local::<v8::Promise>::try_from(value)
                && promise.state() == v8::PromiseState::Fulfilled
            {
                return Some(promise.result(scope));
            }
            return Some(value);
        }
        _ => {}
    }
    let id = parse_id(scope, args.get(2))?;
    match op {
        ServeOp::Respond => return respond(scope, args, id),
        ServeOp::Stop => {
            let servers = &mut scope.get_slot_mut::<Runtime>()?.servers;
            if let Some(listener) = servers.listeners.get(&id) {
                listener.stop.cancel();
            }
            return Some(v8::undefined(scope).into());
        }
        ServeOp::Discard => {
            let servers = &mut scope.get_slot_mut::<Runtime>()?.servers;
            if let Some(exchange) = servers.exchanges.get_mut(&id)
                && let Some(upload) = exchange.upload.take()
            {
                if !upload.is_complete() {
                    exchange.unconsumed = true;
                }
                upload.discard();
            }
            return Some(v8::undefined(scope).into());
        }
        ServeOp::Write if args.get(3).is_null() => {
            let servers = &mut scope.get_slot_mut::<Runtime>()?.servers;
            if let Some(exchange) = servers.exchanges.get_mut(&id) {
                exchange.download = None;
            }
            return Some(v8::undefined(scope).into());
        }
        ServeOp::Next => {
            let events = scope
                .get_slot::<Runtime>()?
                .servers
                .listeners
                .get(&id)
                .map(|listener| listener.events.clone());
            if let Some(events) = &events
                && let Ok(mut guard) = events.try_lock()
                && let Some(batch) = guard.try_recv()
            {
                drop(guard);
                return match finish_events(scope, (id, batch))? {
                    Ok(value) => Some(value),
                    Err(err) => {
                        scope.throw_exception(err);
                        None
                    }
                };
            }
            let resolver = v8::PromiseResolver::new(scope)?;
            let promise = resolver.get_promise(scope).into();
            let resolver = Global::new(scope, resolver);
            let runtime = scope.get_slot_mut::<Runtime>()?;
            runtime.io.submit(
                resolver,
                async move {
                    let batch = match events {
                        Some(events) => events.lock().await.recv().await,
                        None => EventBatch::default(),
                    };
                    (id, batch)
                },
                finish_events,
            );
            return Some(promise);
        }
        _ => {}
    }
    let resolver = v8::PromiseResolver::new(scope)?;
    let promise = resolver.get_promise(scope).into();
    let resolver = Global::new(scope, resolver);
    let data = if matches!(op, ServeOp::Write) {
        Some(bytes(scope, args.get(3))?)
    } else {
        None
    };
    let runtime = scope.get_slot_mut::<Runtime>()?;
    let exchange = runtime.servers.exchanges.get_mut(&id);
    match op {
        ServeOp::Read => {
            let upload = exchange.and_then(|exchange| exchange.upload.clone());
            runtime.io.submit(
                resolver,
                async move {
                    match upload {
                        Some(upload) => upload.read().await,
                        None => Err(io::Error::other("Request body is closed")),
                    }
                },
                finish_upload,
            );
        }
        ServeOp::Write => {
            let data = data?;
            let download = exchange.and_then(|exchange| exchange.download.clone());
            runtime.io.submit(
                resolver,
                async move {
                    match download {
                        Some(sender) => sender.send(Ok(data)).await.is_ok(),
                        None => false,
                    }
                },
                |scope, sent| Some(Ok(v8::Boolean::new(scope, sent).into())),
            );
        }
        ServeOp::Error => {
            let download = exchange.and_then(|exchange| exchange.download.take());
            runtime.io.submit(
                resolver,
                async move {
                    if let Some(sender) = download {
                        let _ = sender
                            .send(Err(io::Error::other("Response stream failed")))
                            .await;
                    }
                },
                |scope, ()| Some(Ok(v8::undefined(scope).into())),
            );
        }
        _ => unreachable!(),
    }
    Some(promise)
}

#[cfg(test)]
mod tests {
    use super::{
        Arc, BodyReader, CancellationToken, Listener, MAX_SAFE_ID, Mutex, Servers, SocketEvents,
        TcpTransport, Upload, UploadBody, mpsc,
    };

    #[tokio::test]
    async fn accepted_http_connection_uses_tcp_nodelay() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let _client = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (accepted, _) = listener.accept().await.unwrap();
        let (stream, _peer) = TcpTransport::with_peer_monitor(accepted).unwrap();
        assert!(stream.nodelay().unwrap());
    }

    #[tokio::test]
    async fn upload_read_rejects_after_eof_watcher_observes_failure() {
        let upload = Upload {
            body: Mutex::new(UploadBody {
                decoder: BodyReader::Done,
                buffered: Default::default(),
                error: Some("unexpected EOF".into()),
            }),
            input: None,
            expect: Mutex::new(None),
            discard: CancellationToken::new(),
            disconnected: CancellationToken::new(),
            tls_body_complete: None,
        };
        assert_eq!(
            upload.read().await.unwrap_err().to_string(),
            "unexpected EOF"
        );
        upload.discard();
        assert_eq!(
            upload.read().await.unwrap_err().to_string(),
            "unexpected EOF"
        );
    }

    #[test]
    fn ids_cross_u32_max_and_skip_live_listeners_when_wrapping() {
        let mut servers = Servers {
            next: u64::from(u32::MAX),
            ..Servers::default()
        };
        assert_eq!(servers.next_id(), u64::from(u32::MAX));
        assert_eq!(servers.next_id(), 1 << 32);

        let (_, incoming) = mpsc::channel(1);
        let (_, closed) = mpsc::unbounded_channel();
        servers.listeners.insert(
            0,
            Listener {
                stop: CancellationToken::new(),
                events: Arc::new(Mutex::new(SocketEvents { incoming, closed })),
            },
        );
        servers.next = MAX_SAFE_ID;
        assert_eq!(servers.next_id(), MAX_SAFE_ID);
        assert_eq!(servers.next_id(), 1);
    }
}
