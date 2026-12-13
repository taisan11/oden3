use super::{
    serve_http1 as http1,
    socket::{self, TcpTransport},
};
use crate::{
    Runtime,
    host::{byte_array, bytes, string},
    js_string, throw_error,
};
use http::StatusCode;
use http1::{BodyReader, ReadBuffer, RequestHead, ResponseFraming, ResponseHeadersMeta};
use shiguredo_http11::{Response, encode_chunk};
use std::{
    collections::{HashMap, VecDeque},
    io,
    net::{SocketAddr, TcpListener},
    sync::{Arc, Mutex as SyncMutex},
};
use tokio::{
    net::TcpStream,
    sync::{Mutex, mpsc, oneshot},
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;
use v8::{Global, Local, PinScope, Value};

#[path = "serve_http3.rs"]
mod http3;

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
    protocol: ExchangeProtocol,
    upload: Option<RequestUpload>,
    download: Option<mpsc::Sender<Chunk>>,
    closed: Arc<SyncMutex<CloseState>>,
    disconnected: CancellationToken,
}

enum ExchangeProtocol {
    Http1(Http1Exchange),
    Http3(Option<oneshot::Sender<http::Response<http3::Download>>>),
}

struct Http1Exchange {
    http10: bool,
    keep_alive: bool,
    unconsumed: bool,
    stream: Arc<TcpStream>,
    stop: CancellationToken,
    head: Option<oneshot::Sender<ResponseAction>>,
}

#[derive(Clone)]
enum RequestUpload {
    Http1(Arc<Upload>),
    Http3(Arc<http3::Upload>),
}

impl RequestUpload {
    async fn read(&self) -> io::Result<Option<Vec<u8>>> {
        match self {
            Self::Http1(upload) => upload.read().await,
            Self::Http3(upload) => upload.read().await,
        }
    }

    fn discard(&self) {
        match self {
            Self::Http1(upload) => upload.discard(),
            Self::Http3(upload) => upload.discard(),
        }
    }
}

impl Exchange {
    fn http3(
        feed: &SocketFeed,
        metadata: Vec<u8>,
        is_head: bool,
        upload: Option<RequestUpload>,
        disconnected: CancellationToken,
    ) -> (
        Self,
        oneshot::Receiver<http::Response<http3::Download>>,
        CloseGuard,
    ) {
        let (head, response) = oneshot::channel();
        let closed = Arc::new(SyncMutex::new(CloseState::Pending));
        let guard = CloseGuard {
            state: closed.clone(),
            closed: feed.closed.clone(),
        };
        (
            Self {
                metadata: Some(Arc::new(metadata)),
                is_head,
                upload,
                protocol: ExchangeProtocol::Http3(Some(head)),
                download: None,
                closed,
                disconnected,
            },
            response,
            guard,
        )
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
    expect: Mutex<Option<Arc<TcpStream>>>,
    discard: CancellationToken,
    disconnected: CancellationToken,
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
            Ok(chunk) => Ok(chunk),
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
                    .encode_headers().map_err(io::Error::other)?;
                write_all_stream(&stream, &head).await?;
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

async fn write_all_stream(stream: &TcpStream, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        match stream.try_write(data) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(written) => data = &data[written..],
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                stream.writable().await?;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

async fn write_empty(
    stream: &TcpStream,
    output: &mut Vec<u8>,
    status: StatusCode,
    head_only: bool,
    http10: bool,
    close: bool,
) -> io::Result<bool> {
    let framing = http1::write_empty_response(output, status, head_only, http10, close)?;
    write_all_stream(stream, output).await?;
    Ok(framing.close)
}

async fn write_stream(
    stream: &TcpStream,
    output: &mut Vec<u8>,
    head: Vec<u8>,
    mut chunks: mpsc::Receiver<Chunk>,
    framing: ResponseFraming,
) -> io::Result<bool> {
    write_all_stream(stream, &head).await?;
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
            write_all_stream(stream, output).await?;
        } else {
            write_all_stream(stream, &chunk).await?;
        }
    }
    if remaining.is_some_and(|bytes| bytes != 0) {
        return Err(io::Error::other("Response did not reach content-length"));
    }
    if framing.chunked {
        write_all_stream(stream, &encode_chunk(&[])).await?;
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
}

async fn serve_http1(
    stream: Arc<TcpStream>,
    address: SocketAddr,
    stop: &CancellationToken,
    feed: &SocketFeed,
    disconnected: &CancellationToken,
    read_eof: &CancellationToken,
) -> io::Result<()> {
    let mut input = ConnectionInput::Direct(ReadBuffer::new(stream.clone()));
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
            protocol: ExchangeProtocol::Http1(Http1Exchange {
                http10,
                keep_alive,
                unconsumed: has_body && upload.is_none(),
                stream: stream.clone(),
                stop: stop.clone(),
                head: Some(head),
            }),
            upload: upload.clone().map(RequestUpload::Http1),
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
                    write_all_stream(&stream, &bytes).await?;
                    Ok(close)
                }
                ResponseAction::Stream {
                    head,
                    chunks,
                    framing,
                } => write_stream(&stream, &mut output, head, chunks, framing).await,
                ResponseAction::Error => Err(io::Error::other("Response failed")),
            }
        };
        let result = if let Some(upload) = &upload {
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

async fn serve_connection(
    stream: tokio::net::TcpStream,
    address: SocketAddr,
    stop: CancellationToken,
    feed: SocketFeed,
) -> io::Result<()> {
    let (transport, peer) = TcpTransport::with_peer_monitor(stream)?;
    let stream = Arc::new(transport.into_stream());
    let disconnected = CancellationToken::new();
    let read_eof = CancellationToken::new();
    let serve = serve_http1(stream, address, &stop, &feed, &disconnected, &read_eof);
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
                connections.spawn(serve_connection(stream, address, stop.clone(), feed.clone()));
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
    let quic = !args.get(4).is_undefined();
    let listener = if quic {
        let options = Local::<v8::Object>::try_from(args.get(4)).ok()?;
        let config = match super::tls::quic_server_config(scope, options) {
            Ok(config) => config,
            Err(error) => return Some(throw_error(scope, &error)),
        };
        let handle = scope.get_slot::<Runtime>()?.io.handle();
        let _guard = handle.enter();
        http3::bind((hostname.as_str(), port), config).map(ServeListener::Http3)
    } else {
        socket::bind((hostname.as_str(), port))
            .map(|(listener, address)| ServeListener::Http1(listener, address))
    };
    let listener = match listener {
        Ok(listener) => listener,
        Err(error) => return Some(throw_error(scope, &error.to_string())),
    };
    let address = listener.address();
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
        listener.run(stop, SocketFeed { incoming, closed }),
        finish_listener,
    );
    let id = id_value(scope, id);
    let port = v8::Integer::new_from_unsigned(scope, address.port().into()).into();
    Some(v8::Array::new_with_elements(scope, &[id, port, promise]).into())
}

