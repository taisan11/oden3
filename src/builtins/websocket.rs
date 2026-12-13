use super::{
    socket::TcpTransport,
    tls::{Handshake, TlsIo},
};
use crate::{
    Runtime,
    host::{byte_array, bytes, string},
    js_string,
};
use shiguredo_websocket::{
    ClientConnectionOptions, CloseCode, ConnectionEvent, ConnectionOutput, Frame, Opcode,
    RandomSource, ServerConnectionOptions, TimerId, Timestamp, WebSocketClientConnection,
    WebSocketServerConnection,
};
use std::{
    borrow::Cow,
    collections::HashMap,
    io,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    time::Duration,
};
use tokio::{
    net::TcpStream,
    sync::{Mutex, mpsc},
    time::{Instant, timeout},
};
use tokio_util::sync::CancellationToken;
use v8::{Global, Local, PinScope, Value};

struct SecureRandom;

fn random<const N: usize>() -> [u8; N] {
    let mut data = [0; N];
    getrandom::fill(&mut data).expect("WebSocket requires system randomness");
    data
}

impl RandomSource for SecureRandom {
    fn masking_key(&mut self) -> [u8; 4] {
        random()
    }

    fn nonce(&mut self) -> [u8; 16] {
        random()
    }
}

enum Connection {
    Client(WebSocketClientConnection<SecureRandom>),
    Server(WebSocketServerConnection),
}

macro_rules! codec {
    ($connection:expr, $method:ident($($arg:expr),*)) => {
        match $connection {
            Connection::Client(conn) => conn.$method($($arg),*),
            Connection::Server(conn) => conn.$method($($arg),*),
        }
    };
}

enum Transport {
    Tcp(Arc<TcpStream>),
    Tls(Box<TlsIo>),
}

impl Transport {
    async fn read<'a>(&self, buffer: &'a mut [u8]) -> io::Result<Option<Cow<'a, [u8]>>> {
        match self {
            Self::Tls(io) => Ok(io.read().await?.map(Cow::Owned)),
            Self::Tcp(stream) => loop {
                match stream.try_read(buffer) {
                    Ok(0) => return Ok(None),
                    Ok(n) => return Ok(Some(Cow::Borrowed(&buffer[..n]))),
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        stream.readable().await?;
                    }
                    Err(error) => return Err(error),
                }
            },
        }
    }

    async fn write(&self, mut data: &[u8]) -> io::Result<()> {
        match self {
            Self::Tls(io) => io.write_all(data).await,
            Self::Tcp(stream) => {
                while !data.is_empty() {
                    match stream.try_write(data) {
                        Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                        Ok(n) => data = &data[n..],
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            stream.writable().await?;
                        }
                        Err(error) => return Err(error),
                    }
                }
                Ok(())
            }
        }
    }

    async fn flush_frames(&self, data: &[u8]) -> io::Result<()> {
        let data = if let Self::Tcp(stream) = self {
            match stream.try_write(data) {
                Ok(n) if n == data.len() => return Ok(()),
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => &data[n..],
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => data,
                Err(error) => return Err(error),
            }
        } else {
            data
        };
        timeout(Duration::from_secs(30), self.write(data)).await?
    }
}

enum Command {
    Text(String),
    Binary(Vec<u8>),
    Close(u16, String),
}

impl Command {
    fn send_message(&self, conn: &mut Connection) -> io::Result<Option<usize>> {
        match self {
            Self::Text(text) => {
                codec!(conn, send_text(text)).map_err(io::Error::other)?;
                Ok(Some(text.len()))
            }
            Self::Binary(data) => {
                codec!(conn, send_binary(data)).map_err(io::Error::other)?;
                Ok(Some(data.len()))
            }
            Self::Close(..) => Ok(None),
        }
    }
}

enum Event {
    Open(String, String),
    Text(String),
    Binary(Vec<u8>),
    Close(u16, String, bool),
    Sent(usize),
    Drain,
}

const DRAIN: usize = 1 << (usize::BITS - 1);
const HIGH_WATER_MARK: usize = 64 * 1024;

struct Socket {
    send: mpsc::UnboundedSender<Command>,
    events: Arc<Mutex<mpsc::Receiver<Event>>>,
    abort: CancellationToken,
    buffered: Option<Arc<AtomicUsize>>,
}

#[derive(Default)]
pub struct Sockets {
    next: u32,
    entries: HashMap<u32, Socket>,
}

pub(super) struct Driver {
    commands: mpsc::UnboundedReceiver<Command>,
    events: mpsc::Sender<Event>,
    abort: CancellationToken,
    buffered: Option<Arc<AtomicUsize>>,
}

impl Sockets {
    pub(super) fn unregister(&mut self, id: u32) {
        self.entries.remove(&id);
    }

