pub mod dgram;
pub mod dns;
pub(crate) mod socket;
pub(crate) mod tls;

use self::{
    socket::{TcpReadBuffer, TcpTransport},
    tls::{Handshake, TlsIo},
};
use crate::{
    Runtime,
    host::{byte_array, bytes, coded_error, set_str, string},
    js_string,
};
use std::{
    collections::HashMap,
    future::poll_fn,
    io,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex as SyncMutex},
    task::Poll,
    time::Duration,
};
use tokio::{net::TcpListener, sync::Mutex};
use tokio_util::sync::CancellationToken;
use v8::{Global, Local, PinScope, Value};

#[derive(Default)]
pub struct Net {
    sockets: HashMap<u32, TcpHandle>,
    servers: HashMap<u32, TcpServerHandle>,
    pending_connects: HashMap<u32, CancellationToken>,
    pending_handshakes: HashMap<u32, PendingHandshake>,
    next_id: u32,
}

struct TcpHandle {
    connection: Arc<Connection>,
    refed: bool,
    active_read_job: Option<usize>,
}

struct Connection {
    transport: Transport,
    cancel: CancellationToken,
    stop_read: CancellationToken,
}

pub(super) enum Transport {
    Tcp(TcpTransport, Mutex<TcpReadBuffer>, Mutex<()>),
    Tls(Box<TlsIo>),
}

impl Transport {
    pub(super) fn tcp(tcp: TcpTransport) -> Self {
        Self::Tcp(tcp, Mutex::default(), Mutex::default())
    }

    pub(super) async fn read(&self) -> io::Result<Option<Vec<u8>>> {
        match self {
            Self::Tcp(tcp, reader, _) => reader.lock().await.read_batch(tcp).await,
            Self::Tls(tls) => tls.read().await,
        }
    }

    pub(super) async fn write(&self, data: &[u8]) -> io::Result<()> {
        match self {
            Self::Tcp(tcp, _, writer) => {
                let _writer = writer.lock().await;
                tcp.write_all(data).await
            }
            Self::Tls(tls) => tls.write_all(data).await,
        }
    }

    pub(super) async fn shutdown(&self) -> io::Result<()> {
        match self {
            Self::Tcp(tcp, _, writer) => {
                let _writer = writer.lock().await;
                tcp.shutdown_write()
            }
            Self::Tls(tls) => tls.shutdown().await,
        }
    }

    fn set_keepalive(&self, enabled: bool, delay: Duration) -> io::Result<()> {
        match self {
            Self::Tcp(tcp, ..) => tcp.set_keepalive(enabled, delay),
            Self::Tls(tls) => socket::set_keepalive(&tls.socket, enabled, delay),
        }
    }

    fn set_nodelay(&self, enabled: bool) -> io::Result<()> {
        match self {
            Self::Tcp(tcp, ..) => tcp.set_nodelay(enabled),
            Self::Tls(tls) => tls.socket.set_tcp_nodelay(enabled),
        }
    }
}

struct PendingHandshake {
    cancel: CancellationToken,
    refed: bool,
    job_id: usize,
}

impl Net {
    pub(super) fn take_transport(&mut self, id: u32) -> Option<(Transport, CancellationToken)> {
        let handle = self.sockets.get_mut(&id)?;
        let connection = Arc::get_mut(&mut handle.connection)?;
        let cancel = connection.cancel.clone();
        let connection = Arc::into_inner(self.sockets.remove(&id)?.connection)?;
        Some((connection.transport, cancel))
    }

    fn allocate_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = id.wrapping_add(1);
        id
    }

    fn add_socket(&mut self, transport: TcpTransport) -> u32 {
        let id = self.allocate_id();
        self.sockets.insert(
            id,
            TcpHandle {
                connection: Arc::new(Connection {
                    transport: Transport::tcp(transport),
                    cancel: CancellationToken::new(),
                    stop_read: CancellationToken::new(),
                }),
                refed: true,
                active_read_job: None,
            },
        );
        id
    }
}

struct TcpServerHandle {
    listener: Arc<SyncMutex<Option<TcpListener>>>,
    cancel: CancellationToken,
    refed: bool,
    active_accept_job: Option<usize>,
    tls: Option<Arc<rustls::ServerConfig>>,
}

