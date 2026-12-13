use super::net::Transport;
use crate::{
    Runtime,
    host::{byte_array, bytes, string},
    js_string, throw_error,
};
use shiguredo_http2::{
    CONNECTION_PREFACE_LEN, Connection, ErrorCode, Event, FrameType, HeaderField, Limits, StreamId,
    frame::{FRAME_HEADER_SIZE, decoder::decode_header},
    settings::DEFAULT_MAX_FRAME_SIZE,
};
use std::{collections::HashMap, io, sync::Arc};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use v8::{Global, Local, PinScope, Value};

pub(super) type Headers = Vec<HeaderField>;
type Reply<T> = oneshot::Sender<io::Result<T>>;
const CHUNK_SIZE: usize = 16 * 1024;

pub(super) enum Incoming {
    Headers(StreamId, Headers, bool),
    Data(StreamId, BodyChunk, bool),
    Trailers(StreamId, Headers),
    Reset(StreamId, ErrorCode),
    Closed(StreamId),
    Goaway(StreamId, ErrorCode, Vec<u8>),
}

pub(super) struct BodyChunk {
    pub(super) bytes: Vec<u8>,
    credit: Option<(mpsc::UnboundedSender<Credit>, Credit)>,
}

impl Drop for BodyChunk {
    fn drop(&mut self) {
        if let Some((tx, credit)) = self.credit.take() {
            let _ = tx.send(credit);
        }
    }
}

struct Credit(StreamId, u32);

enum Command {
    Open(Headers, bool, Reply<StreamId>),
    Respond(StreamId, Headers, bool, Reply<()>),
    Data(StreamId, Vec<u8>, bool, Reply<()>),
    Trailers(StreamId, Headers, Reply<()>),
    Reset(StreamId, ErrorCode),
    Goaway(ErrorCode, Vec<u8>),
}

#[derive(Clone)]
pub(super) struct Session {
    send: mpsc::Sender<Command>,
}

fn closed() -> io::Error {
    io::Error::new(
        io::ErrorKind::BrokenPipe,
        "HTTP/2 session or stream is closed",
    )
}

impl Session {
    async fn call<T>(&self, make: impl FnOnce(Reply<T>) -> Command) -> io::Result<T> {
        let (tx, rx) = oneshot::channel();
        self.send.send(make(tx)).await.map_err(|_| closed())?;
        rx.await.map_err(|_| closed())?
    }

    pub(super) async fn open(&self, headers: Headers, end: bool) -> io::Result<StreamId> {
        self.call(|reply| Command::Open(headers, end, reply)).await
    }

    pub(super) async fn respond(
        &self,
        id: StreamId,
        headers: Headers,
        end: bool,
    ) -> io::Result<()> {
        self.call(|reply| Command::Respond(id, headers, end, reply))
            .await
    }

    pub(super) async fn data(&self, id: StreamId, data: Vec<u8>, end: bool) -> io::Result<()> {
        if data.len() <= CHUNK_SIZE {
            return self.call(|reply| Command::Data(id, data, end, reply)).await;
        }
        let mut remaining = data.len();
        for chunk in data.chunks(CHUNK_SIZE) {
            remaining -= chunk.len();
            self.call(|reply| Command::Data(id, chunk.to_vec(), end && remaining == 0, reply))
                .await?;
        }
        Ok(())
    }

    pub(super) async fn trailers(&self, id: StreamId, headers: Headers) -> io::Result<()> {
        self.call(|reply| Command::Trailers(id, headers, reply))
            .await
    }

    pub(super) async fn reset(&self, id: StreamId, code: ErrorCode) {
        let _ = self.send.send(Command::Reset(id, code)).await;
    }

    pub(super) async fn goaway(&self, code: ErrorCode, data: Vec<u8>) {
        let _ = self.send.send(Command::Goaway(code, data)).await;
    }
}

pub(super) struct Driver {
    codec: Connection,
    transport: Transport,
    from_app: mpsc::Receiver<Command>,
    to_app: mpsc::Sender<Incoming>,
    credit_tx: mpsc::UnboundedSender<Credit>,
    credit_rx: mpsc::UnboundedReceiver<Credit>,
    pending: HashMap<u32, Reply<()>>,
    receiving: HashMap<u32, StreamId>,
    server: bool,
    wire: Vec<u8>,
    preface: usize,
    closing: bool,
}

