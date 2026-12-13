use crate::{
    Runtime,
    host::{byte_array, bytes, string},
    js_string,
};
use std::{
    collections::HashMap,
    future::poll_fn,
    io,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex as SyncMutex},
    task::Poll,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{
        TcpListener, TcpStream,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::Mutex,
};
use tokio_util::sync::CancellationToken;
use v8::{Global, Local, PinScope, Value};

#[derive(Default)]
pub struct Net {
    sockets: HashMap<u32, TcpHandle>,
    servers: HashMap<u32, TcpServerHandle>,
    pending_connects: HashMap<u32, CancellationToken>,
    next_id: u32,
}

struct TcpHandle {
    reader: Arc<Mutex<OwnedReadHalf>>,
    writer: Arc<Mutex<OwnedWriteHalf>>,
    cancel: CancellationToken,
    refed: bool,
    active_read_job: Option<usize>,
}

struct TcpServerHandle {
    listener: Arc<SyncMutex<Option<TcpListener>>>,
    cancel: CancellationToken,
    refed: bool,
    active_accept_job: Option<usize>,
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

fn net_error<'s>(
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
    let msg = js_string(scope, &message).try_into().ok()?;
    let exception = v8::Exception::error(scope, msg);
    let obj: Local<v8::Object> = exception.try_into().ok()?;
    let ck = js_string(scope, "code");
    let cv = js_string(scope, code);
    obj.set(scope, ck, cv)?;
    let ek = js_string(scope, "errno");
    obj.set(scope, ek, cv)?;
    let sk = js_string(scope, "syscall");
    let sv = js_string(scope, syscall);
    obj.set(scope, sk, sv)?;
    if let Some(a) = address {
        let ak = js_string(scope, "address");
        let av = js_string(scope, a);
        obj.set(scope, ak, av)?;
    }
    if let Some(p) = port {
        let pk = js_string(scope, "port");
        let pv = v8::Integer::new(scope, p as i32).into();
        obj.set(scope, pk, pv)?;
    }
    Some(exception)
}

fn family_str(addr: &SocketAddr) -> &'static str {
    if addr.is_ipv6() { "IPv6" } else { "IPv4" }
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
    Connected(u32, TcpStream, SocketAddr, SocketAddr),
    Cancelled(u32),
    Failed(u32, io::Error, String, u16),
}