pub(crate) fn io_error_code(err: &io::Error) -> &'static str {
    #[cfg(unix)]
    if let Some(raw) = err.raw_os_error() {
        return match raw {
            libc::ECONNREFUSED => "ECONNREFUSED",
            libc::ECONNRESET => "ECONNRESET",
            libc::ECONNABORTED => "ECONNABORTED",
            libc::ENETUNREACH => "ENETUNREACH",
            libc::EHOSTUNREACH => "EHOSTUNREACH",
            libc::ETIMEDOUT => "ETIMEDOUT",
            libc::EACCES => "EACCES",
            libc::EADDRINUSE => "EADDRINUSE",
            libc::EADDRNOTAVAIL => "EADDRNOTAVAIL",
            libc::EAFNOSUPPORT => "EAFNOSUPPORT",
            libc::EPIPE => "EPIPE",
            libc::EINVAL => "EINVAL",
            libc::ENOTCONN => "ENOTCONN",
            libc::EMSGSIZE => "EMSGSIZE",
            _ => "EIO",
        };
    }
    match err.kind() {
        io::ErrorKind::ConnectionRefused => "ECONNREFUSED",
        io::ErrorKind::ConnectionReset => "ECONNRESET",
        io::ErrorKind::ConnectionAborted => "ECONNABORTED",
        io::ErrorKind::TimedOut => "ETIMEDOUT",
        io::ErrorKind::PermissionDenied => "EACCES",
        io::ErrorKind::AddrInUse => "EADDRINUSE",
        io::ErrorKind::AddrNotAvailable => "EADDRNOTAVAIL",
        io::ErrorKind::BrokenPipe => "EPIPE",
        io::ErrorKind::NotConnected => "ENOTCONN",
        io::ErrorKind::InvalidInput => "EINVAL",
        _ => "EIO",
    }
}

pub(super) fn net_error<'s>(
    scope: &mut PinScope<'s, '_>,
    syscall: &str,
    err: &io::Error,
    address: Option<&str>,
    port: Option<u16>,
) -> Option<Local<'s, Value>> {
    let code = io_error_code(err);
    let message = match (address, port) {
        (Some(a), Some(p)) => format!("{syscall} {code} {a}:{p}"),
        (Some(a), None) => format!("{syscall} {code} {a}"),
        _ => format!("{syscall} {code}"),
    };
    let mut properties = vec![("code", code), ("errno", code), ("syscall", syscall)];
    if let Some(address) = address {
        properties.push(("address", address));
    }
    let error = coded_error(scope, &message, &properties)?;
    if let Some(port) = port {
        let object = Local::<v8::Object>::try_from(error).ok()?;
        let key = js_string(scope, "port");
        let value = v8::Integer::new(scope, port.into()).into();
        object.set(scope, key, value)?;
    }
    Some(error)
}

pub(super) fn throw_net_error<'s>(
    scope: &mut PinScope<'s, '_>,
    syscall: &str,
    err: &io::Error,
    address: Option<&str>,
    port: Option<u16>,
) -> Option<Local<'s, Value>> {
    let error = net_error(scope, syscall, err, address, port)?;
    scope.throw_exception(error);
    None
}

fn family_str(addr: &SocketAddr) -> &'static str {
    if addr.is_ipv6() { "IPv6" } else { "IPv4" }
}

pub(super) fn address_info<'s>(
    scope: &mut PinScope<'s, '_>,
    addr: SocketAddr,
) -> Option<Local<'s, v8::Object>> {
    let object = v8::Object::new(scope);
    set_str(scope, object, "address", &addr.ip().to_string())?;
    set_str(scope, object, "family", family_str(&addr))?;
    let key = js_string(scope, "port");
    let value = v8::Integer::new_from_unsigned(scope, addr.port().into()).into();
    object.set(scope, key, value)?;
    Some(object)
}