impl Driver {
    pub(super) fn new(
        transport: Transport,
        server: bool,
    ) -> (Self, Session, mpsc::Receiver<Incoming>) {
        let codec = Connection::new(
            if server {
                shiguredo_http2::Role::Server
            } else {
                shiguredo_http2::Role::Client
            },
            Limits::default(),
        );
        let (send, from_app) = mpsc::channel(64);
        let (to_app, events) = mpsc::channel(128);
        let (credit_tx, credit_rx) = mpsc::unbounded_channel();
        (
            Self {
                codec,
                transport,
                from_app,
                to_app,
                credit_tx,
                credit_rx,
                pending: HashMap::new(),
                receiving: HashMap::new(),
                wire: Vec::new(),
                preface: if server { CONNECTION_PREFACE_LEN } else { 0 },
                server,
                closing: false,
            },
            Session { send },
            events,
        )
    }

    pub(super) async fn run(mut self, stop: CancellationToken, prefix: Vec<u8>) -> io::Result<()> {
        self.codec.initiate().map_err(io::Error::other)?;
        let result = self.drive(prefix, &stop).await;
        if let Some(output) = self.codec.poll_output() {
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(1),
                self.transport.write(&output),
            )
            .await;
        }
        result
    }

    async fn drive(&mut self, prefix: Vec<u8>, stop: &CancellationToken) -> io::Result<()> {
        if !prefix.is_empty() {
            self.receive(&prefix).await?;
        }
        loop {
            if let Some(output) = self.codec.poll_output() {
                self.transport.write(&output).await?;
            }
            if self.closing && self.receiving.is_empty() {
                self.transport.shutdown().await?;
                return Ok(());
            }
            tokio::select! {
                _ = stop.cancelled(), if !self.closing => {
                    self.codec.send_goaway(ErrorCode::NoError, Vec::new()).map_err(io::Error::other)?;
                    self.closing = true;
                }
                data = self.transport.read() => {
                    let Some(data) = data? else { return Ok(()) };
                    self.receive(&data).await?;
                }
                Some(credit) = self.credit_rx.recv() => self.restore(credit)?,
                command = self.from_app.recv() => {
                    let Some(command) = command else { return Ok(()) };
                    self.command(command)?;
                    self.events(0).await?;
                    self.settle_writes();
                }
            }
        }
    }

    fn command(&mut self, command: Command) -> io::Result<()> {
        match command {
            Command::Open(headers, end, reply) => {
                let result = if self.closing {
                    Err(closed())
                } else {
                    self.codec
                        .start_stream(headers, end)
                        .map_err(io::Error::other)
                };
                if let Ok(id) = result {
                    self.receiving.insert(id.as_u32(), id);
                }
                let _ = reply.send(result);
            }
            Command::Respond(id, headers, end, reply) => {
                let _ = reply.send(
                    self.codec
                        .send_response(id, headers, end)
                        .map_err(io::Error::other),
                );
            }
            Command::Data(id, data, end, reply) => {
                let sid = id.as_u32();
                if !self.server && !self.receiving.contains_key(&sid) {
                    // The close/reset event ends the JS stream; a racing write must not
                    // discard the incoming response before that event is delivered.
                    let _ = reply.send(Ok(()));
                    return Ok(());
                }
                let result = if self.pending.contains_key(&sid) {
                    Err(io::Error::other(
                        "HTTP/2 stream already has a pending write",
                    ))
                } else {
                    self.codec
                        .send_data(id, data, end)
                        .map_err(io::Error::other)
                };
                if result.is_ok() && self.codec.has_pending_send_data(id) {
                    self.pending.insert(sid, reply);
                } else {
                    let _ = reply.send(result);
                }
            }
            Command::Trailers(id, headers, reply) => {
                let _ = reply.send(
                    self.codec
                        .send_trailers(id, headers)
                        .map_err(io::Error::other),
                );
            }
            Command::Reset(id, code) => {
                let _ = self.codec.reset_stream(id, code);
            }
            Command::Goaway(code, data) => {
                self.codec
                    .send_goaway(code, data)
                    .map_err(io::Error::other)?;
                self.closing = true;
            }
        }
        Ok(())
    }

    fn settle_writes(&mut self) {
        for (_, reply) in self.pending.extract_if(|sid, _| {
            !self
                .receiving
                .get(sid)
                .is_some_and(|&id| self.codec.has_pending_send_data(id))
        }) {
            let _ = reply.send(Ok(()));
        }
    }

    fn restore(&mut self, Credit(id, amount): Credit) -> io::Result<()> {
        if amount > 0 {
            self.codec
                .send_window_update(StreamId::Connection, amount)
                .map_err(io::Error::other)?;
            if self.receiving.contains_key(&id.as_u32()) {
                self.codec
                    .send_window_update(id, amount)
                    .map_err(io::Error::other)?;
            }
        }
        Ok(())
    }

    async fn receive(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        let n = self.preface.min(bytes.len());
        self.preface -= n;
        if n > 0 {
            self.codec.feed(&bytes[..n]).map_err(io::Error::other)?;
            bytes = &bytes[n..];
        }
        self.wire.extend_from_slice(bytes);
        let mut offset = 0;
        while let Some(head) = self.wire.get(offset..offset + FRAME_HEADER_SIZE) {
            let header = decode_header(head).map_err(io::Error::other)?;
            if header.length > DEFAULT_MAX_FRAME_SIZE {
                let _ = self
                    .codec
                    .send_goaway(ErrorCode::FrameSizeError, Vec::new());
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "HTTP/2 frame exceeds the local maximum",
                ));
            }
            let end = offset + FRAME_HEADER_SIZE + header.length as usize;
            let Some(frame) = self.wire.get(offset..end) else {
                break;
            };
            // The codec accounts for padding but does not expose it in DataReceived.
            let data_credit = if header.frame_type == FrameType::Data.as_u8() {
                header.length
            } else {
                0
            };
            self.codec.feed(frame).map_err(io::Error::other)?;
            if let Err(error) = self.codec.process() {
                let _ = self.codec.send_goaway(
                    error.error_code().unwrap_or(ErrorCode::InternalError),
                    Vec::new(),
                );
                return Err(io::Error::other(error));
            }
            self.events(data_credit).await?;
            self.settle_writes();
            offset = end;
        }
        self.wire.drain(..offset);
        Ok(())
    }

    async fn events(&mut self, data_credit: u32) -> io::Result<()> {
        while let Some(event) = self.codec.poll_event() {
            let incoming = match event {
                Event::HeadersReceived {
                    stream_id,
                    headers,
                    end_stream,
                    ..
                } => {
                    if self.server
                        && self.closing
                        && !self.receiving.contains_key(&stream_id.as_u32())
                    {
                        self.codec
                            .reset_stream(stream_id, ErrorCode::RefusedStream)
                            .map_err(io::Error::other)?;
                        continue;
                    }
                    self.receiving.insert(stream_id.as_u32(), stream_id);
                    Incoming::Headers(stream_id, headers, end_stream)
                }
                Event::DataReceived {
                    stream_id,
                    data,
                    end_stream,
                } => {
                    let credit = Credit(stream_id, data_credit);
                    if data.is_empty() && !end_stream {
                        self.restore(credit)?;
                        continue;
                    }
                    Incoming::Data(
                        stream_id,
                        BodyChunk {
                            bytes: data,
                            credit: Some((self.credit_tx.clone(), credit)),
                        },
                        end_stream,
                    )
                }
                Event::TrailersReceived {
                    stream_id,
                    trailers,
                } => Incoming::Trailers(stream_id, trailers),
                Event::StreamReset {
                    stream_id,
                    error_code,
                    connection_window_consumed,
                } => {
                    let sid = stream_id.as_u32();
                    self.receiving.remove(&sid);
                    if let Some(reply) = self.pending.remove(&sid)
                        && !self.server
                        && error_code == ErrorCode::NoError
                    {
                        let _ = reply.send(Ok(()));
                    }
                    self.restore(Credit(
                        StreamId::Connection,
                        connection_window_consumed as u32,
                    ))?;
                    Incoming::Reset(stream_id, error_code)
                }
                Event::DataDiscarded {
                    connection_window_consumed,
                    ..
                } => {
                    self.restore(Credit(
                        StreamId::Connection,
                        connection_window_consumed as u32,
                    ))?;
                    continue;
                }
                Event::StreamClosed { stream_id } => {
                    self.receiving.remove(&stream_id.as_u32());
                    Incoming::Closed(stream_id)
                }
                Event::GoawayReceived {
                    last_stream_id,
                    error_code,
                    debug_data,
                } => {
                    self.closing = true;
                    if !self.server {
                        self.receiving
                            .retain(|id, _| *id <= last_stream_id.as_u32());
                        self.pending.retain(|id, _| *id <= last_stream_id.as_u32());
                    }
                    Incoming::Goaway(last_stream_id, error_code, debug_data)
                }
                _ => continue,
            };
            self.to_app.send(incoming).await.map_err(|_| closed())?;
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct Sessions {
    next: u32,
    sessions: HashMap<u32, NodeSession>,
}

struct NodeSession {
    handle: Session,
    events: Arc<Mutex<mpsc::Receiver<Incoming>>>,
    task: Arc<Mutex<tokio::task::JoinHandle<io::Result<()>>>>,
    abort: tokio::task::AbortHandle,
    credits: HashMap<u32, BodyChunk>,
    next_credit: u32,
}

type Settled<'s> = Option<Result<Local<'s, Value>, Local<'s, Value>>>;

fn number<'s>(scope: &mut PinScope<'s, '_>, value: u32) -> Local<'s, Value> {
    v8::Integer::new_from_unsigned(scope, value).into()
}

fn header_values<'s>(scope: &mut PinScope<'s, '_>, headers: Headers) -> Option<Local<'s, Value>> {
    let mut values = Vec::with_capacity(headers.len() * 2);
    for header in headers {
        values.push(
            v8::String::new_from_one_byte(scope, header.name(), v8::NewStringType::Normal)?.into(),
        );
        values.push(
            v8::String::new_from_one_byte(scope, header.value(), v8::NewStringType::Normal)?.into(),
        );
    }
    Some(v8::Array::new_with_elements(scope, &values).into())
}

fn parse_headers(scope: &mut PinScope<'_, '_>, entries: Local<Value>) -> io::Result<Headers> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "Invalid HTTP/2 headers");
    let entries = Local::<v8::Array>::try_from(entries).map_err(|_| invalid())?;
    let mut headers = Vec::with_capacity(entries.length() as usize / 2);
    for i in (0..entries.length()).step_by(2) {
        let key = entries.get_index(scope, i).ok_or_else(invalid)?;
        let value = entries.get_index(scope, i + 1).ok_or_else(invalid)?;
        let key = bytes(scope, key).ok_or_else(invalid)?;
        let value = bytes(scope, value).ok_or_else(invalid)?;
        headers.push(HeaderField::new(key, value).map_err(io::Error::other)?);
    }
    Ok(headers)
}

