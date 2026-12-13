use crate::{
    Runtime,
    builtins::{net::io_error_code, socket::UdpTransport},
    host::{byte_array, bytes, string},
    js_string,
};
use std::{
    collections::HashMap,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
};
use tokio_util::sync::CancellationToken;
use v8::{Global, Local, PinScope, Value};

use socket2::SockRef;
#[cfg(unix)]
use std::{
    ffi::CString,
    os::unix::io::{AsRawFd, RawFd},
};

#[derive(Default)]
pub struct Dgram {
    sockets: HashMap<u32, UdpHandle>,
    next_id: u32,
}

enum UdpState {
    Unbound(socket2::Socket),
    Bound(Arc<UdpTransport>),
}

struct UdpHandle {
    family: u8, // 4 or 6
    state: Option<UdpState>,
    cancel: CancellationToken,
    refed: bool,
    active_recv_job: Option<usize>,
}

impl UdpHandle {
    fn socket(&self) -> Option<SockRef<'_>> {
        match self.state.as_ref()? {
            UdpState::Unbound(s) => Some(SockRef::from(s)),
            UdpState::Bound(s) => Some(SockRef::from(s.socket())),
        }
    }

    #[cfg(unix)]
    fn raw_fd(&self) -> Option<RawFd> {
        match self.state.as_ref()? {
            UdpState::Unbound(s) => Some(s.as_raw_fd()),
            UdpState::Bound(s) => Some(s.socket().as_raw_fd()),
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        match self.state.as_ref() {
            Some(UdpState::Unbound(s)) => s.local_addr()?.as_socket().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "invalid socket address")
            }),
            Some(UdpState::Bound(s)) => s.socket().local_addr(),
            None => Err(io::Error::new(io::ErrorKind::NotConnected, "closed")),
        }
    }
}

fn dgram_error<'s>(
    scope: &mut PinScope<'s, '_>,
    syscall: &str,
    err: &io::Error,
) -> Option<Local<'s, Value>> {
    let code = io_error_code(err);
    let message = format!("{syscall} {code}");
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
    Some(exception)
}

fn addr_to_v8<'s>(scope: &mut PinScope<'s, '_>, addr: SocketAddr) -> Option<Local<'s, Value>> {
    let obj = v8::Object::new(scope);
    let ak = js_string(scope, "address");
    let av = js_string(scope, &addr.ip().to_string());
    obj.set(scope, ak, av)?;
    let fk = js_string(scope, "family");
    let fv = js_string(scope, if addr.is_ipv6() { "IPv6" } else { "IPv4" });
    obj.set(scope, fk, fv)?;
    let pk = js_string(scope, "port");
    let pv = v8::Integer::new_from_unsigned(scope, addr.port() as u32).into();
    obj.set(scope, pk, pv)?;
    Some(obj.into())
}

#[cfg(unix)]
fn find_ipv6_scope_id(addr: Ipv6Addr) -> u32 {
    let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut ifap) } != 0 {
        return 0;
    }
    let mut scope_id = 0u32;
    let mut cur = ifap;
    while !cur.is_null() {
        let ifa = unsafe { &*cur };
        if !ifa.ifa_addr.is_null() && unsafe { (*ifa.ifa_addr).sa_family as i32 } == libc::AF_INET6
        {
            let sa6 = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in6) };
            if Ipv6Addr::from(sa6.sin6_addr.s6_addr) == addr {
                scope_id = unsafe { libc::if_nametoindex(ifa.ifa_name) };
                break;
            }
        }
        cur = ifa.ifa_next;
    }
    unsafe { libc::freeifaddrs(ifap) };
    scope_id
}

fn parse_ipv6_iface_index(iface: Option<&str>, fallback_addr: Option<Ipv6Addr>) -> u32 {
    if let Some(s) = iface {
        let name = s.split('%').last().unwrap_or(s);
        if let Ok(index) = name.parse::<u32>() {
            return index;
        }
        #[cfg(unix)]
        if let Ok(cname) = CString::new(name) {
            let idx = unsafe { libc::if_nametoindex(cname.as_ptr()) };
            if idx != 0 {
                return idx;
            }
        }
        #[cfg(unix)]
        if let Ok(ip) = s.parse::<Ipv6Addr>() {
            let idx = find_ipv6_scope_id(ip);
            if idx != 0 {
                return idx;
            }
        }
    }
    #[cfg(unix)]
    if let Some(ip) = fallback_addr {
        let idx = find_ipv6_scope_id(ip);
        if idx != 0 {
            return idx;
        }
    }
    #[cfg(not(unix))]
    let _ = fallback_addr;
    0
}

