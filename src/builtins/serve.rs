use crate::{
    Runtime,
    host::{byte_array, bytes, string},
    js_string, throw_error,
};
use http_body_util::BodyExt;
use hyper::{
    HeaderMap, Method, Request, Response, StatusCode,
    body::{Body, Bytes, Frame, Incoming, SizeHint},
    header::{CONTENT_LENGTH, HOST, HeaderName, HeaderValue},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::{
    collections::{HashMap, VecDeque},
    convert::Infallible,
    io,
    net::{SocketAddr, TcpListener},
    pin::Pin,
    sync::{Arc, Mutex as SyncMutex},
    task::{Context, Poll},
};
use tokio::{
    io::Interest,
    sync::{Mutex, mpsc, oneshot},
    task::JoinSet,
};
use tokio_util::sync::{CancellationToken, DropGuard};
use v8::{Global, Local, PinScope, Value};

type Settled<'s> = Option<Result<Local<'s, Value>, Local<'s, Value>>>;
type Chunk = Result<Frame<Bytes>, io::Error>;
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
    incoming: Arc<Mutex<mpsc::Receiver<Exchange>>>,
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

#[derive(Default)]
enum CloseState {
    #[default]
    Pending,
    Waiting(Box<dyn FnOnce() + Send>),
    Closed,
}

struct CloseGuard {
    state: Arc<SyncMutex<CloseState>>,
    _upload: Option<DropGuard>,
}

impl Drop for CloseGuard {
    fn drop(&mut self) {
        let state = std::mem::replace(&mut *self.state.lock().unwrap(), CloseState::Closed);
        if let CloseState::Waiting(complete) = state {
            complete();
        }
    }
}

struct Upload {
    body: Mutex<UploadBody>,
    discard: CancellationToken,
    disconnected: CancellationToken,
}

#[derive(Default)]
struct UploadBody {
    incoming: Option<Incoming>,
    buffered: VecDeque<Bytes>,
    error: Option<String>,
}

impl Upload {
    async fn frame(&self, body: &mut UploadBody) -> io::Result<Option<Bytes>> {
        while let Some(incoming) = body.incoming.as_mut() {
            let frame = tokio::select! {
                biased;
                _ = self.discard.cancelled() => None,
                frame = incoming.frame() => frame,
            };
            match frame {
                Some(Ok(frame)) => {
                    if let Ok(data) = frame.into_data()
                        && !data.is_empty()
                    {
                        return Ok(Some(data));
                    }
                }
                Some(Err(error)) => {
                    body.incoming = None;
                    body.error = Some(error.to_string());
                    return Err(io::Error::other(error));
                }
                None => body.incoming = None,
            }
        }
        Ok(None)
    }

    async fn read(&self) -> io::Result<Option<Vec<u8>>> {
        let mut body = self.body.lock().await;
        if let Some(error) = &body.error {
            return Err(io::Error::other(error.clone()));
        }
        let chunk = match body.buffered.pop_front() {
            Some(chunk) => Some(chunk),
            None => self.frame(&mut body).await?,
        };
        if self.discard.is_cancelled() || self.disconnected.is_cancelled() {
            return Err(io::Error::other("Request body is closed"));
        }
        Ok(chunk.map(|chunk| chunk.to_vec()))
    }

    async fn complete_at_eof(&self) -> bool {
        let mut body = self.body.lock().await;
        // Only bytes already in the socket or Hyper can remain after TCP EOF.
        while let Ok(Some(chunk)) = self.frame(&mut body).await {
            body.buffered.push_back(chunk);
        }
        body.error.is_none()
    }

    fn discard(&self) {
        self.discard.cancel();
        if let Ok(mut body) = self.body.try_lock() {
            body.incoming = None;
            body.buffered.clear();
        }
    }
}

struct Download {
    buffered: Option<Bytes>,
    exact: bool,
    chunks: Option<mpsc::Receiver<Chunk>>,
    _closed: Option<CloseGuard>,
}

impl Body for Download {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Chunk>> {
        if let Some(data) = self.buffered.take() {
            return Poll::Ready((!data.is_empty()).then(|| Ok(Frame::data(data))));
        }
        match &mut self.chunks {
            Some(chunks) => chunks.poll_recv(cx),
            None => Poll::Ready(None),
        }
    }

    fn is_end_stream(&self) -> bool {
        self.buffered.is_none() && self.chunks.is_none()
    }

    fn size_hint(&self) -> SizeHint {
        if let Some(data) = &self.buffered
            && self.exact
        {
            SizeHint::with_exact(data.len() as u64)
        } else if self.is_end_stream() {
            SizeHint::with_exact(0)
        } else {
            SizeHint::default()
        }
    }
}

fn empty(status: StatusCode) -> Response<Download> {
    let mut response = Response::new(Download {
        buffered: None,
        exact: false,
        chunks: None,
        _closed: None,
    });
    *response.status_mut() = status;
    response
}

fn request_url(parts: &hyper::http::request::Parts, address: SocketAddr) -> Option<String> {
    let header = parts.headers.get(HOST).and_then(|value| {
        hyper::http::uri::Authority::from_maybe_shared(Bytes::copy_from_slice(value.as_bytes()))
            .ok()
    });
    let authority = parts.uri.authority().or(header.as_ref());
    let path = parts
        .uri
        .path_and_query()
        .map_or("/", |value| value.as_str());
    let path = if path == "*" { "/" } else { path };
    Some(match authority {
        Some(authority) if !authority.as_str().contains('@') => format!("http://{authority}{path}"),
        Some(_) => return None,
        None => format!("http://{address}{path}"),
    })
}

async fn exchange(
    request: Request<Incoming>,
    address: SocketAddr,
    incoming: mpsc::Sender<Exchange>,
    disconnected: CancellationToken,
    read_eof: CancellationToken,
) -> Result<Response<Download>, Infallible> {
    let (parts, body) = request.into_parts();
    if parts.method == Method::CONNECT {
        return Ok(empty(StatusCode::NOT_IMPLEMENTED));
    }
    let Some(url) = request_url(&parts, address) else {
        return Ok(empty(StatusCode::BAD_REQUEST));
    };
    let Ok(url) = url::Url::parse(&url) else {
        return Ok(empty(StatusCode::INTERNAL_SERVER_ERROR));
    };
    if !url.username().is_empty() || url.password().is_some_and(|password| !password.is_empty()) {
        return Ok(empty(StatusCode::INTERNAL_SERVER_ERROR));
    }
    let upload = (!matches!(parts.method, Method::GET | Method::HEAD) && !body.is_end_stream())
        .then(|| {
            Arc::new(Upload {
                body: Mutex::new(UploadBody {
                    incoming: Some(body),
                    ..UploadBody::default()
                }),
                discard: CancellationToken::new(),
                disconnected: disconnected.clone(),
            })
        });
    let (send, recv) = oneshot::channel();
    let closed = Arc::new(SyncMutex::new(CloseState::Pending));
    let upload_guard = upload.as_ref().map(|upload| {
        let upload = upload.clone();
        let closed = CancellationToken::new();
        let guard = closed.clone().drop_guard();
        let disconnected = disconnected.clone();
        let closed = closed.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = closed.cancelled() => {}
                _ = read_eof.cancelled() => {
                    if !upload.complete_at_eof().await {
                        disconnected.cancel();
                    }
                }
            }
        });
        guard
    });
    let guard = CloseGuard {
        state: closed.clone(),
        _upload: upload_guard,
    };
    let exchange = Exchange {
        url: url.into(),
        method: parts.method,
        headers: parts.headers,
        upload,
        head: Some(send),
        download: None,
        closed,
        disconnected,
    };
    if incoming.send(exchange).await.is_err() {
        return Ok(empty(StatusCode::SERVICE_UNAVAILABLE));
    }
    let Ok(mut response) = recv.await else {
        return Ok(empty(StatusCode::INTERNAL_SERVER_ERROR));
    };
    response.body_mut()._closed = Some(guard);
    Ok(response)
}