fn finish_event<'s>(
    scope: &mut PinScope<'s, '_>,
    (id, event): (u32, io::Result<Option<Incoming>>),
) -> Settled<'s> {
    let event = match event {
        Ok(event) => event,
        Err(error) => return Some(Err(exception(scope, &error.to_string()))),
    };
    let fields = match event {
        None => return Some(Ok(v8::null(scope).into())),
        Some(Incoming::Headers(id, headers, end)) => vec![
            number(scope, 0),
            number(scope, id.as_u32()),
            header_values(scope, headers)?,
            v8::Boolean::new(scope, end).into(),
        ],
        Some(Incoming::Data(id_stream, mut chunk, end)) => {
            let data = byte_array(scope, std::mem::take(&mut chunk.bytes))?;
            let Some(session) = scope.get_slot_mut::<Runtime>()?.http2.sessions.get_mut(&id) else {
                return Some(Ok(v8::null(scope).into()));
            };
            let tag = session.next_credit;
            session.next_credit = tag.wrapping_add(1);
            session.credits.insert(tag, chunk);
            vec![
                number(scope, 1),
                number(scope, id_stream.as_u32()),
                data,
                v8::Boolean::new(scope, end).into(),
                number(scope, tag),
            ]
        }
        Some(Incoming::Trailers(id, headers)) => {
            vec![
                number(scope, 2),
                number(scope, id.as_u32()),
                header_values(scope, headers)?,
            ]
        }
        Some(Incoming::Reset(id, code)) => vec![
            number(scope, 3),
            number(scope, id.as_u32()),
            number(scope, code.as_u32()),
        ],
        Some(Incoming::Closed(id)) => vec![number(scope, 4), number(scope, id.as_u32())],
        Some(Incoming::Goaway(id, code, data)) => vec![
            number(scope, 5),
            number(scope, id.as_u32()),
            number(scope, code.as_u32()),
            byte_array(scope, data)?,
        ],
    };
    Some(Ok(v8::Array::new_with_elements(scope, &fields).into()))
}