fn encode_js_headers(
    scope: &mut PinScope<'_, '_>,
    pairs: Local<v8::Array>,
    response: &mut Response,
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

enum ServeListener {
    Http1(TcpListener, SocketAddr),
    Http3(tobi_quic::Server),
}

impl ServeListener {
    fn address(&self) -> SocketAddr {
        match self {
            Self::Http1(_, address) => *address,
            Self::Http3(server) => server.local_addr(),
        }
    }

    async fn run(self, stop: CancellationToken, feed: SocketFeed) -> io::Result<()> {
        match self {
            Self::Http1(listener, address) => listen(listener, address, stop, feed).await,
            Self::Http3(server) => http3::listen(server, stop, feed).await,
        }
    }
}

fn respond<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
    id: u64,
) -> Option<Local<'s, Value>> {
    let status = StatusCode::from_u16(args.get(3).uint32_value(scope)? as u16).ok()?;
    let pairs = Local::<v8::Array>::try_from(args.get(4)).ok()?;
    let body = args.get(5);
    let is_stream = body.is_true();

    let (is_head, http10, keep_alive, unconsumed, has_upload, stopped) = {
        let servers = &scope.get_slot::<Runtime>()?.servers;
        let Some(exchange) = servers.exchanges.get(&id) else {
            return Some(v8::Integer::new(scope, 0).into());
        };
        if exchange.disconnected.is_cancelled() {
            return Some(v8::Integer::new(scope, 0).into());
        }
        let ExchangeProtocol::Http1(http1) = &exchange.protocol else {
            return http3::respond(scope, id, status, pairs, body);
        };
        if http1.head.as_ref().is_none_or(|head| head.is_closed()) {
            return Some(v8::Integer::new(scope, 0).into());
        }
        let unconsumed = http1.unconsumed
            || (!is_stream
                && matches!(&exchange.upload, Some(RequestUpload::Http1(upload)) if !upload.is_complete()));
        (
            exchange.is_head,
            http1.http10,
            http1.keep_alive,
            unconsumed,
            exchange.upload.is_some(),
            http1.stop.is_cancelled(),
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
                && let ExchangeProtocol::Http1(http1) = &mut exchange.protocol
                && let Some(head) = http1.head.take()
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
        && let ExchangeProtocol::Http1(http1) = &mut exchange.protocol
        && let Some(head) = http1.head.take()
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
        } else if !has_upload {
            match http1.stream.try_write(&write_buf) {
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
                if let ExchangeProtocol::Http1(http1) = &mut exchange.protocol
                    && matches!(&upload, RequestUpload::Http1(upload) if !upload.is_complete())
                {
                    http1.unconsumed = true;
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