fn multicast_option(
    socket: &socket2::Socket,
    family: u8,
    op: &str,
    address: &str,
    iface: Option<&str>,
) -> io::Result<()> {
    let invalid = |_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid multicast address or interface",
        )
    };
    if family == 6 {
        if op == "setMulticastInterface" {
            return socket.set_multicast_if_v6(parse_ipv6_iface_index(Some(address), None));
        }
        let group = address.parse::<Ipv6Addr>().map_err(invalid)?;
        let iface = parse_ipv6_iface_index(iface, None);
        if op == "addMembership" {
            socket.join_multicast_v6(&group, iface)
        } else {
            socket.leave_multicast_v6(&group, iface)
        }
    } else {
        let addr = address.parse::<Ipv4Addr>().map_err(invalid)?;
        if op == "setMulticastInterface" {
            return socket.set_multicast_if_v4(&addr);
        }
        let iface = match iface.filter(|s| !s.is_empty()) {
            Some(iface) => iface.parse::<Ipv4Addr>().map_err(invalid)?,
            None => Ipv4Addr::UNSPECIFIED,
        };
        if op == "addMembership" {
            socket.join_multicast_v4(&addr, &iface)
        } else {
            socket.leave_multicast_v4(&addr, &iface)
        }
    }
}

fn option_result<'s>(
    scope: &mut PinScope<'s, '_>,
    op: &str,
    result: io::Result<()>,
) -> Option<Local<'s, Value>> {
    if let Err(err) = result {
        let exc = dgram_error(scope, op, &err)?;
        scope.throw_exception(exc);
        return None;
    }
    Some(v8::undefined(scope).into())
}

fn ensure_bound(
    runtime: &mut Runtime,
    id: u32,
    bind_addr: Option<SocketAddr>,
) -> io::Result<Arc<UdpTransport>> {
    let handle = runtime
        .dgram
        .sockets
        .get_mut(&id)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "closed"))?;
    if let Some(UdpState::Bound(sock)) = &handle.state {
        return Ok(sock.clone());
    }
    match handle.state.take() {
        Some(UdpState::Unbound(socket)) => {
            let addr = bind_addr.unwrap_or_else(|| {
                if handle.family == 6 {
                    SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)
                } else {
                    SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
                }
            });
            if let Err(e) = socket.bind(&addr.into()) {
                handle.state = Some(UdpState::Unbound(socket));
                return Err(e);
            }
            let rt_handle = runtime.io.handle();
            let _guard = rt_handle.enter();
            let transport = Arc::new(UdpTransport::register(socket)?);
            handle.state = Some(UdpState::Bound(transport.clone()));
            Ok(transport)
        }
        Some(UdpState::Bound(_)) => unreachable!(),
        None => Err(io::Error::new(io::ErrorKind::NotConnected, "closed")),
    }
}