fn finish_result<'s>(scope: &mut PinScope<'s, '_>, result: io::Result<()>) -> Settled<'s> {
    Some(
        result
            .map(|()| v8::undefined(scope).into())
            .map_err(|error| exception(scope, &error.to_string())),
    )
}

fn exception<'s>(scope: &mut PinScope<'s, '_>, message: &str) -> Local<'s, Value> {
    let message = js_string(scope, message);
    v8::Exception::error(scope, message.try_into().unwrap())
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let op = string(scope, args.get(1))?;
    let id = args.get(2).uint32_value(scope)?;
    if op == "attach" {
        let server = args.get(3).is_true();
        let runtime = scope.get_slot_mut::<Runtime>()?;
        let Some((transport, stop)) = runtime.net.take_transport(id) else {
            return Some(throw_error(
                scope,
                "HTTP/2 requires a socket without pending I/O",
            ));
        };
        let (driver, handle, events) = Driver::new(transport, server);
        let task = runtime.io.handle().spawn(driver.run(stop, Vec::new()));
        let abort = task.abort_handle();
        let id = runtime.http2.next;
        runtime.http2.next = id.wrapping_add(1);
        runtime.http2.sessions.insert(
            id,
            NodeSession {
                handle,
                events: Arc::new(Mutex::new(events)),
                task: Arc::new(Mutex::new(task)),
                abort,
                credits: HashMap::new(),
                next_credit: 0,
            },
        );
        return Some(number(scope, id));
    }
    if op == "destroy" || op == "credit" {
        let tag = args.get(3).uint32_value(scope).unwrap_or(0);
        let sessions = &mut scope.get_slot_mut::<Runtime>()?.http2.sessions;
        if op == "destroy" {
            if let Some(session) = sessions.remove(&id) {
                session.abort.abort();
            }
        } else if let Some(session) = sessions.get_mut(&id) {
            session.credits.remove(&tag);
        }
        return Some(v8::undefined(scope).into());
    }
    let resolver = v8::PromiseResolver::new(scope)?;
    let global = Global::new(scope, resolver);
    let promise = resolver.get_promise(scope).into();
    let session = scope.get_slot::<Runtime>()?.http2.sessions.get(&id);
    let Some(session) = session else {
        let error = exception(scope, "HTTP/2 session is closed");
        resolver.reject(scope, error)?;
        return Some(promise);
    };
    let handle = session.handle.clone();
    if op == "next" {
        let events = session.events.clone();
        let task = session.task.clone();
        scope.get_slot_mut::<Runtime>()?.io.submit(
            global,
            async move {
                let event = events.lock().await.recv().await;
                let result = if event.is_some() {
                    Ok(event)
                } else {
                    match (&mut *task.lock().await).await {
                        Ok(result) => result.map(|()| None),
                        Err(error) if error.is_cancelled() => Ok(None),
                        Err(error) => Err(io::Error::other(error)),
                    }
                };
                (id, result)
            },
            finish_event,
        );
        return Some(promise);
    }
    let stream = args.get(3).uint32_value(scope).and_then(|n| {
        shiguredo_http2::NonZeroStreamId::new(n)
            .ok()
            .map(StreamId::from)
    });
    let end = args.get(5).is_true();
    let headers = if matches!(op.as_str(), "open" | "respond" | "trailers") {
        match parse_headers(scope, args.get(4)) {
            Ok(headers) => headers,
            Err(error) => {
                let error = exception(scope, &error.to_string());
                resolver.reject(scope, error)?;
                return Some(promise);
            }
        }
    } else {
        Vec::new()
    };
    if op == "open" {
        scope.get_slot_mut::<Runtime>()?.io.submit(
            global,
            async move { handle.open(headers, end).await },
            |scope, result| {
                Some(
                    result
                        .map(|id| number(scope, id.as_u32()))
                        .map_err(|error| exception(scope, &error.to_string())),
                )
            },
        );
    } else {
        let data = if matches!(op.as_str(), "data" | "goaway") {
            bytes(scope, args.get(4))?
        } else {
            Vec::new()
        };
        let code = ErrorCode::from_u32(args.get(6).uint32_value(scope).unwrap_or(0));
        scope.get_slot_mut::<Runtime>()?.io.submit(
            global,
            async move {
                if op == "goaway" {
                    handle.goaway(code, data).await;
                    return Ok(());
                }
                let id = stream.ok_or_else(closed)?;
                match op.as_str() {
                    "respond" => handle.respond(id, headers, end).await,
                    "data" => handle.data(id, data, end).await,
                    "trailers" => handle.trailers(id, headers).await,
                    "reset" => {
                        handle.reset(id, code).await;
                        Ok(())
                    }
                    _ => Err(io::Error::other("Invalid HTTP/2 operation")),
                }
            },
            finish_result,
        );
    }
    Some(promise)
}