#[cfg(unix)]
async fn peer_error(socket: std::net::TcpStream, read_eof: CancellationToken) -> io::Result<()> {
    use tokio::io::unix::AsyncFd;

    // SAFETY: this registration owns the cloned socket and its descriptor cannot change.
    let interest = Interest::READABLE | Interest::ERROR;
    let socket = unsafe { AsyncFd::register_with_interest(socket, interest)? };
    loop {
        let mut event = socket.ready(interest).await?;
        if event.ready().is_error() {
            return Ok(());
        }
        if event.ready().is_read_closed() {
            read_eof.cancel();
            let _event = socket.ready(Interest::ERROR).await?;
            return Ok(());
        }
        event.clear_ready();
    }
}

#[cfg(not(unix))]
async fn peer_error(socket: std::net::TcpStream, read_eof: CancellationToken) -> io::Result<()> {
    let socket = tokio::net::TcpStream::from_std(socket)?;
    loop {
        let ready = socket
            .ready(Interest::READABLE | Interest::WRITABLE | Interest::ERROR)
            .await?;
        if ready.is_write_closed() || ready.is_error() {
            return Ok(());
        }
        if ready.is_read_closed() {
            read_eof.cancel();
        }
        // Writable readiness stays cached, but a write-side failure can arrive separately.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

fn connection_sockets(
    stream: tokio::net::TcpStream,
) -> io::Result<(tokio::net::TcpStream, std::net::TcpStream)> {
    stream.set_nodelay(true)?;
    let socket = stream.into_std()?;
    let peer = socket.try_clone()?;
    Ok((tokio::net::TcpStream::from_std(socket)?, peer))
}

async fn serve_connection(
    stream: tokio::net::TcpStream,
    address: SocketAddr,
    stop: CancellationToken,
    incoming: mpsc::Sender<Exchange>,
) -> io::Result<()> {
    let (stream, peer) = connection_sockets(stream)?;
    let disconnected = CancellationToken::new();
    let peer_state = disconnected.clone();
    let read_eof = CancellationToken::new();
    let request_eof = read_eof.clone();
    let service = service_fn(move |request| {
        exchange(
            request,
            address,
            incoming.clone(),
            peer_state.clone(),
            request_eof.clone(),
        )
    });
    let mut builder = http1::Builder::new();
    builder.half_close(true).timer(TokioTimer::new());
    let connection = builder.serve_connection(TokioIo::new(stream), service);
    tokio::pin!(connection);
    let serve = async {
        tokio::select! {
            _ = stop.cancelled() => {
                connection.as_mut().graceful_shutdown();
                connection.await
            }
            result = &mut connection => result,
        }
    };
    let watch = async {
        if peer_error(peer, read_eof).await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    // Hyper can stop polling reads when the application hasn't pulled the request body.
    let result = tokio::select! {
        result = serve => result.map_err(io::Error::other),
        _ = watch => {
            disconnected.cancel();
            Ok(())
        }
        _ = disconnected.cancelled() => Ok(()),
    };
    if result.is_err() {
        disconnected.cancel();
    }
    result
}

async fn listen(
    listener: TcpListener,
    address: SocketAddr,
    stop: CancellationToken,
    incoming: mpsc::Sender<Exchange>,
) -> io::Result<()> {
    let listener = tokio::net::TcpListener::from_std(listener)?;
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
                connections.spawn(serve_connection(stream, address, stop.clone(), incoming.clone()));
            }
        }
    };
    drop(listener);
    stop.cancel();
    while connections.join_next().await.is_some() {}
    result
}

