use crate::{
    Runtime,
    host::{byte_array, bytes, string},
    js_string,
};
use std::{collections::HashMap, io, net::SocketAddr, sync::Arc};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{
        TcpListener, TcpStream,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::Mutex,
};
use tokio_util::sync::CancellationToken;
use v8::{Global, Local, PinScope, PromiseResolver, Value};

#[derive(Default)]
pub struct Tcp {
    next: u32,
    sockets: HashMap<u32, Socket>,
    listeners: HashMap<u32, (Arc<TcpListener>, CancellationToken)>,
}

impl Tcp {
    fn id(&mut self) -> u32 {
        let id = self.next;
        self.next += 1;
        id
    }
}

#[derive(Clone)]
struct Socket {
    read: Arc<Mutex<OwnedReadHalf>>,
    write: Arc<Mutex<OwnedWriteHalf>>,
    cancel: CancellationToken,
}

type Outcome<'s> = Option<Result<Local<'s, Value>, Local<'s, Value>>>;

fn error<'s>(scope: &mut PinScope<'s, '_>, error: io::Error) -> Local<'s, Value> {
    let code = match error.kind() {
        io::ErrorKind::AddrInUse => "EADDRINUSE",
        io::ErrorKind::AddrNotAvailable => "EADDRNOTAVAIL",
        io::ErrorKind::ConnectionRefused => "ECONNREFUSED",
        io::ErrorKind::ConnectionReset => "ECONNRESET",
        io::ErrorKind::TimedOut => "ETIMEDOUT",
        io::ErrorKind::BrokenPipe => "EPIPE",
        io::ErrorKind::PermissionDenied => "EACCES",
        io::ErrorKind::NotFound => "ENOTFOUND",
        _ => "ERR_SOCKET",
    };
    let message = v8::String::new(scope, &error.to_string()).unwrap();
    let value = v8::Exception::error(scope, message);
    if let Ok(object) = Local::<v8::Object>::try_from(value) {
        let key = js_string(scope, "code");
        let code = js_string(scope, code);
        object.set(scope, key.into(), code.into());
    }
    value
}

fn address<'s>(scope: &mut PinScope<'s, '_>, address: SocketAddr) -> Local<'s, Value> {
    let ip = js_string(scope, &address.ip().to_string()).into();
    let port = v8::Integer::new_from_unsigned(scope, u32::from(address.port())).into();
    let family = js_string(scope, if address.is_ipv4() { "IPv4" } else { "IPv6" }).into();
    v8::Array::new_with_elements(scope, &[ip, port, family]).into()
}

fn listener<'s>(scope: &mut PinScope<'s, '_>, result: io::Result<TcpListener>) -> Outcome<'s> {
    let listener = match result {
        Ok(listener) => listener,
        Err(err) => return Some(Err(error(scope, err))),
    };
    let addr = match listener.local_addr() {
        Ok(addr) => addr,
        Err(err) => return Some(Err(error(scope, err))),
    };
    let tcp = &mut scope.get_slot_mut::<Runtime>()?.tcp;
    let id = tcp.id();
    tcp.listeners
        .insert(id, (Arc::new(listener), CancellationToken::new()));
    let id = v8::Integer::new_from_unsigned(scope, id).into();
    let addr = address(scope, addr);
    Some(Ok(v8::Array::new_with_elements(scope, &[id, addr]).into()))
}

fn socket<'s>(scope: &mut PinScope<'s, '_>, result: io::Result<Option<TcpStream>>) -> Outcome<'s> {
    let stream = match result {
        Ok(Some(stream)) => stream,
        Ok(None) => return Some(Ok(v8::null(scope).into())),
        Err(err) => return Some(Err(error(scope, err))),
    };
    let (local, remote) = match stream
        .local_addr()
        .and_then(|local| Ok((local, stream.peer_addr()?)))
    {
        Ok(addrs) => addrs,
        Err(err) => return Some(Err(error(scope, err))),
    };
    let _ = stream.set_nodelay(true);
    let (read, write) = stream.into_split();
    let tcp = &mut scope.get_slot_mut::<Runtime>()?.tcp;
    let id = tcp.id();
    tcp.sockets.insert(
        id,
        Socket {
            read: Arc::new(Mutex::new(read)),
            write: Arc::new(Mutex::new(write)),
            cancel: CancellationToken::new(),
        },
    );
    let id = v8::Integer::new_from_unsigned(scope, id).into();
    let local = address(scope, local);
    let remote = address(scope, remote);
    Some(Ok(v8::Array::new_with_elements(
        scope,
        &[id, local, remote],
    )
    .into()))
}