    pub(super) fn register(&mut self, server: bool) -> (u32, Driver) {
        while self.entries.contains_key(&self.next) {
            self.next = self.next.wrapping_add(1);
        }
        let id = self.next;
        self.next = self.next.wrapping_add(1);
        let (send, commands) = mpsc::unbounded_channel();
        let (events, receive) = mpsc::channel(32);
        let abort = CancellationToken::new();
        let buffered = server.then(|| Arc::new(AtomicUsize::new(0)));
        self.entries.insert(
            id,
            Socket {
                send,
                events: Arc::new(Mutex::new(receive)),
                abort: abort.clone(),
                buffered: buffered.clone(),
            },
        );
        (
            id,
            Driver {
                commands,
                events,
                abort,
                buffered,
            },
        )
    }
}

impl Driver {
    async fn drive(
        &mut self,
        mut conn: Connection,
        transport: Transport,
        prefix: Vec<u8>,
        require_protocol: bool,
    ) -> io::Result<()> {
        let start = Instant::now();
        let mut timers = HashMap::new();
        let mut buffer = [0; 8192];
        let mut close = None;
        let mut sent = None;
        let mut opening = true;
        let mut empty_close = false;
        let mut pending = None;
        let mut input = (!prefix.is_empty()).then_some(prefix);
        loop {
            let mut done = false;
            let mut frames: Option<Vec<u8>> = None;
            while let Some(output) = codec!(&mut conn, poll_output()) {
                match output {
                    ConnectionOutput::SendData(data) => {
                        if !empty_close || data[0] & 0x0f != Opcode::Close.as_u8() {
                            if let Some(frames) = &mut frames {
                                frames.extend_from_slice(&data);
                            } else {
                                frames = Some(data);
                            }
                        }
                    }
                    ConnectionOutput::SetTimer {
                        id,
                        duration_millis,
                    } => {
                        timers.insert(id, Instant::now() + Duration::from_millis(duration_millis));
                    }
                    ConnectionOutput::ClearTimer { id } => {
                        timers.remove(&id);
                    }
                    ConnectionOutput::CloseConnection => done = true,
                }
            }
            if let Some(frames) = frames {
                transport.flush_frames(&frames).await?;
            }
            if let Some(size) = sent.take() {
                if let Some(buffered) = &self.buffered {
                    let next = buffered.load(Relaxed) - size;
                    if next == DRAIN {
                        buffered.store(0, Relaxed);
                        self.emit(Event::Drain).await?;
                    } else {
                        buffered.store(next, Relaxed);
                    }
                } else {
                    self.emit(Event::Sent(size)).await?;
                }
            }
            while let Some(event) = codec!(&mut conn, poll_event()) {
                match event {
                    ConnectionEvent::Connected {
                        protocol,
                        extensions,
                    } => {
                        if require_protocol && protocol.is_none() {
                            return Err(io::ErrorKind::InvalidData.into());
                        }
                        opening = false;
                        self.emit(Event::Open(
                            protocol.unwrap_or_default(),
                            extensions.join(", "),
                        ))
                        .await?;
                    }
                    ConnectionEvent::TextMessage(text) => self.emit(Event::Text(text)).await?,
                    ConnectionEvent::BinaryMessage(data) => self.emit(Event::Binary(data)).await?,
                    ConnectionEvent::Close { code, reason } => {
                        close = Some((code.map_or(1005, CloseCode::as_u16), reason));
                    }
                    _ => {}
                }
            }
            if done {
                if let Transport::Tls(io) = transport {
                    let _ = io.shutdown().await;
                }
                if let Some((code, reason)) = close {
                    return self.emit(Event::Close(code, reason, true)).await;
                }
                break;
            }
            let data = if let Some(bytes) = input.take() {
                Some(Cow::Owned(bytes))
            } else {
                let timer = timers
                    .iter()
                    .min_by_key(|(_, at)| *at)
                    .map(|(&id, &at)| (id, at));
                tokio::select! {
                    data = transport.read(&mut buffer) => data?,
                    _ = tokio::time::sleep_until(start + Duration::from_secs(30)), if opening => break,
                    command = next_command(&mut pending, &mut self.commands) => {
                        match command {
                            Some(Command::Close(code, reason)) => {
                                if code == 1005 {
                                    let frame = Frame::close(None, "").map_err(io::Error::other)?;
                                    let data = frame.encode(SecureRandom.masking_key());
                                    timeout(Duration::from_secs(5), transport.write(&data)).await??;
                                    empty_close = true;
                                    timers.insert(TimerId::CloseTimeout, Instant::now() + Duration::from_secs(5));
                                } else {
                                    codec!(&mut conn, close(CloseCode::new(code), &reason)).map_err(io::Error::other)?;
                                }
                            }
                            None => break,
                            Some(command) => {
                                let mut size = command.send_message(&mut conn)?.unwrap();
                                if self.buffered.is_some() {
                                    for _ in 1..16 {
                                        if size >= HIGH_WATER_MARK { break; }
                                        let Ok(command) = self.commands.try_recv() else { break };
                                        if let Some(extra) = command.send_message(&mut conn)? {
                                            size += extra;
                                        } else {
                                            pending = Some(command);
                                            break;
                                        }
                                    }
                                }
                                sent = Some(size);
                            }
                        }
                        continue;
                    }
                    id = wait_timer(timer) => {
                        timers.remove(&id);
                        if empty_close && id == TimerId::CloseTimeout { break; }
                        codec!(&mut conn, handle_timer(id)).map_err(io::Error::other)?;
                        continue;
                    }
                }
            };
            let Some(data) = data else { break };
            let result = match &mut conn {
                Connection::Client(conn) => conn.feed_recv_buf(
                    &data,
                    Timestamp::from_millis(start.elapsed().as_millis() as u64),
                ),
                Connection::Server(conn) => conn.feed_recv_buf(&data),
            };
            if result.is_err() {
                while let Some(output) = codec!(&mut conn, poll_output()) {
                    if let ConnectionOutput::SendData(data) = output {
                        transport.write(&data).await?;
                    }
                }
                break;
            }
        }
        Err(io::ErrorKind::UnexpectedEof.into())
    }

