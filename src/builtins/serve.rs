use super::socket::{self, TcpTransport};
#[path = "serve_http1.rs"]
mod http1;
use crate::{
    Runtime,
    host::{byte_array, bytes, string},
    js_string, throw_error,
};
use http::{
    HeaderMap, Method, Response, StatusCode,
    header::{HeaderName, HeaderValue},
};
use http1::{BodyReader, ReadBuffer, RequestHead};
use std::{
    collections::{HashMap, VecDeque},
    io,
    net::{SocketAddr, TcpListener},
    sync::{Arc, Mutex as SyncMutex},
};
use tokio::{
    io::AsyncWriteExt,
    net::tcp::OwnedWriteHalf,
    sync::{Mutex, mpsc, oneshot},
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;
use v8::{Global, Local, PinScope, Value};

type Settled<'s> = Option<Result<Local<'s, Value>, Local<'s, Value>>>;
type Chunk = io::Result<Vec<u8>>;
const REQUEST_BATCH_SIZE: usize = 32;

#[derive(Default)]
pub struct Servers {
    listeners: HashMap<u64, Listener>,
    exchanges: HashMap<u64, Exchange>,
    next: u64,
}

impl Servers {
    fn next_id(&mut self) -> u64 {
        loop {
            let id = self.next;
            self.next = id.wrapping_add(1);
            if !self.listeners.contains_key(&id) && !self.exchanges.contains_key(&id) {
                return id;
            }
        }
    }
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
    async fn recv(&mut self) -> EventBatch {
        let mut batch = EventBatch::default();
        tokio::select! {
            biased;
            Some(id) = self.closed.recv() => batch.closed.push(id),
            Some(exchange) = self.incoming.recv() => batch.incoming.push(exchange),
            else => return batch,
        }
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
        batch
    }
}

struct Exchange {
    url: String,
    method: Method,
    headers: HeaderMap,
    upload: Option<Arc<Upload>>,
    head: Option<oneshot::Sender<Response<Download>>>,
    download: Option<mpsc::Sender<Chunk>>,
    closed: Arc<SyncMutex<CloseState>>,
    disconnected: CancellationToken,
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
    expect: Mutex<Option<Arc<Mutex<OwnedWriteHalf>>>>,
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
            if let Some(writer) = expect.take() {
                writer
                    .lock()
                    .await
                    .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
                    .await?;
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

#[derive(Default)]
struct Download {
    buffered: Option<Vec<u8>>,
    chunks: Option<mpsc::Receiver<Chunk>>,
}

fn empty(status: StatusCode) -> Response<Download> {
    let mut response = Response::new(Download::default());
    *response.status_mut() = status;
    response
}

async fn write_response(
    writer: &mut OwnedWriteHalf,
    output: &mut Vec<u8>,
    mut response: Response<Download>,
    head_only: bool,
    http10: bool,
    close: bool,
) -> io::Result<bool> {
    let known_length = response.body().chunks.is_none().then(|| {
        response
            .body()
            .buffered
            .as_ref()
            .map_or(0, |body| body.len() as u64)
    });
    let framing = http1::encode_head(output, &response, head_only, http10, close, known_length)?;
    if !framing.body {
        writer.write_all(output).await?;
        return Ok(framing.close);
    }
    if let Some(mut chunks) = response.body_mut().chunks.take() {
        writer.write_all(output).await?;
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
            output.clear();
            http1::encode_chunk(output, framing.chunked, &chunk)?;
            writer.write_all(output).await?;
        }
        if remaining.is_some_and(|bytes| bytes != 0) {
            return Err(io::Error::other("Response did not reach content-length"));
        }
        if framing.chunked {
            writer.write_all(b"0\r\n\r\n").await?;
        }
    } else {
        let body = response.body_mut().buffered.take().unwrap_or_default();
        if framing
            .length
            .is_some_and(|length| length != body.len() as u64)
        {
            return Err(io::Error::other(
                "Response body does not match content-length",
            ));
        }
        if !body.is_empty() {
            http1::encode_chunk(output, framing.chunked, &body)?;
        }
        if framing.chunked {
            output.extend_from_slice(b"0\r\n\r\n");
        }
        writer.write_all(output).await?;
    }
    Ok(framing.close)
}

async fn serve_http1(
    read: tokio::net::tcp::OwnedReadHalf,
    write: OwnedWriteHalf,
    address: SocketAddr,
    stop: &CancellationToken,
    feed: &SocketFeed,
    disconnected: &CancellationToken,
    read_eof: &CancellationToken,
) -> io::Result<()> {
    let input = Arc::new(Mutex::new(ReadBuffer::new(read)));
    let writer = Arc::new(Mutex::new(write));
    let mut output = Vec::with_capacity(1024);
    loop {
        let request = async { input.lock().await.head(address).await };
        let request = tokio::select! {
            biased;
            _ = stop.cancelled() => return Ok(()),
            result = tokio::time::timeout(std::time::Duration::from_secs(30), request) => result,
        };
        let RequestHead {
            method,
            url,
            headers,
            framing,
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
                write_response(
                    &mut *writer.lock().await,
                    &mut output,
                    empty(StatusCode::BAD_REQUEST),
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
        if method == Method::CONNECT {
            write_response(
                &mut *writer.lock().await,
                &mut output,
                empty(StatusCode::NOT_IMPLEMENTED),
                false,
                http10,
                true,
            )
            .await?;
            return Ok(());
        }
        let head_only = method == Method::HEAD;
        let upload =
            (!matches!(method, Method::GET | Method::HEAD) && !framing.is_empty()).then(|| {
                Arc::new(Upload {
                    body: Mutex::new(UploadBody {
                        decoder: BodyReader::new(framing),
                        buffered: VecDeque::new(),
                        error: None,
                    }),
                    input: Some(input.clone()),
                    expect: Mutex::new(expect_continue.then(|| writer.clone())),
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
            url,
            method,
            headers,
            upload: upload.clone(),
            head: Some(head),
            download: None,
            closed,
            disconnected: disconnected.clone(),
        };
        let serve = async {
            if feed.incoming.send(exchange).await.is_err() {
                return Ok(true);
            }
            let response = response
                .await
                .unwrap_or_else(|_| empty(StatusCode::INTERNAL_SERVER_ERROR));
            if let Some(upload) = &upload {
                upload.expect.lock().await.take();
            }
            let unconsumed = !framing.is_empty()
                && (upload.is_none()
                    || response.body().chunks.is_none()
                        && !upload.as_ref().is_some_and(|upload| upload.is_complete()));
            write_response(
                &mut *writer.lock().await,
                &mut output,
                response,
                head_only,
                http10,
                !keep_alive || stop.is_cancelled() || unconsumed,
            )
            .await
        };
        let watch_upload = async {
            if let Some(upload) = &upload {
                read_eof.cancelled().await;
                upload.complete_at_eof().await;
            }
            std::future::pending::<io::Result<bool>>().await
        };
        let result = tokio::select! { result = serve => result, result = watch_upload => result };
        let unconsumed =
            !framing.is_empty() && !upload.as_ref().is_some_and(|upload| upload.is_complete());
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
        // Keep capacity for ordinary responses, not the largest response on this connection.
        if output.capacity() > 64 * 1024 {
            output = Vec::with_capacity(1024);
        }
    }
}

async fn serve_connection(
    stream: tokio::net::TcpStream,
    address: SocketAddr,
    stop: CancellationToken,
    feed: SocketFeed,
) -> io::Result<()> {
    let (stream, peer) = TcpTransport::with_peer_monitor(stream)?;
    let (read, write) = stream.into_split();
    let disconnected = CancellationToken::new();
    let read_eof = CancellationToken::new();
    let serve = serve_http1(read, write, address, &stop, &feed, &disconnected, &read_eof);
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

fn request_info<'s>(
    scope: &mut PinScope<'s, '_>,
    exchange: Exchange,
    closed: &mut Vec<u64>,
) -> Option<Local<'s, Value>> {
    let method = exchange.method.as_str();
    let capacity = method.len()
        + exchange.url.len()
        + 2
        + exchange
            .headers
            .iter()
            .map(|(name, value)| name.as_str().len() + value.len() + 2)
            .sum::<usize>();
    let mut metadata = Vec::with_capacity(capacity);
    metadata.extend_from_slice(method.as_bytes());
    metadata.push(0);
    metadata.extend_from_slice(exchange.url.as_bytes());
    metadata.push(0);
    for (name, value) in &exchange.headers {
        metadata.extend_from_slice(name.as_str().as_bytes());
        metadata.push(0);
        metadata.extend_from_slice(value.as_bytes());
        metadata.push(0);
    }
    let metadata = v8::String::new_external_onebyte(scope, metadata.into_boxed_slice())?.into();
    let flags =
        u32::from(exchange.upload.is_some()) | (u32::from(exchange.method == Method::HEAD) << 1);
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
    let id = v8::BigInt::new_from_u64(scope, id).into();
    Some(v8::Array::new_with_elements(scope, &[id, metadata, flags]).into())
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
    let requests = batch
        .incoming
        .into_iter()
        .map(|exchange| request_info(scope, exchange, &mut batch.closed))
        .collect::<Option<Vec<_>>>()?;
    let closed = batch
        .closed
        .into_iter()
        .map(|id| close_info(scope, id))
        .collect::<Option<Vec<_>>>()?;
    let requests = v8::Array::new_with_elements(scope, &requests).into();
    let closed = v8::Array::new_with_elements(scope, &closed).into();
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
    let id = v8::BigInt::new_from_u64(scope, id).into();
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
    let (listener, address) = match socket::bind((hostname.as_str(), port)) {
        Ok(listener) => listener,
        Err(error) => return Some(throw_error(scope, &error.to_string())),
    };
    let resolver = v8::PromiseResolver::new(scope)?;
    let promise = resolver.get_promise(scope).into();
    let resolver = Global::new(scope, resolver);
    let runtime = scope.get_slot_mut::<Runtime>()?;
    let id = runtime.servers.next_id();
    let stop = CancellationToken::new();
    let (incoming, incoming_rx) = mpsc::channel(REQUEST_BATCH_SIZE);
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
        listen(listener, address, stop, SocketFeed { incoming, closed }),
        finish_listener,
    );
    let id = v8::BigInt::new_from_u64(scope, id).into();
    let port = v8::Integer::new_from_unsigned(scope, address.port().into()).into();
    Some(v8::Array::new_with_elements(scope, &[id, port, promise]).into())
}

fn respond<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
    id: u64,
) -> Option<Local<'s, Value>> {
    let status = StatusCode::from_u16(args.get(3).uint32_value(scope)? as u16).ok()?;
    let pairs = Local::<v8::Array>::try_from(args.get(4)).ok()?;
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
        sent = head.send(response).is_ok();
    }
    Some(v8::Boolean::new(scope, sent).into())
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let op = string(scope, args.get(1))?;
    if op == "start" {
        return start(scope, args);
    }
    if op == "fulfilled" {
        let value = args.get(2);
        if let Ok(promise) = Local::<v8::Promise>::try_from(value)
            && promise.state() == v8::PromiseState::Fulfilled
        {
            return Some(promise.result(scope));
        }
        return Some(value);
    }
    let (id, exact) = Local::<v8::BigInt>::try_from(args.get(2)).ok()?.u64_value();
    if !exact {
        return None;
    }
    if op == "respond" {
        return respond(scope, args, id);
    }
    if op == "stop" {
        let servers = &mut scope.get_slot_mut::<Runtime>()?.servers;
        if let Some(listener) = servers.listeners.get(&id) {
            listener.stop.cancel();
        }
        return Some(v8::undefined(scope).into());
    }
    if op == "discard" || op == "write" && args.get(3).is_null() {
        let servers = &mut scope.get_slot_mut::<Runtime>()?.servers;
        if let Some(exchange) = servers.exchanges.get_mut(&id) {
            if op == "write" {
                exchange.download = None;
            } else if let Some(upload) = exchange.upload.take() {
                upload.discard();
            }
        }
        return Some(v8::undefined(scope).into());
    }
    let resolver = v8::PromiseResolver::new(scope)?;
    let promise = resolver.get_promise(scope).into();
    let resolver = Global::new(scope, resolver);
    let data = if op == "write" {
        Some(bytes(scope, args.get(3))?)
    } else {
        None
    };
    let runtime = scope.get_slot_mut::<Runtime>()?;
    let exchange = runtime.servers.exchanges.get_mut(&id);
    match op.as_str() {
        "next" => {
            let events = runtime
                .servers
                .listeners
                .get(&id)
                .map(|listener| listener.events.clone());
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
        }
        "read" => {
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
        "write" => {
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
        "error" => {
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
        _ => return None,
    }
    Some(promise)
}

#[cfg(test)]
mod tests {
    use super::{
        Arc, BodyReader, CancellationToken, Listener, Mutex, Servers, SocketEvents, TcpTransport,
        Upload, UploadBody, mpsc,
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
        servers.next = u64::MAX;
        assert_eq!(servers.next_id(), u64::MAX);
        assert_eq!(servers.next_id(), 1);
    }
}