#[cfg(unix)]
fn set_ssm_membership(
    fd: RawFd,
    family: u8,
    add: bool,
    source: &str,
    group: &str,
    iface: Option<&str>,
) -> io::Result<()> {
    if family == 6 {
        let src_ip: Ipv6Addr = source
            .split('%')
            .next()
            .unwrap_or(source)
            .parse()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid ipv6 source"))?;
        let grp_ip: Ipv6Addr = group
            .parse()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid ipv6 group"))?;
        let ifindex = parse_ipv6_iface_index(iface, Some(src_ip));
        let mut gsr: libc::group_source_req = unsafe { std::mem::zeroed() };
        gsr.gsr_interface = ifindex;
        let mut group = gsr.gsr_group;
        let mut source = gsr.gsr_source;
        for (storage, ip) in [(&mut group, grp_ip), (&mut source, src_ip)] {
            let addr = unsafe { &mut *(std::ptr::from_mut(storage).cast::<libc::sockaddr_in6>()) };
            #[cfg(target_vendor = "apple")]
            {
                addr.sin6_len = std::mem::size_of::<libc::sockaddr_in6>() as u8;
            }
            addr.sin6_family = libc::AF_INET6 as libc::sa_family_t;
            addr.sin6_addr = libc::in6_addr {
                s6_addr: ip.octets(),
            };
        }
        gsr.gsr_group = group;
        gsr.gsr_source = source;
        let opt = if add {
            libc::MCAST_JOIN_SOURCE_GROUP
        } else {
            libc::MCAST_LEAVE_SOURCE_GROUP
        };
        let rc = unsafe {
            libc::setsockopt(
                fd,
                libc::IPPROTO_IPV6,
                opt,
                &gsr as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::group_source_req>() as libc::socklen_t,
            )
        };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
    } else {
        let src_ip: Ipv4Addr = source
            .parse()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid ipv4 source"))?;
        let grp_ip: Ipv4Addr = group
            .parse()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid ipv4 group"))?;
        let iface_ip: Ipv4Addr = match iface {
            Some(s) if !s.is_empty() => s
                .parse()
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid iface"))?,
            _ => Ipv4Addr::UNSPECIFIED,
        };
        let mreq = libc::ip_mreq_source {
            imr_multiaddr: libc::in_addr {
                s_addr: u32::from(grp_ip).to_be(),
            },
            imr_interface: libc::in_addr {
                s_addr: u32::from(iface_ip).to_be(),
            },
            imr_sourceaddr: libc::in_addr {
                s_addr: u32::from(src_ip).to_be(),
            },
        };
        let opt = if add {
            libc::IP_ADD_SOURCE_MEMBERSHIP
        } else {
            libc::IP_DROP_SOURCE_MEMBERSHIP
        };
        let rc = unsafe {
            libc::setsockopt(
                fd,
                libc::IPPROTO_IP,
                opt,
                &mreq as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::ip_mreq_source>() as libc::socklen_t,
            )
        };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let op = string(scope, args.get(1))?;
    match op.as_str() {
        "create" => {
            let family = args.get(2).uint32_value(scope).unwrap_or(4) as u8;
            let reuse_addr = args.get(3).is_true();
            let sock = match UdpTransport::open(family == 6, reuse_addr, args.get(4).is_true()) {
                Ok(s) => s,
                Err(e) => {
                    let exc = dgram_error(scope, "socket", &e)?;
                    scope.throw_exception(exc);
                    return None;
                }
            };
            let runtime = scope.get_slot_mut::<Runtime>()?;
            let id = runtime.dgram.next_id;
            runtime.dgram.next_id = id.wrapping_add(1);
            runtime.dgram.sockets.insert(
                id,
                UdpHandle {
                    family,
                    state: Some(UdpState::Unbound(sock)),
                    cancel: CancellationToken::new(),
                    refed: true,
                    active_recv_job: None,
                },
            );
            Some(v8::Integer::new_from_unsigned(scope, id).into())
        }
        "bind" => {
            let id = args.get(2).uint32_value(scope)?;
            let address = string(scope, args.get(3));
            let port = args.get(4).uint32_value(scope).unwrap_or(0) as u16;
            let runtime = scope.get_slot_mut::<Runtime>()?;
            let family = runtime
                .dgram
                .sockets
                .get(&id)
                .map(|h| h.family)
                .unwrap_or(4);
            let ip: IpAddr = match address.as_deref() {
                Some(s) if !s.is_empty() => match s.parse() {
                    Ok(ip) => ip,
                    Err(_) => {
                        let err = io::Error::new(io::ErrorKind::InvalidInput, "invalid address");
                        let exc = dgram_error(scope, "bind", &err)?;
                        scope.throw_exception(exc);
                        return None;
                    }
                },
                _ => {
                    if family == 6 {
                        IpAddr::V6(Ipv6Addr::UNSPECIFIED)
                    } else {
                        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
                    }
                }
            };
            match ensure_bound(runtime, id, Some(SocketAddr::new(ip, port)))
                .and_then(|sock| sock.socket().local_addr())
            {
                Ok(local) => addr_to_v8(scope, local),
                Err(e) => {
                    let exc = dgram_error(scope, "bind", &e)?;
                    scope.throw_exception(exc);
                    None
                }
            }
        }
        "connect" => {
            let id = args.get(2).uint32_value(scope)?;
            let address = string(scope, args.get(3))?;
            let port = args.get(4).uint32_value(scope).unwrap_or(0) as u16;
            let ip: IpAddr = match address.parse() {
                Ok(ip) => ip,
                Err(_) => {
                    let err = io::Error::new(io::ErrorKind::InvalidInput, "invalid address");
                    let exc = dgram_error(scope, "connect", &err)?;
                    scope.throw_exception(exc);
                    return None;
                }
            };
            let peer = SocketAddr::new(ip, port);
            let runtime = scope.get_slot_mut::<Runtime>()?;
            let result = ensure_bound(runtime, id, None)
                .and_then(|sock| SockRef::from(sock.socket()).connect(&peer.into()));
            match result {
                Ok(()) => addr_to_v8(scope, peer),
                Err(e) => {
                    let exc = dgram_error(scope, "connect", &e)?;
                    scope.throw_exception(exc);
                    None
                }
            }
        }
        "recv" => {
            let id = args.get(2).uint32_value(scope)?;
            let resolver = v8::PromiseResolver::new(scope)?;
            let global = Global::new(scope, resolver);
            let runtime = scope.get_slot_mut::<Runtime>()?;
            let Some(handle) = runtime.dgram.sockets.get(&id) else {
                let null_val = v8::null(scope).into();
                resolver.resolve(scope, null_val)?;
                return Some(resolver.get_promise(scope).into());
            };
            let Some(UdpState::Bound(sock)) = handle.state.as_ref() else {
                let null_val = v8::null(scope).into();
                resolver.resolve(scope, null_val)?;
                return Some(resolver.get_promise(scope).into());
            };
            let sock = sock.clone();
            let cancel = handle.cancel.clone();
            let refed = handle.refed;
            let job_id = runtime.io.submit_with_ref(
                global,
                refed,
                async move {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => Ok(None),
                        res = sock.recv_batch() => res.map(Some),
                    }
                },
                |scope, result| match result {
                    Ok(Some(packets)) => {
                        let array = v8::Array::new(scope, packets.len() as i32);
                        for (index, (data, peer)) in packets.into_iter().enumerate() {
                            let obj =
                                Local::<v8::Object>::try_from(addr_to_v8(scope, peer)?).ok()?;
                            let size = data.len() as u32;
                            let dk = js_string(scope, "data");
                            let dv = byte_array(scope, data)?;
                            obj.set(scope, dk, dv)?;
                            let sk = js_string(scope, "size");
                            let sv = v8::Integer::new_from_unsigned(scope, size).into();
                            obj.set(scope, sk, sv)?;
                            array.set_index(scope, index as u32, obj.into())?;
                        }
                        Some(Ok(array.into()))
                    }
                    Ok(None) => Some(Ok(v8::null(scope).into())),
                    Err(e) => Some(Err(dgram_error(scope, "recv", &e)?)),
                },
            );
            if let Some(handle) = scope.get_slot_mut::<Runtime>()?.dgram.sockets.get_mut(&id) {
                handle.active_recv_job = Some(job_id);
            }
            Some(resolver.get_promise(scope).into())
        }
        "send" => {
            let id = args.get(2).uint32_value(scope)?;
            let data = bytes(scope, args.get(3))?;
            let port = args.get(4).uint32_value(scope).unwrap_or(0) as u16;
            let address = string(scope, args.get(5));
            let resolver = v8::PromiseResolver::new(scope)?;
            let global = Global::new(scope, resolver);
            let runtime = scope.get_slot_mut::<Runtime>()?;
            let sock = match ensure_bound(runtime, id, None) {
                Ok(v) => v,
                Err(e) => {
                    let exc = dgram_error(scope, "send", &e)?;
                    resolver.reject(scope, exc)?;
                    return Some(resolver.get_promise(scope).into());
                }
            };
            let target: Option<SocketAddr> = match address {
                Some(ref a) if !a.is_empty() => match a.parse::<IpAddr>() {
                    Ok(ip) => Some(SocketAddr::new(ip, port)),
                    Err(_) => {
                        let err = io::Error::new(io::ErrorKind::InvalidInput, "invalid address");
                        let exc = dgram_error(scope, "send", &err)?;
                        resolver.reject(scope, exc)?;
                        return Some(resolver.get_promise(scope).into());
                    }
                },
                _ => None,
            };
            let cancel = runtime.dgram.sockets.get(&id)?.cancel.clone();
            runtime.io.submit(
                global,
                async move {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => Err(io::ErrorKind::NotConnected.into()),
                        res = sock.send(&data, target) => res,
                    }
                },
                |scope, result| match result {
                    Ok(n) => Some(Ok(v8::Integer::new_from_unsigned(scope, n as u32).into())),
                    Err(e) => Some(Err(dgram_error(scope, "send", &e)?)),
                },
            );
            Some(resolver.get_promise(scope).into())
        }
        "address" => {
            let id = args.get(2).uint32_value(scope)?;
            let runtime = scope.get_slot::<Runtime>()?;
            let Some(handle) = runtime.dgram.sockets.get(&id) else {
                let err = io::Error::new(io::ErrorKind::NotConnected, "closed");
                let exc = dgram_error(scope, "getsockname", &err)?;
                scope.throw_exception(exc);
                return None;
            };
            match handle.local_addr() {
                Ok(addr) => addr_to_v8(scope, addr),
                Err(e) => {
                    let exc = dgram_error(scope, "getsockname", &e)?;
                    scope.throw_exception(exc);
                    None
                }
            }
        }
        "close" => {
            let id = args.get(2).uint32_value(scope)?;
            if let Some(handle) = scope.get_slot_mut::<Runtime>()?.dgram.sockets.remove(&id) {
                handle.cancel.cancel();
            }
            Some(v8::undefined(scope).into())
        }
        "setRef" => {
            let id = args.get(2).uint32_value(scope)?;
            let refed = args.get(3).is_true();
            let runtime = scope.get_slot_mut::<Runtime>()?;
            if let Some(handle) = runtime.dgram.sockets.get_mut(&id) {
                handle.refed = refed;
                if let Some(job_id) = handle.active_recv_job {
                    runtime.io.set_ref(job_id, refed);
                }
            }
            Some(v8::undefined(scope).into())
        }
        "setBroadcast" | "setTTL" | "setMulticastTTL" | "setMulticastLoopback" => {
            let id = args.get(2).uint32_value(scope)?;
            let val = args.get(3).int32_value(scope).unwrap_or(0);
            let runtime = scope.get_slot::<Runtime>()?;
            let handle = runtime.dgram.sockets.get(&id)?;
            let socket = handle.socket()?;
            let res = match (op.as_str(), handle.family) {
                ("setBroadcast", _) => socket.set_broadcast(val != 0),
                ("setTTL", 6) => socket.set_unicast_hops_v6(val as u32),
                ("setTTL", _) => socket.set_ttl_v4(val as u32),
                ("setMulticastTTL", 6) => socket.set_multicast_hops_v6(val as u32),
                ("setMulticastTTL", _) => socket.set_multicast_ttl_v4(val as u32),
                ("setMulticastLoopback", 6) => socket.set_multicast_loop_v6(val != 0),
                _ => socket.set_multicast_loop_v4(val != 0),
            };
            option_result(scope, &op, res)
        }
        "setMulticastInterface" | "addMembership" | "dropMembership" => {
            let id = args.get(2).uint32_value(scope)?;
            let addr = string(scope, args.get(3))?;
            let iface = if args.get(4).is_string() {
                string(scope, args.get(4))
            } else {
                None
            };
            let runtime = scope.get_slot::<Runtime>()?;
            let handle = runtime.dgram.sockets.get(&id)?;
            let socket = handle.socket()?;
            let res = multicast_option(&socket, handle.family, &op, &addr, iface.as_deref());
            option_result(scope, &op, res)
        }
        "addSourceSpecificMembership" | "dropSourceSpecificMembership" => {
            #[cfg(unix)]
            {
                let id = args.get(2).uint32_value(scope)?;
                let source = string(scope, args.get(3))?;
                let group = string(scope, args.get(4))?;
                let iface = if args.get(5).is_string() {
                    string(scope, args.get(5))
                } else {
                    None
                };
                let runtime = scope.get_slot::<Runtime>()?;
                let Some(handle) = runtime.dgram.sockets.get(&id) else {
                    return Some(v8::undefined(scope).into());
                };
                let Some(fd) = handle.raw_fd() else {
                    return Some(v8::undefined(scope).into());
                };
                let add = op == "addSourceSpecificMembership";
                if let Err(e) =
                    set_ssm_membership(fd, handle.family, add, &source, &group, iface.as_deref())
                {
                    let exc = dgram_error(scope, &op, &e)?;
                    scope.throw_exception(exc);
                    return None;
                }
            }
            Some(v8::undefined(scope).into())
        }
        _ => None,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn raw_udp_socket_is_close_on_exec() {
        let socket = UdpTransport::open(false, false, false).unwrap();
        let flags = unsafe { libc::fcntl(socket.as_raw_fd(), libc::F_GETFD) };
        assert!(flags >= 0);
        assert_ne!(flags & libc::FD_CLOEXEC, 0);
    }
}