    async fn emit(&self, event: Event) -> io::Result<()> {
        self.events
            .send(event)
            .await
            .map_err(|_| io::ErrorKind::BrokenPipe.into())
    }

    async fn client(mut self, url: url::Url, protocols: Vec<String>) {
        let abort = self.abort.clone();
        let require_protocol = !protocols.is_empty();
        let result = tokio::select! {
            _ = abort.cancelled() => return,
            result = self.connect(url, protocols) => result,
        };
        if let Ok((conn, transport)) = result {
            tokio::select! {
                _ = abort.cancelled() => {},
                _ = self.drive(Connection::Client(conn), transport, Vec::new(), require_protocol) => {},
            }
        }
    }

    async fn connect(
        &self,
        url: url::Url,
        protocols: Vec<String>,
    ) -> io::Result<(WebSocketClientConnection<SecureRandom>, Transport)> {
        let host = url.host_str().ok_or(io::ErrorKind::InvalidInput)?;
        let hostname = host.trim_start_matches('[').trim_end_matches(']');
        let port = url
            .port_or_known_default()
            .ok_or(io::ErrorKind::InvalidInput)?;
        let stream = timeout(Duration::from_secs(30), async {
            let stream = TcpStream::connect((hostname, port)).await?;
            stream.set_nodelay(true)?;
            if url.scheme() == "wss" {
                let tls = Handshake::websocket(hostname).map_err(io::Error::other)?;
                let (io, _) = tls.run(TcpTransport::new(stream), Vec::new()).await?;
                Ok::<_, io::Error>(Transport::Tls(Box::new(io)))
            } else {
                Ok(Transport::Tcp(Arc::new(stream)))
            }
        })
        .await??;
        let authority = url
            .port()
            .map_or_else(|| host.to_owned(), |port| format!("{host}:{port}"));
        let path = &url[url::Position::BeforePath..];
        let mut options = ClientConnectionOptions::new(&authority, path).origin("null");
        for protocol in &protocols {
            options = options.protocol(protocol);
        }
        let mut conn = WebSocketClientConnection::new(options, SecureRandom);
        conn.connect().map_err(io::Error::other)?;
        Ok((conn, stream))
    }

    pub(super) async fn server(
        mut self,
        conn: WebSocketServerConnection,
        stream: Arc<TcpStream>,
        prefix: Vec<u8>,
        stop: &CancellationToken,
    ) {
        let abort = self.abort.clone();
        tokio::select! {
            _ = stop.cancelled() => {},
            _ = abort.cancelled() => {},
            _ = self.drive(Connection::Server(conn), Transport::Tcp(stream), prefix, false) => {},
        }
    }
}

async fn next_command(
    pending: &mut Option<Command>,
    commands: &mut mpsc::UnboundedReceiver<Command>,
) -> Option<Command> {
    if pending.is_some() {
        pending.take()
    } else {
        commands.recv().await
    }
}

async fn wait_timer(timer: Option<(TimerId, Instant)>) -> TimerId {
    if let Some((id, at)) = timer {
        tokio::time::sleep_until(at).await;
        id
    } else {
        std::future::pending().await
    }
}

pub(super) fn upgrade(head: &[u8]) -> Option<WebSocketServerConnection> {
    let mut conn = WebSocketServerConnection::new(ServerConnectionOptions::new());
    conn.feed_recv_buf(head).ok()?;
    conn.accept_handshake_auto().ok()?;
    Some(conn)
}