fn make_conn_info<'s>(
    scope: &mut PinScope<'s, '_>,
    id: u32,
    local: SocketAddr,
    remote: SocketAddr,
) -> Option<Local<'s, Value>> {
    let obj = v8::Object::new(scope);
    let k = js_string(scope, "id");
    let v = v8::Integer::new_from_unsigned(scope, id).into();
    obj.set(scope, k, v)?;
    for (name, val) in [
        ("localAddress", local.ip().to_string()),
        ("localFamily", family_str(&local).to_string()),
        ("remoteAddress", remote.ip().to_string()),
        ("remoteFamily", family_str(&remote).to_string()),
    ] {
        let k = js_string(scope, name);
        let v = js_string(scope, &val);
        obj.set(scope, k, v)?;
    }
    for (name, val) in [
        ("localPort", local.port() as u32),
        ("remotePort", remote.port() as u32),
    ] {
        let k = js_string(scope, name);
        let v = v8::Integer::new_from_unsigned(scope, val).into();
        obj.set(scope, k, v)?;
    }
    Some(obj.into())
}

enum ConnectOutcome {
    Connected(u32, TcpTransport, SocketAddr, SocketAddr),
    Cancelled(u32),
    Failed(u32, io::Error, String, u16),
}

enum AcceptOutcome {
    Accepted(
        Vec<(TcpTransport, SocketAddr, SocketAddr)>,
        Option<io::Error>,
    ),
    Closed,
    Failed(io::Error),
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let op = string(scope, args.get(1))?;
    match op.as_str() {
        "connect" => {
            let address = string(scope, args.get(2))?;
            let port = args.get(3).uint32_value(scope).unwrap_or(0) as u16;
            let refed = !args.get(4).is_false();
            let ip: IpAddr = match address.parse() {
                Ok(ip) => ip,
                Err(_) => {
                    let err = io::Error::new(io::ErrorKind::InvalidInput, "invalid ip");
                    return throw_net_error(scope, "connect", &err, Some(&address), Some(port));
                }
            };
            let target = SocketAddr::new(ip, port);
            let resolver = v8::PromiseResolver::new(scope)?;
            let global = Global::new(scope, resolver);
            let cancel = CancellationToken::new();
            let cancel_clone = cancel.clone();
            let runtime = scope.get_slot_mut::<Runtime>()?;
            let attempt_id = runtime.net.allocate_id();
            runtime.net.pending_connects.insert(attempt_id, cancel);

            let addr_copy = address.clone();
            runtime.io.submit_with_ref(
                global,
                refed,
                async move {
                    tokio::select! {
                        _ = cancel_clone.cancelled() => ConnectOutcome::Cancelled(attempt_id),
                        res = TcpTransport::connect(target) => match res {
                            Ok(transport) => {
                                let local = transport.local_addr().unwrap_or(target);
                                let peer = transport.peer_addr().unwrap_or(target);
                                ConnectOutcome::Connected(attempt_id, transport, local, peer)
                            }
                            Err(e) => ConnectOutcome::Failed(attempt_id, e, addr_copy, port),
                        }
                    }
                },
                |scope, outcome| match outcome {
                    ConnectOutcome::Connected(attempt_id, transport, local, peer) => {
                        let runtime = scope.get_slot_mut::<Runtime>()?;
                        runtime.net.pending_connects.remove(&attempt_id);
                        let id = runtime.net.add_socket(transport);
                        Some(Ok(make_conn_info(scope, id, local, peer)?))
                    }
                    ConnectOutcome::Cancelled(attempt_id) => {
                        if let Some(runtime) = scope.get_slot_mut::<Runtime>() {
                            runtime.net.pending_connects.remove(&attempt_id);
                        }
                        Some(Ok(v8::null(scope).into()))
                    }
                    ConnectOutcome::Failed(attempt_id, err, address, port) => {
                        if let Some(runtime) = scope.get_slot_mut::<Runtime>() {
                            runtime.net.pending_connects.remove(&attempt_id);
                        }
                        Some(Err(net_error(
                            scope,
                            "connect",
                            &err,
                            Some(&address),
                            Some(port),
                        )?))
                    }
                },
            );

            let out = v8::Object::new(scope);
            let ak = js_string(scope, "attemptId");
            let av = v8::Integer::new_from_unsigned(scope, attempt_id).into();
            out.set(scope, ak, av)?;
            let pk = js_string(scope, "promise");
            let pv: Local<Value> = resolver.get_promise(scope).into();
            out.set(scope, pk, pv)?;
            Some(out.into())
        }
        "cancelConnect" => {
            let attempt_id = args.get(2).uint32_value(scope)?;
            if let Some(token) = scope
                .get_slot_mut::<Runtime>()?
                .net
                .pending_connects
                .remove(&attempt_id)
            {
                token.cancel();
            }
            Some(v8::undefined(scope).into())
        }
        "startTls" => {
            let id = args.get(2).uint32_value(scope)?;
            let config = args.get(3);
            let handshake = if config.is_uint32() {
                let server = config.uint32_value(scope)?;
                scope
                    .get_slot::<Runtime>()?
                    .net
                    .servers
                    .get(&server)
                    .and_then(|handle| handle.tls.clone())
                    .map(Handshake::Server)
                    .ok_or_else(|| "TLS listener is closed".into())
            } else {
                let options = Local::<v8::Object>::try_from(config).ok()?;
                Handshake::client(scope, options)
            };
            let handshake = match handshake {
                Ok(handshake) => handshake,
                Err(message) => return Some(crate::throw_error(scope, &message)),
            };
            let timeout =
                Duration::from_millis(args.get(4).uint32_value(scope).unwrap_or(120_000).into());
            let prefix = if args.get(5).is_undefined() {
                Vec::new()
            } else {
                bytes(scope, args.get(5))?
            };
            let resolver = v8::PromiseResolver::new(scope)?;
            let global = Global::new(scope, resolver);
            let runtime = scope.get_slot_mut::<Runtime>()?;
            let Some(handle) = runtime.net.sockets.get(&id) else {
                return Some(crate::throw_error(scope, "TLS socket is closed"));
            };
            if !matches!(handle.connection.transport, Transport::Tcp(..))
                || Arc::strong_count(&handle.connection) != 1
            {
                return Some(crate::throw_error(
                    scope,
                    "TLS requires a TCP socket without pending I/O",
                ));
            }
            let handle = runtime.net.sockets.remove(&id)?;
            let Connection {
                transport: Transport::Tcp(tcp, ..),
                cancel,
                ..
            } = Arc::into_inner(handle.connection)?
            else {
                return None;
            };
            let cancel_job = cancel.clone();
            let job_id = runtime.io.submit_with_ref(global, handle.refed, async move {
                let result = tokio::select! {
                    biased;
                    _ = cancel_job.cancelled() => Ok(None),
                    result = async {
                        let handshake = handshake.run(tcp, prefix);
                        if timeout.is_zero() {
                            handshake.await
                        } else {
                            tokio::time::timeout(timeout, handshake).await
                                .unwrap_or_else(|_| Err(io::Error::new(io::ErrorKind::TimedOut, "TLS handshake timed out")))
                        }
                    } => result.map(Some),
                };
                (id, result)
            }, |scope, (id, result)| {
                let runtime = scope.get_slot_mut::<Runtime>()?;
                let Some(pending) = runtime.net.pending_handshakes.remove(&id) else {
                    return Some(Ok(v8::null(scope).into()));
                };
                match result {
                    Ok(Some((io, peer))) => {
                        runtime.net.sockets.insert(id, TcpHandle {
                            connection: Arc::new(Connection {
                                transport: Transport::Tls(Box::new(io)),
                                cancel: pending.cancel,
                                stop_read: CancellationToken::new(),
                            }),
                            refed: pending.refed,
                            active_read_job: None,
                        });
                        Some(Ok(peer.to_js(scope)?))
                    }
                    Ok(None) => Some(Ok(v8::null(scope).into())),
                    Err(err) => Some(Err(tls::error(scope, &err)?)),
                }
            });
            runtime.net.pending_handshakes.insert(
                id,
                PendingHandshake {
                    cancel,
                    refed: handle.refed,
                    job_id,
                },
            );
            Some(resolver.get_promise(scope).into())
        }
        "read" => {
            let id = args.get(2).uint32_value(scope)?;
            let resolver = v8::PromiseResolver::new(scope)?;
            let global = Global::new(scope, resolver);
            let runtime = scope.get_slot_mut::<Runtime>()?;
            let Some(handle) = runtime.net.sockets.get(&id) else {
                let null_val = v8::null(scope).into();
                resolver.resolve(scope, null_val)?;
                return Some(resolver.get_promise(scope).into());
            };
            let connection = handle.connection.clone();
            let refed = handle.refed;
            let job_id = runtime.io.submit_with_ref(
                global,
                refed,
                async move {
                    tokio::select! {
                        biased;
                        _ = connection.cancel.cancelled() => Ok(None),
                        _ = connection.stop_read.cancelled() => Ok(None),
                        res = connection.transport.read() => res,
                    }
                },
                |scope, result| match result {
                    Ok(Some(data)) => Some(Ok(byte_array(scope, data)?)),
                    Ok(None) => Some(Ok(v8::null(scope).into())),
                    Err(err) => Some(Err(net_error(scope, "read", &err, None, None)?)),
                },
            );
            if let Some(handle) = scope.get_slot_mut::<Runtime>()?.net.sockets.get_mut(&id) {
                handle.active_read_job = Some(job_id);
            }
            Some(resolver.get_promise(scope).into())
        }
        "stopRead" => {
            let id = args.get(2).uint32_value(scope)?;
            if let Some(handle) = scope.get_slot::<Runtime>()?.net.sockets.get(&id) {
                handle.connection.stop_read.cancel();
            }
            Some(v8::undefined(scope).into())
        }
        "write" | "writev" => {
            let id = args.get(2).uint32_value(scope)?;
            let data = if op == "write" {
                bytes(scope, args.get(3))?
            } else {
                let chunks = Local::<v8::Array>::try_from(args.get(3)).ok()?;
                let mut data = Vec::new();
                for i in 0..chunks.length() {
                    let chunk =
                        Local::<v8::Uint8Array>::try_from(chunks.get_index(scope, i)?).ok()?;
                    let start = data.len();
                    data.resize(start.checked_add(chunk.byte_length())?, 0);
                    chunk.copy_contents(&mut data[start..]);
                }
                data
            };
            let resolver = v8::PromiseResolver::new(scope)?;
            let global = Global::new(scope, resolver);
            let runtime = scope.get_slot_mut::<Runtime>()?;
            let Some(handle) = runtime.net.sockets.get(&id) else {
                let err = io::Error::new(io::ErrorKind::BrokenPipe, "closed");
                let exc = net_error(scope, "write", &err, None, None)?;
                resolver.reject(scope, exc)?;
                return Some(resolver.get_promise(scope).into());
            };
            let connection = handle.connection.clone();
            runtime.io.submit(
                global,
                async move {
                    tokio::select! {
                        biased;
                        _ = connection.cancel.cancelled() => Err(io::ErrorKind::BrokenPipe.into()),
                        res = connection.transport.write(&data) => res,
                    }
                },
                |scope, result| match result {
                    Ok(()) => Some(Ok(v8::undefined(scope).into())),
                    Err(err) => Some(Err(net_error(scope, "write", &err, None, None)?)),
                },
            );
            Some(resolver.get_promise(scope).into())
        }
        "shutdown" => {
            let id = args.get(2).uint32_value(scope)?;
            let resolver = v8::PromiseResolver::new(scope)?;
            let global = Global::new(scope, resolver);
            let runtime = scope.get_slot_mut::<Runtime>()?;
            let Some(handle) = runtime.net.sockets.get(&id) else {
                let undef = v8::undefined(scope).into();
                resolver.resolve(scope, undef)?;
                return Some(resolver.get_promise(scope).into());
            };
            let connection = handle.connection.clone();
            runtime.io.submit(
                global,
                async move {
                    tokio::select! {
                        biased;
                        _ = connection.cancel.cancelled() => Ok(()),
                        result = connection.transport.shutdown() => result,
                    }
                },
                |scope, result| match result {
                    Ok(()) => Some(Ok(v8::undefined(scope).into())),
                    Err(err) => Some(Err(net_error(scope, "shutdown", &err, None, None)?)),
                },
            );
            Some(resolver.get_promise(scope).into())
        }
        "destroy" => {
            let id = args.get(2).uint32_value(scope)?;
            let runtime = scope.get_slot_mut::<Runtime>()?;
            if let Some(handle) = runtime.net.sockets.remove(&id) {
                handle.connection.cancel.cancel();
            }
            if let Some(handshake) = runtime.net.pending_handshakes.remove(&id) {
                handshake.cancel.cancel();
            }
            Some(v8::undefined(scope).into())
        }
        "setNoDelay" | "setKeepAlive" => {
            let id = args.get(2).uint32_value(scope)?;
            let enabled = args.get(3).is_true();
            let delay = Duration::from_millis(args.get(4).uint32_value(scope).unwrap_or(0).into());
            let runtime = scope.get_slot::<Runtime>()?;
            if let Some(handle) = runtime.net.sockets.get(&id) {
                let transport = &handle.connection.transport;
                if op == "setKeepAlive" {
                    let _ = transport.set_keepalive(enabled, delay);
                } else if let Err(err) = transport.set_nodelay(enabled) {
                    return throw_net_error(scope, &op, &err, None, None);
                }
            }
            Some(v8::undefined(scope).into())
        }
        "setRef" => {
            let id = args.get(2).uint32_value(scope)?;
            let refed = args.get(3).is_true();
            let runtime = scope.get_slot_mut::<Runtime>()?;
            if let Some(handle) = runtime.net.sockets.get_mut(&id) {
                handle.refed = refed;
                if let Some(job_id) = handle.active_read_job {
                    runtime.io.set_ref(job_id, refed);
                }
            }
            if let Some(handshake) = runtime.net.pending_handshakes.get_mut(&id) {
                handshake.refed = refed;
                runtime.io.set_ref(handshake.job_id, refed);
            }
            Some(v8::undefined(scope).into())
        }
        "listen" => {
            let host = string(scope, args.get(2)).unwrap_or_default();
            let port = args.get(3).uint32_value(scope).unwrap_or(0) as u16;
            let tls = if let Ok(config) = Local::<v8::Object>::try_from(args.get(4)) {
                match tls::server_config(scope, config) {
                    Ok(config) => Some(config),
                    Err(message) => return Some(crate::throw_error(scope, &message)),
                }
            } else {
                None
            };
            let addr: SocketAddr = if host.is_empty() {
                SocketAddr::new(IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED), port)
            } else if let Ok(ip) = host.parse::<IpAddr>() {
                SocketAddr::new(ip, port)
            } else {
                let runtime = scope.get_slot::<Runtime>()?;
                match runtime
                    .io
                    .block_on(runtime.dns.resolver.socket_addrs(&host, port))
                    .ok()
                    .and_then(|addrs| addrs.into_iter().next())
                {
                    Some(a) => a,
                    None => {
                        let e = io::Error::new(
                            io::ErrorKind::AddrNotAvailable,
                            "invalid listen address",
                        );
                        return throw_net_error(scope, "listen", &e, Some(&host), Some(port));
                    }
                }
            };
            let bind = if host.is_empty() {
                socket::bind(
                    &[
                        addr,
                        SocketAddr::new(IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED), port),
                    ][..],
                )
            } else {
                socket::bind(addr)
            };
            let (std_listener, local) = match bind {
                Ok(l) => l,
                Err(e) => {
                    return throw_net_error(scope, "listen", &e, Some(&host), Some(port));
                }
            };
            let runtime = scope.get_slot_mut::<Runtime>()?;
            let handle = runtime.io.handle();
            let _guard = handle.enter();
            let listener = match socket::register(std_listener) {
                Ok(l) => l,
                Err(e) => {
                    return throw_net_error(scope, "listen", &e, Some(&host), Some(port));
                }
            };
            let id = runtime.net.allocate_id();
            runtime.net.servers.insert(
                id,
                TcpServerHandle {
                    listener: Arc::new(SyncMutex::new(Some(listener))),
                    cancel: CancellationToken::new(),
                    refed: true,
                    active_accept_job: None,
                    tls,
                },
            );
            let info = address_info(scope, local)?;
            let key = js_string(scope, "id");
            let value = v8::Integer::new_from_unsigned(scope, id).into();
            info.set(scope, key, value)?;
            Some(info.into())
        }
        "accept" => {
            let server_id = args.get(2).uint32_value(scope)?;
            let resolver = v8::PromiseResolver::new(scope)?;
            let global = Global::new(scope, resolver);
            let runtime = scope.get_slot_mut::<Runtime>()?;
            let Some(server) = runtime.net.servers.get(&server_id) else {
                let null_val = v8::null(scope).into();
                resolver.resolve(scope, null_val)?;
                return Some(resolver.get_promise(scope).into());
            };
            let listener = server.listener.clone();
            let cancel = server.cancel.clone();
            let refed = server.refed;
            let job_id = runtime.io.submit_with_ref(
                global,
                refed,
                async move {
                    let accept = poll_fn(move |cx| {
                        let listener = listener.lock().unwrap();
                        let Some(listener) = listener.as_ref() else {
                            return Poll::Ready(AcceptOutcome::Closed);
                        };
                        let connection = |stream, peer| {
                            let transport = TcpTransport::new(stream);
                            let local = transport.local_addr().unwrap_or(peer);
                            (transport, local, peer)
                        };
                        let (stream, peer) = match listener.poll_accept(cx) {
                            Poll::Pending => return Poll::Pending,
                            Poll::Ready(Err(error)) => {
                                return Poll::Ready(AcceptOutcome::Failed(error));
                            }
                            Poll::Ready(Ok(pair)) => pair,
                        };
                        let mut batch = Vec::with_capacity(16);
                        batch.push(connection(stream, peer));
                        let mut trailing_error = None;
                        while batch.len() < 16 {
                            match listener.poll_accept(cx) {
                                Poll::Pending => break,
                                Poll::Ready(Ok((stream, peer))) => {
                                    batch.push(connection(stream, peer))
                                }
                                Poll::Ready(Err(error)) => {
                                    trailing_error = Some(error);
                                    break;
                                }
                            }
                        }
                        Poll::Ready(AcceptOutcome::Accepted(batch, trailing_error))
                    });
                    tokio::select! {
                        _ = cancel.cancelled() => AcceptOutcome::Closed,
                        result = accept => result,
                    }
                },
                |scope, outcome| match outcome {
                    AcceptOutcome::Accepted(batch, trailing_error) => {
                        let mut values = Vec::with_capacity(batch.len());
                        for (transport, local, peer) in batch {
                            let id = scope.get_slot_mut::<Runtime>()?.net.add_socket(transport);
                            values.push(make_conn_info(scope, id, local, peer)?);
                        }
                        let connections = v8::Array::new_with_elements(scope, &values).into();
                        let error = match trailing_error {
                            Some(error) => net_error(scope, "accept", &error, None, None)?,
                            None => v8::null(scope).into(),
                        };
                        Some(Ok(v8::Array::new_with_elements(
                            scope,
                            &[connections, error],
                        )
                        .into()))
                    }
                    AcceptOutcome::Closed => Some(Ok(v8::null(scope).into())),
                    AcceptOutcome::Failed(err) => {
                        Some(Err(net_error(scope, "accept", &err, None, None)?))
                    }
                },
            );
            if let Some(server) = scope
                .get_slot_mut::<Runtime>()?
                .net
                .servers
                .get_mut(&server_id)
            {
                server.active_accept_job = Some(job_id);
            }
            Some(resolver.get_promise(scope).into())
        }
        "closeServer" => {
            let server_id = args.get(2).uint32_value(scope)?;
            if let Some(server) = scope
                .get_slot_mut::<Runtime>()?
                .net
                .servers
                .remove(&server_id)
            {
                server.listener.lock().unwrap().take();
                server.cancel.cancel();
            }
            Some(v8::undefined(scope).into())
        }
        "setServerRef" => {
            let server_id = args.get(2).uint32_value(scope)?;
            let refed = args.get(3).is_true();
            let runtime = scope.get_slot_mut::<Runtime>()?;
            if let Some(server) = runtime.net.servers.get_mut(&server_id) {
                server.refed = refed;
                if let Some(job_id) = server.active_accept_job {
                    runtime.io.set_ref(job_id, refed);
                }
            }
            Some(v8::undefined(scope).into())
        }
        _ => None,
    }
}