fn read<'s>(scope: &mut PinScope<'s, '_>, result: io::Result<Vec<u8>>) -> Outcome<'s> {
    Some(match result {
        Ok(bytes) if bytes.is_empty() => Ok(v8::null(scope).into()),
        Ok(bytes) => Ok(byte_array(scope, bytes)?.into()),
        Err(err) => Err(error(scope, err)),
    })
}

fn written<'s>(scope: &mut PinScope<'s, '_>, result: io::Result<()>) -> Outcome<'s> {
    Some(
        result
            .map(|()| v8::undefined(scope).into())
            .map_err(|err| error(scope, err)),
    )
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let op = string(scope, args.get(1))?;
    if op == "isIP" {
        let value = string(scope, args.get(2))?;
        let family = match value.parse::<std::net::IpAddr>() {
            Ok(std::net::IpAddr::V4(_)) => 4,
            Ok(std::net::IpAddr::V6(_)) => 6,
            Err(_) => 0,
        };
        return Some(v8::Integer::new(scope, family).into());
    }
    let id = args.get(2).uint32_value(scope)?;
    if op == "close" {
        if let Some(socket) = scope.get_slot_mut::<Runtime>()?.tcp.sockets.remove(&id) {
            socket.cancel.cancel();
        }
        return Some(v8::undefined(scope).into());
    }
    if op == "stop" {
        if let Some((_, cancel)) = scope.get_slot_mut::<Runtime>()?.tcp.listeners.remove(&id) {
            cancel.cancel();
        }
        return Some(v8::undefined(scope).into());
    }
    let resolver = PromiseResolver::new(scope)?;
    let global = Global::new(scope, resolver);
    match op.as_str() {
        "listen" | "connect" => {
            let hostname = string(scope, args.get(2))?;
            let port = args.get(3).uint32_value(scope)? as u16;
            let jobs = &mut scope.get_slot_mut::<Runtime>()?.io;
            if op == "listen" {
                jobs.submit(
                    global,
                    async move { TcpListener::bind((hostname.as_str(), port)).await },
                    listener,
                );
            } else {
                jobs.submit(
                    global,
                    async move {
                        TcpStream::connect((hostname.as_str(), port))
                            .await
                            .map(Some)
                    },
                    socket,
                );
            }
        }
        "accept" => {
            let runtime = scope.get_slot_mut::<Runtime>()?;
            let (listener, cancel) = runtime.tcp.listeners.get(&id)?.clone();
            runtime.io.submit(
                global,
                async move {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => Ok(None),
                        result = listener.accept() => result.map(|(stream, _)| Some(stream)),
                    }
                },
                socket,
            );
        }
        "read" => {
            let runtime = scope.get_slot_mut::<Runtime>()?;
            let socket = runtime.tcp.sockets.get(&id)?.clone();
            runtime.io.submit(
                global,
                async move {
                    let mut bytes = vec![0; 16 * 1024];
                    let mut read = socket.read.lock().await;
                    tokio::select! {
                        biased;
                        _ = socket.cancel.cancelled() => Ok(Vec::new()),
                        result = read.read(&mut bytes) => {
                            bytes.truncate(result?);
                            Ok(bytes)
                        }
                    }
                },
                read,
            );
        }
        "write" | "end" => {
            let data = if op == "write" {
                Some(bytes(scope, args.get(3))?)
            } else {
                None
            };
            let runtime = scope.get_slot_mut::<Runtime>()?;
            let socket = runtime.tcp.sockets.get(&id)?.clone();
            runtime.io.submit(
                global,
                async move {
                    let mut write = socket.write.lock().await;
                    tokio::select! {
                        biased;
                        _ = socket.cancel.cancelled() => Err(io::ErrorKind::BrokenPipe.into()),
                        result = async {
                            match data {
                                Some(bytes) => write.write_all(&bytes).await,
                                None => write.shutdown().await,
                            }
                        } => result,
                    }
                },
                written,
            );
        }
        _ => return None,
    }
    Some(resolver.get_promise(scope).into())
}