fn finish_event<'s>(
    scope: &mut PinScope<'s, '_>,
    (id, event): (u32, Option<Event>),
) -> Option<Result<Local<'s, Value>, Local<'s, Value>>> {
    let values = match event {
        Some(Event::Open(protocol, extensions)) => vec![
            js_string(scope, "open"),
            js_string(scope, &protocol),
            js_string(scope, &extensions),
        ],
        Some(Event::Text(text)) => vec![js_string(scope, "text"), js_string(scope, &text)],
        Some(Event::Binary(data)) => vec![js_string(scope, "binary"), byte_array(scope, data)?],
        Some(Event::Sent(size)) => vec![
            js_string(scope, "sent"),
            v8::Number::new(scope, size as f64).into(),
        ],
        Some(Event::Drain) => vec![js_string(scope, "drain")],
        close => {
            scope
                .get_slot_mut::<Runtime>()?
                .websockets
                .entries
                .remove(&id);
            let (code, reason, clean) = match close {
                Some(Event::Close(code, reason, clean)) => (code, reason, clean),
                _ => (1006, String::new(), false),
            };
            vec![
                js_string(scope, "close"),
                v8::Integer::new(scope, code.into()).into(),
                js_string(scope, &reason),
                v8::Boolean::new(scope, clean).into(),
            ]
        }
    };
    Some(Ok(v8::Array::new_with_elements(scope, &values).into()))
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let op = string(scope, args.get(1))?;
    if op == "connect" {
        let url = url::Url::parse(&string(scope, args.get(2))?).ok()?;
        let array = Local::<v8::Array>::try_from(args.get(3)).ok()?;
        let mut protocols = Vec::new();
        for index in 0..array.length() {
            let value = array.get_index(scope, index)?;
            protocols.push(string(scope, value)?);
        }
        let runtime = scope.get_slot_mut::<Runtime>()?;
        let (id, driver) = runtime.websockets.register(false);
        runtime.io.handle().spawn(driver.client(url, protocols));
        return Some(v8::Integer::new_from_unsigned(scope, id).into());
    }
    let id = args.get(2).uint32_value(scope)?;
    if op == "next" {
        let events = scope
            .get_slot::<Runtime>()?
            .websockets
            .entries
            .get(&id)?
            .events
            .clone();
        let ready = events
            .try_lock()
            .ok()
            .and_then(|mut events| match events.try_recv() {
                Ok(event) => Some(Some(event)),
                Err(mpsc::error::TryRecvError::Disconnected) => Some(None),
                Err(mpsc::error::TryRecvError::Empty) => None,
            });
        if let Some(event) = ready {
            return finish_event(scope, (id, event))?.ok();
        }
        let resolver = v8::PromiseResolver::new(scope)?;
        let promise = resolver.get_promise(scope).into();
        let resolver = Global::new(scope, resolver);
        scope.get_slot_mut::<Runtime>()?.io.submit(
            resolver,
            async move { (id, events.lock().await.recv().await) },
            finish_event,
        );
        return Some(promise);
    }
    let command = match op.as_str() {
        "text" => Some(Command::Text(string(scope, args.get(3))?)),
        "binary" => Some(Command::Binary(bytes(scope, args.get(3))?)),
        "close" => Some(Command::Close(
            args.get(3).uint32_value(scope)? as u16,
            string(scope, args.get(4))?,
        )),
        "abort" | "buffered" => None,
        _ => return None,
    };
    let socket = scope
        .get_slot_mut::<Runtime>()?
        .websockets
        .entries
        .get(&id)?;
    if op == "buffered" {
        let amount = socket.buffered.as_ref()?.load(Relaxed) & !DRAIN;
        return Some(v8::Number::new(scope, amount as f64).into());
    }
    let ok = if let Some(command) = command {
        if let Some(buffered) = &socket.buffered {
            let size = match &command {
                Command::Text(text) => Some(text.len()),
                Command::Binary(data) => Some(data.len()),
                Command::Close(..) => None,
            };
            if let Some(size) = size {
                let sent = if socket.send.send(command).is_ok() {
                    // The isolate and its I/O runtime run on the same thread.
                    let mut total = buffered.load(Relaxed) + size;
                    if total >= HIGH_WATER_MARK {
                        total |= DRAIN;
                    }
                    buffered.store(total, Relaxed);
                    if total & DRAIN != 0 {
                        -1.0
                    } else {
                        size as f64
                    }
                } else {
                    0.0
                };
                return Some(v8::Number::new(scope, sent).into());
            }
        }
        socket.send.send(command).is_ok()
    } else {
        socket.abort.cancel();
        true
    };
    Some(v8::Boolean::new(scope, ok).into())
}