enum AcceptOutcome {
    Accepted(TcpStream, SocketAddr, SocketAddr),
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
                    let exc = net_error(scope, "connect", &err, Some(&address), Some(port))?;
                    scope.throw_exception(exc);
                    return None;
                }
            };
            let target = SocketAddr::new(ip, port);
            let resolver = v8::PromiseResolver::new(scope)?;
            let global = Global::new(scope, resolver);
            let cancel = CancellationToken::new();
            let cancel_clone = cancel.clone();
            let runtime = scope.get_slot_mut::<Runtime>()?;
            let attempt_id = runtime.net.next_id;
            runtime.net.next_id = attempt_id.wrapping_add(1);
            runtime.net.pending_connects.insert(attempt_id, cancel);

            let addr_copy = address.clone();
            runtime.io.submit_with_ref(
                global,
                refed,
                async move {
                    tokio::select! {
                        _ = cancel_clone.cancelled() => ConnectOutcome::Cancelled(attempt_id),
                        res = TcpStream::connect(target) => match res {
                            Ok(stream) => {
                                let local = stream.local_addr().unwrap_or(target);
                                let peer = stream.peer_addr().unwrap_or(target);
                                ConnectOutcome::Connected(attempt_id, stream, local, peer)
                            }
                            Err(e) => ConnectOutcome::Failed(attempt_id, e, addr_copy, port),
                        }
                    }
                },
                |scope, outcome| match outcome {
                    ConnectOutcome::Connected(attempt_id, stream, local, peer) => {
                        let runtime = scope.get_slot_mut::<Runtime>()?;
                        runtime.net.pending_connects.remove(&attempt_id);
                        let id = runtime.net.next_id;
                        runtime.net.next_id = id.wrapping_add(1);
                        let (reader, writer) = stream.into_split();
                        runtime.net.sockets.insert(
                            id,
                            TcpHandle {
                                reader: Arc::new(Mutex::new(reader)),
                                writer: Arc::new(Mutex::new(writer)),
                                cancel: CancellationToken::new(),
                                refed: true,
                                active_read_job: None,
                            },
                        );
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
            let reader = handle.reader.clone();
            let cancel = handle.cancel.clone();
            let refed = handle.refed;
            let job_id = runtime.io.submit_with_ref(
                global,
                refed,
                async move {
                    let mut guard = reader.lock().await;
                    let mut buf = vec![0u8; 65536];
                    tokio::select! {
                        _ = cancel.cancelled() => Ok(None),
                        res = guard.read(&mut buf) => match res {
                            Ok(0) => Ok(None),
                            Ok(n) => {
                                buf.truncate(n);
                                Ok(Some(buf))
                            }
                            Err(e) => Err(e),
                        }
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
        "write" => {
            let id = args.get(2).uint32_value(scope)?;
            let data = bytes(scope, args.get(3))?;
            let resolver = v8::PromiseResolver::new(scope)?;
            let global = Global::new(scope, resolver);
            let runtime = scope.get_slot_mut::<Runtime>()?;
            let Some(handle) = runtime.net.sockets.get(&id) else {
                let err = io::Error::new(io::ErrorKind::BrokenPipe, "closed");
                let exc = net_error(scope, "write", &err, None, None)?;
                resolver.reject(scope, exc)?;
                return Some(resolver.get_promise(scope).into());
            };
            let writer = handle.writer.clone();
            let cancel = handle.cancel.clone();
            runtime.io.submit(
                global,
                async move {
                    let mut guard = writer.lock().await;
                    tokio::select! {
                        _ = cancel.cancelled() => Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed")),
                        res = guard.write_all(&data) => res,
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
            let writer = handle.writer.clone();
            runtime.io.submit(
                global,
                async move {
                    let mut guard = writer.lock().await;
                    guard.shutdown().await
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
            if let Some(handle) = scope.get_slot_mut::<Runtime>()?.net.sockets.remove(&id) {
                handle.cancel.cancel();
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
            Some(v8::undefined(scope).into())
        }
        "listen" => {
            let host = string(scope, args.get(2)).unwrap_or_default();
            let port = args.get(3).uint32_value(scope).unwrap_or(0) as u16;
            let addr: SocketAddr = if host.is_empty() {
                SocketAddr::new(IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED), port)
            } else if let Ok(ip) = host.parse::<IpAddr>() {
                SocketAddr::new(ip, port)
            } else {
                use std::net::ToSocketAddrs;
                match (host.as_str(), port)
                    .to_socket_addrs()
                    .ok()
                    .and_then(|mut it| it.next())
                {
                    Some(a) => a,
                    None => {
                        let e = io::Error::new(
                            io::ErrorKind::AddrNotAvailable,
                            "invalid listen address",
                        );
                        let exc = net_error(scope, "listen", &e, Some(&host), Some(port))?;
                        scope.throw_exception(exc);
                        return None;
                    }
                }
            };
            let bind = if host.is_empty() {
                std::net::TcpListener::bind(
                    &[
                        addr,
                        SocketAddr::new(IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED), port),
                    ][..],
                )
            } else {
                std::net::TcpListener::bind(addr)
            };
            let std_listener = match bind {
                Ok(l) => l,
                Err(e) => {
                    let exc = net_error(scope, "listen", &e, Some(&host), Some(port))?;
                    scope.throw_exception(exc);
                    return None;
                }
            };
            if let Err(e) = std_listener.set_nonblocking(true) {
                let exc = net_error(scope, "listen", &e, Some(&host), Some(port))?;
                scope.throw_exception(exc);
                return None;
            }
            let local = std_listener.local_addr().unwrap_or(addr);
            let runtime = scope.get_slot_mut::<Runtime>()?;
            let handle = runtime.io.handle();
            let _guard = handle.enter();
            let listener = match TcpListener::from_std(std_listener) {
                Ok(l) => l,
                Err(e) => {
                    let exc = net_error(scope, "listen", &e, Some(&host), Some(port))?;
                    scope.throw_exception(exc);
                    return None;
                }
            };
            let id = runtime.net.next_id;
            runtime.net.next_id = id.wrapping_add(1);
            runtime.net.servers.insert(
                id,
                TcpServerHandle {
                    listener: Arc::new(SyncMutex::new(Some(listener))),
                    cancel: CancellationToken::new(),
                    refed: true,
                    active_accept_job: None,
                },
            );
            let obj = v8::Object::new(scope);
            let k = js_string(scope, "id");
            let v = v8::Integer::new_from_unsigned(scope, id).into();
            obj.set(scope, k, v)?;
            let ak = js_string(scope, "address");
            let av = js_string(scope, &local.ip().to_string());
            obj.set(scope, ak, av)?;
            let fk = js_string(scope, "family");
            let fv = js_string(scope, family_str(&local));
            obj.set(scope, fk, fv)?;
            let pk = js_string(scope, "port");
            let pv = v8::Integer::new_from_unsigned(scope, local.port() as u32).into();
            obj.set(scope, pk, pv)?;
            Some(obj.into())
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
                        listener.poll_accept(cx).map(|result| match result {
                            Ok((stream, peer)) => {
                                let local = stream.local_addr().unwrap_or(peer);
                                AcceptOutcome::Accepted(stream, local, peer)
                            }
                            Err(e) => AcceptOutcome::Failed(e),
                        })
                    });
                    tokio::select! {
                        _ = cancel.cancelled() => AcceptOutcome::Closed,
                        result = accept => result,
                    }
                },
                |scope, outcome| match outcome {
                    AcceptOutcome::Accepted(stream, local, peer) => {
                        let runtime = scope.get_slot_mut::<Runtime>()?;
                        let id = runtime.net.next_id;
                        runtime.net.next_id = id.wrapping_add(1);
                        let (reader, writer) = stream.into_split();
                        runtime.net.sockets.insert(
                            id,
                            TcpHandle {
                                reader: Arc::new(Mutex::new(reader)),
                                writer: Arc::new(Mutex::new(writer)),
                                cancel: CancellationToken::new(),
                                refed: true,
                                active_read_job: None,
                            },
                        );
                        Some(Ok(make_conn_info(scope, id, local, peer)?))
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