fn finish_listener<'s>(
    scope: &mut PinScope<'s, '_>,
    (id, result): (u64, io::Result<()>),
) -> Settled<'s> {
    scope
        .get_slot_mut::<Runtime>()?
        .servers
        .listeners
        .remove(&id);
    Some(match result {
        Ok(()) => Ok(v8::undefined(scope).into()),
        Err(error) => Err(exception(scope, &error.to_string())),
    })
}

fn request_info<'s>(scope: &mut PinScope<'s, '_>, exchange: Exchange) -> Option<Local<'s, Value>> {
    let url = js_string(scope, &exchange.url);
    let method = js_string(scope, exchange.method.as_str());
    let upload = v8::Boolean::new(scope, exchange.upload.is_some()).into();
    let pairs = exchange
        .headers
        .iter()
        .map(|(name, value)| {
            let name = js_string(scope, name.as_str());
            let value =
                v8::String::new_from_one_byte(scope, value.as_bytes(), v8::NewStringType::Normal)?;
            Some(v8::Array::new_with_elements(scope, &[name, value.into()]).into())
        })
        .collect::<Option<Vec<_>>>()?;
    let pairs = v8::Array::new_with_elements(scope, &pairs).into();
    let servers = &mut scope.get_slot_mut::<Runtime>()?.servers;
    let id = servers.next_id();
    servers.exchanges.insert(id, exchange);
    let id = v8::BigInt::new_from_u64(scope, id).into();
    Some(v8::Array::new_with_elements(scope, &[id, url, method, pairs, upload]).into())
}

