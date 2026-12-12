use crate::{
    Runtime,
    builtins::net::io_error_code,
    host::{byte_array, string},
    js_string,
};
use std::{
    collections::HashMap,
    ffi::CString,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
};
use tokio::net::UdpSocket;
use tokio_util::sync::CancellationToken;
use v8::{Global, Local, PinScope, Value};

#[cfg(unix)]
use crate::host::bytes;
#[cfg(unix)]
use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};

#[derive(Default)]
pub struct Dgram {
    sockets: HashMap<u32, UdpHandle>,
    next_id: u32,
}

enum UdpState {
    Unbound(std::net::UdpSocket),
    Bound(Arc<UdpSocket>),
}

struct UdpHandle {
    family: u8, // 4 or 6
    state: Option<UdpState>,
    cancel: CancellationToken,
    refed: bool,
    active_recv_job: Option<usize>,
    connected_peer: Option<SocketAddr>,
}

impl UdpHandle {
    #[cfg(unix)]
    fn raw_fd(&self) -> Option<RawFd> {
        match self.state.as_ref()? {
            UdpState::Unbound(s) => Some(s.as_raw_fd()),
            UdpState::Bound(s) => Some(s.as_raw_fd()),
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        match self.state.as_ref() {
            Some(UdpState::Unbound(s)) => s.local_addr(),
            Some(UdpState::Bound(s)) => s.local_addr(),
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
fn create_raw_udp(family: u8, reuse_addr: bool) -> io::Result<std::net::UdpSocket> {
    let domain = if family == 6 {
        libc::AF_INET6
    } else {
        libc::AF_INET
    };
    #[cfg(target_vendor = "apple")]
    let socket_type = libc::SOCK_DGRAM;
    #[cfg(not(target_vendor = "apple"))]
    let socket_type = libc::SOCK_DGRAM | libc::SOCK_CLOEXEC;
    let fd = unsafe { libc::socket(domain, socket_type, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let sock = unsafe { std::net::UdpSocket::from_raw_fd(fd) };
    #[cfg(target_vendor = "apple")]
    if unsafe { libc::fcntl(sock.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    sock.set_nonblocking(true)?;
    if reuse_addr {
        let one: libc::c_int = 1;
        let rc = unsafe {
            libc::setsockopt(
                sock.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_REUSEADDR,
                &one as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(sock)
}

#[cfg(unix)]
fn bind_raw(fd: RawFd, addr: SocketAddr) -> io::Result<()> {
    let rc = match addr {
        SocketAddr::V4(v4) => {
            let mut sa: libc::sockaddr_in = unsafe { std::mem::zeroed() };
            sa.sin_family = libc::AF_INET as libc::sa_family_t;
            sa.sin_port = v4.port().to_be();
            sa.sin_addr = libc::in_addr {
                s_addr: u32::from(*v4.ip()).to_be(),
            };
            unsafe {
                libc::bind(
                    fd,
                    &sa as *const _ as *const libc::sockaddr,
                    std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
                )
            }
        }
        SocketAddr::V6(v6) => {
            let mut sa: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
            sa.sin6_family = libc::AF_INET6 as libc::sa_family_t;
            sa.sin6_port = v6.port().to_be();
            sa.sin6_addr = libc::in6_addr {
                s6_addr: v6.ip().octets(),
            };
            sa.sin6_scope_id = v6.scope_id();
            unsafe {
                libc::bind(
                    fd,
                    &sa as *const _ as *const libc::sockaddr,
                    std::mem::size_of::<libc::sockaddr_in6>() as libc::socklen_t,
                )
            }
        }
    };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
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
        if !ifa.ifa_addr.is_null() && unsafe { (*ifa.ifa_addr).sa_family as i32 } == libc::AF_INET6 {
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

#[cfg(unix)]
fn parse_ipv6_iface_index(iface: Option<&str>, fallback_addr: Option<Ipv6Addr>) -> u32 {
    if let Some(s) = iface {
        let name = s.split('%').last().unwrap_or(s);
        if let Ok(cname) = CString::new(name) {
            let idx = unsafe { libc::if_nametoindex(cname.as_ptr()) };
            if idx != 0 {
                return idx;
            }
        }
        if let Ok(ip) = s.parse::<Ipv6Addr>() {
            let idx = find_ipv6_scope_id(ip);
            if idx != 0 {
                return idx;
            }
        }
    }
    if let Some(ip) = fallback_addr {
        let idx = find_ipv6_scope_id(ip);
        if idx != 0 {
            return idx;
        }
    }
    0
}

#[cfg(unix)]
fn ensure_bound(
    runtime: &mut Runtime,
    id: u32,
    bind_addr: Option<SocketAddr>,
) -> io::Result<(Arc<UdpSocket>, SocketAddr)> {
    let handle = runtime
        .dgram
        .sockets
        .get_mut(&id)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "closed"))?;
    match handle.state.take() {
        Some(UdpState::Bound(sock)) => {
            let local = sock.local_addr()?;
            handle.state = Some(UdpState::Bound(sock.clone()));
            Ok((sock, local))
        }
        Some(UdpState::Unbound(std_sock)) => {
            let addr = bind_addr.unwrap_or_else(|| {
                if handle.family == 6 {
                    SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)
                } else {
                    SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
                }
            });
            if let Err(e) = bind_raw(std_sock.as_raw_fd(), addr) {
                handle.state = Some(UdpState::Unbound(std_sock));
                return Err(e);
            }
            let local = std_sock.local_addr().unwrap_or(addr);
            let rt_handle = runtime.io.handle();
            let _guard = rt_handle.enter();
            let tokio_sock = Arc::new(UdpSocket::from_std(std_sock)?);
            handle.state = Some(UdpState::Bound(tokio_sock.clone()));
            Ok((tokio_sock, local))
        }
        None => Err(io::Error::new(io::ErrorKind::NotConnected, "closed")),
    }
}

#[cfg(unix)]
fn set_int_opt(fd: RawFd, level: libc::c_int, opt: libc::c_int, val: libc::c_int) -> io::Result<()> {
    let rc = unsafe {
        libc::setsockopt(
            fd,
            level,
            opt,
            &val as *const _ as *const libc::c_void,
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(unix)]
fn set_membership(
    fd: RawFd,
    family: u8,
    add: bool,
    mcast: &str,
    iface: Option<&str>,
) -> io::Result<()> {
    if family == 6 {
        let multi: Ipv6Addr = mcast
            .parse()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid ipv6"))?;
        let ifindex = parse_ipv6_iface_index(iface, None);
        let mreq = libc::ipv6_mreq {
            ipv6mr_multiaddr: libc::in6_addr {
                s6_addr: multi.octets(),
            },
            ipv6mr_interface: ifindex,
        };
        #[cfg(target_vendor = "apple")]
        let opt = if add {
            libc::IPV6_JOIN_GROUP
        } else {
            libc::IPV6_LEAVE_GROUP
        };
        #[cfg(not(target_vendor = "apple"))]
        let opt = if add {
            libc::IPV6_ADD_MEMBERSHIP
        } else {
            libc::IPV6_DROP_MEMBERSHIP
        };
        let rc = unsafe {
            libc::setsockopt(
                fd,
                libc::IPPROTO_IPV6,
                opt,
                &mreq as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::ipv6_mreq>() as libc::socklen_t,
            )
        };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
    } else {
        let multi: Ipv4Addr = mcast
            .parse()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid ipv4"))?;
        let iface_ip: Ipv4Addr = match iface {
            Some(s) if !s.is_empty() => s
                .parse()
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid iface"))?,
            _ => Ipv4Addr::UNSPECIFIED,
        };
        let mreq = libc::ip_mreq {
            imr_multiaddr: libc::in_addr {
                s_addr: u32::from(multi).to_be(),
            },
            imr_interface: libc::in_addr {
                s_addr: u32::from(iface_ip).to_be(),
            },
        };
        let opt = if add {
            libc::IP_ADD_MEMBERSHIP
        } else {
            libc::IP_DROP_MEMBERSHIP
        };
        let rc = unsafe {
            libc::setsockopt(
                fd,
                libc::IPPROTO_IP,
                opt,
                &mreq as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::ip_mreq>() as libc::socklen_t,
            )
        };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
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
            addr.sin6_addr = libc::in6_addr { s6_addr: ip.octets() };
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
            #[cfg(unix)]
            let sock = match create_raw_udp(family, reuse_addr) {
                Ok(s) => s,
                Err(e) => {
                    let exc = dgram_error(scope, "socket", &e)?;
                    scope.throw_exception(exc);
                    return None;
                }
            };
            #[cfg(not(unix))]
            let sock = {
                let bind_a: SocketAddr = if family == 6 {
                    SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)
                } else {
                    SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
                };
                match std::net::UdpSocket::bind(bind_a) {
                    Ok(s) => {
                        let _ = s.set_nonblocking(true);
                        s
                    }
                    Err(e) => {
                        let exc = dgram_error(scope, "socket", &e)?;
                        scope.throw_exception(exc);
                        return None;
                    }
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
                    connected_peer: None,
                },
            );
            Some(v8::Integer::new_from_unsigned(scope, id).into())
        }
        "bind" => {
            let id = args.get(2).uint32_value(scope)?;
            let address = string(scope, args.get(3));
            let port = args.get(4).uint32_value(scope).unwrap_or(0) as u16;
            let runtime = scope.get_slot_mut::<Runtime>()?;
            let family = runtime.dgram.sockets.get(&id).map(|h| h.family).unwrap_or(4);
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
            #[cfg(unix)]
            match ensure_bound(runtime, id, Some(SocketAddr::new(ip, port))) {
                Ok((_, local)) => addr_to_v8(scope, local),
                Err(e) => {
                    let exc = dgram_error(scope, "bind", &e)?;
                    scope.throw_exception(exc);
                    None
                }
            }
            #[cfg(not(unix))]
            {
                let _ = (ip, port);
                None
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
            #[cfg(unix)]
            {
                let (sock, _) = match ensure_bound(runtime, id, None) {
                    Ok(v) => v,
                    Err(e) => {
                        let exc = dgram_error(scope, "connect", &e)?;
                        scope.throw_exception(exc);
                        return None;
                    }
                };
                let fd = sock.as_raw_fd();
                let rc = match peer {
                    SocketAddr::V4(v4) => {
                        let mut sa: libc::sockaddr_in = unsafe { std::mem::zeroed() };
                        sa.sin_family = libc::AF_INET as libc::sa_family_t;
                        sa.sin_port = v4.port().to_be();
                        sa.sin_addr = libc::in_addr {
                            s_addr: u32::from(*v4.ip()).to_be(),
                        };
                        unsafe {
                            libc::connect(
                                fd,
                                &sa as *const _ as *const libc::sockaddr,
                                std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
                            )
                        }
                    }
                    SocketAddr::V6(v6) => {
                        let mut sa: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
                        sa.sin6_family = libc::AF_INET6 as libc::sa_family_t;
                        sa.sin6_port = v6.port().to_be();
                        sa.sin6_addr = libc::in6_addr {
                            s6_addr: v6.ip().octets(),
                        };
                        unsafe {
                            libc::connect(
                                fd,
                                &sa as *const _ as *const libc::sockaddr,
                                std::mem::size_of::<libc::sockaddr_in6>() as libc::socklen_t,
                            )
                        }
                    }
                };
                if rc < 0 {
                    let err = io::Error::last_os_error();
                    let exc = dgram_error(scope, "connect", &err)?;
                    scope.throw_exception(exc);
                    return None;
                }
                if let Some(h) = runtime.dgram.sockets.get_mut(&id) {
                    h.connected_peer = Some(peer);
                }
                addr_to_v8(scope, peer)
            }
            #[cfg(not(unix))]
            {
                let _ = peer;
                None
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
                    let mut buf = vec![0u8; 65536];
                    tokio::select! {
                        _ = cancel.cancelled() => Ok(None),
                        res = sock.recv_from(&mut buf) => match res {
                            Ok((n, peer)) => {
                                buf.truncate(n);
                                Ok(Some((buf, peer)))
                            }
                            Err(e) => Err(e),
                        }
                    }
                },
                |scope, result| match result {
                    Ok(Some((data, peer))) => {
                        let obj = v8::Object::new(scope);
                        let size = data.len() as u32;
                        let dk = js_string(scope, "data");
                        let dv = byte_array(scope, data)?;
                        obj.set(scope, dk, dv)?;
                        let ak = js_string(scope, "address");
                        let av = js_string(scope, &peer.ip().to_string());
                        obj.set(scope, ak, av)?;
                        let fk = js_string(scope, "family");
                        let fv = js_string(scope, if peer.is_ipv6() { "IPv6" } else { "IPv4" });
                        obj.set(scope, fk, fv)?;
                        let pk = js_string(scope, "port");
                        let pv = v8::Integer::new_from_unsigned(scope, peer.port() as u32).into();
                        obj.set(scope, pk, pv)?;
                        let sk = js_string(scope, "size");
                        let sv = v8::Integer::new_from_unsigned(scope, size).into();
                        obj.set(scope, sk, sv)?;
                        Some(Ok(obj.into()))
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
        #[cfg(not(unix))]
        "send" => None,
        #[cfg(unix)]
        "send" => {
            let id = args.get(2).uint32_value(scope)?;
            let data = bytes(scope, args.get(3))?;
            let port = args.get(4).uint32_value(scope).unwrap_or(0) as u16;
            let address = string(scope, args.get(5));
            let resolver = v8::PromiseResolver::new(scope)?;
            let global = Global::new(scope, resolver);
            let runtime = scope.get_slot_mut::<Runtime>()?;
            let (sock, _) = match ensure_bound(runtime, id, None) {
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
            runtime.io.submit(
                global,
                async move {
                    match target {
                        Some(addr) => sock.send_to(&data, addr).await,
                        None => sock.send(&data).await,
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
            #[cfg(unix)]
            {
                let id = args.get(2).uint32_value(scope)?;
                let val = args.get(3).int32_value(scope).unwrap_or(0);
                let runtime = scope.get_slot::<Runtime>()?;
                let Some(handle) = runtime.dgram.sockets.get(&id) else {
                    return Some(v8::undefined(scope).into());
                };
                let Some(fd) = handle.raw_fd() else {
                    return Some(v8::undefined(scope).into());
                };
                let res = match op.as_str() {
                    "setBroadcast" => set_int_opt(fd, libc::SOL_SOCKET, libc::SO_BROADCAST, val),
                    "setTTL" => {
                        if handle.family == 6 {
                            set_int_opt(fd, libc::IPPROTO_IPV6, libc::IPV6_UNICAST_HOPS, val)
                        } else {
                            set_int_opt(fd, libc::IPPROTO_IP, libc::IP_TTL, val)
                        }
                    }
                    "setMulticastTTL" => {
                        if handle.family == 6 {
                            set_int_opt(fd, libc::IPPROTO_IPV6, libc::IPV6_MULTICAST_HOPS, val)
                        } else {
                            set_int_opt(fd, libc::IPPROTO_IP, libc::IP_MULTICAST_TTL, val)
                        }
                    }
                    "setMulticastLoopback" => {
                        if handle.family == 6 {
                            set_int_opt(fd, libc::IPPROTO_IPV6, libc::IPV6_MULTICAST_LOOP, val)
                        } else {
                            set_int_opt(fd, libc::IPPROTO_IP, libc::IP_MULTICAST_LOOP, val)
                        }
                    }
                    _ => Ok(()),
                };
                if let Err(e) = res {
                    let exc = dgram_error(scope, &op, &e)?;
                    scope.throw_exception(exc);
                    return None;
                }
            }
            Some(v8::undefined(scope).into())
        }
        "setMulticastInterface" => {
            #[cfg(unix)]
            {
                let id = args.get(2).uint32_value(scope)?;
                let iface = string(scope, args.get(3))?;
                let runtime = scope.get_slot::<Runtime>()?;
                let Some(handle) = runtime.dgram.sockets.get(&id) else {
                    return Some(v8::undefined(scope).into());
                };
                let Some(fd) = handle.raw_fd() else {
                    return Some(v8::undefined(scope).into());
                };
                let res = if handle.family == 6 {
                    let idx = parse_ipv6_iface_index(Some(&iface), None) as libc::c_int;
                    set_int_opt(fd, libc::IPPROTO_IPV6, libc::IPV6_MULTICAST_IF, idx)
                } else {
                    match iface.parse::<Ipv4Addr>() {
                        Ok(ip) => {
                            let in_addr = libc::in_addr {
                                s_addr: u32::from(ip).to_be(),
                            };
                            let rc = unsafe {
                                libc::setsockopt(
                                    fd,
                                    libc::IPPROTO_IP,
                                    libc::IP_MULTICAST_IF,
                                    &in_addr as *const _ as *const libc::c_void,
                                    std::mem::size_of::<libc::in_addr>() as libc::socklen_t,
                                )
                            };
                            if rc < 0 {
                                Err(io::Error::last_os_error())
                            } else {
                                Ok(())
                            }
                        }
                        Err(_) => Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid iface")),
                    }
                };
                if let Err(e) = res {
                    let exc = dgram_error(scope, "setMulticastInterface", &e)?;
                    scope.throw_exception(exc);
                    return None;
                }
            }
            Some(v8::undefined(scope).into())
        }
        "addMembership" | "dropMembership" => {
            #[cfg(unix)]
            {
                let id = args.get(2).uint32_value(scope)?;
                let mcast = string(scope, args.get(3))?;
                let iface = if args.get(4).is_string() {
                    string(scope, args.get(4))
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
                let add = op == "addMembership";
                if let Err(e) = set_membership(fd, handle.family, add, &mcast, iface.as_deref()) {
                    let exc = dgram_error(scope, &op, &e)?;
                    scope.throw_exception(exc);
                    return None;
                }
            }
            Some(v8::undefined(scope).into())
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
        let socket = create_raw_udp(4, false).unwrap();
        let flags = unsafe { libc::fcntl(socket.as_raw_fd(), libc::F_GETFD) };
        assert!(flags >= 0);
        assert_ne!(flags & libc::FD_CLOEXEC, 0);
    }
}