fn finish_exchanges<'s>(scope: &mut PinScope<'s, '_>, exchanges: Vec<Exchange>) -> Settled<'s> {
    if exchanges.is_empty() {
        return Some(Ok(v8::null(scope).into()));
    }
    let requests = exchanges
        .into_iter()
        .map(|exchange| request_info(scope, exchange))
        .collect::<Option<Vec<_>>>()?;
    Some(Ok(v8::Array::new_with_elements(scope, &requests).into()))
}

fn finish_closed<'s>(scope: &mut PinScope<'s, '_>, id: u64) -> Settled<'s> {
    let exchange = scope
        .get_slot_mut::<Runtime>()?
        .servers
        .exchanges
        .remove(&id)?;
    let disconnected = exchange.disconnected.is_cancelled();
    if let Some(upload) = exchange.upload {
        upload.discard();
    }
    Some(Ok(v8::Boolean::new(scope, disconnected).into()))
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
    let create = || -> io::Result<_> {
        let listener = TcpListener::bind((hostname.as_str(), port))?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        Ok((listener, address))
    };
    let (listener, address) = match create() {
        Ok(listener) => listener,
        Err(error) => return Some(throw_error(scope, &error.to_string())),
    };
    let resolver = v8::PromiseResolver::new(scope)?;
    let promise = resolver.get_promise(scope).into();
    let resolver = Global::new(scope, resolver);
    let runtime = scope.get_slot_mut::<Runtime>()?;
    let id = runtime.servers.next_id();
    let stop = CancellationToken::new();
    let (send, recv) = mpsc::channel(32);
    runtime.servers.listeners.insert(
        id,
        Listener {
            stop: stop.clone(),
            incoming: Arc::new(Mutex::new(recv)),
        },
    );
    runtime.io.submit(
        resolver,
        async move { (id, listen(listener, address, stop, send).await) },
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
        let exact = !response.headers().contains_key(CONTENT_LENGTH);
        let download = response.body_mut();
        download.buffered = Some(bytes(scope, body)?.into());
        download.exact = exact;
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
            let incoming = runtime
                .servers
                .listeners
                .get(&id)
                .map(|listener| listener.incoming.clone());
            runtime.io.submit(
                resolver,
                async move {
                    let mut exchanges = Vec::new();
                    if let Some(incoming) = incoming {
                        incoming
                            .lock()
                            .await
                            .recv_many(&mut exchanges, REQUEST_BATCH_SIZE)
                            .await;
                    }
                    exchanges
                },
                finish_exchanges,
            );
        }
        "closed" => {
            let exchange = exchange?;
            let (_, complete) = runtime.io.defer(resolver, true, finish_closed);
            let mut state = exchange.closed.lock().unwrap();
            if matches!(*state, CloseState::Closed) {
                complete(id);
            } else {
                *state = CloseState::Waiting(Box::new(move || complete(id)));
            }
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
                        Some(sender) => sender.send(Ok(Frame::data(data.into()))).await.is_ok(),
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
        Arc, CancellationToken, Listener, Mutex, Servers, Upload, UploadBody, connection_sockets,
        mpsc,
    };

    #[tokio::test]
    async fn accepted_http_connection_uses_tcp_nodelay() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let _client = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (accepted, _) = listener.accept().await.unwrap();
        let (stream, _peer) = connection_sockets(accepted).unwrap();
        assert!(stream.nodelay().unwrap());
    }

    #[tokio::test]
    async fn upload_read_rejects_after_eof_watcher_observes_failure() {
        let upload = Upload {
            body: Mutex::new(UploadBody {
                error: Some("unexpected EOF".into()),
                ..UploadBody::default()
            }),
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
        servers.listeners.insert(
            0,
            Listener {
                stop: CancellationToken::new(),
                incoming: Arc::new(Mutex::new(incoming)),
            },
        );
        servers.next = u64::MAX;
        assert_eq!(servers.next_id(), u64::MAX);
        assert_eq!(servers.next_id(), 1);
    }
}
