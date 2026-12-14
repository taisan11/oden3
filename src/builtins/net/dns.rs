use crate::{
    Runtime,
    host::{byte_array, set_str, string},
    js_string,
};
use hickory_resolver::{
    Hosts, NameServerPool, PoolContext, TlsConfig, TokioResolver,
    config::{NameServerConfig, ResolveHosts, ResolverConfig, ResolverOpts},
    net::{
        DnsError as HickoryDnsError, NetError,
        runtime::TokioRuntimeProvider,
        xfer::{DnsHandle, FirstAnswer},
    },
    proto::{
        op::{DnsRequestOptions, Query, ResponseCode},
        rr::{Name, RData, RecordType},
    },
};
use std::{
    collections::VecDeque,
    ffi::{CStr, CString},
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};
use tokio::sync::Semaphore;
use v8::{Global, Local, PinScope, Value};

pub struct Dns {
    pub resolver: Resolver,
    record_resolvers: VecDeque<(Vec<String>, RecordResolver)>,
    lookup_sem: Arc<Semaphore>,
}

impl Default for Dns {
    fn default() -> Self {
        Self {
            resolver: Resolver::default(),
            record_resolvers: VecDeque::new(),
            lookup_sem: Arc::new(Semaphore::new(4)),
        }
    }
}

type RecordResolver = Arc<[NameServerPool<TokioRuntimeProvider>]>;

impl Dns {
    fn records(&mut self, servers: Vec<String>) -> Result<RecordResolver, NetError> {
        const MAX_CONFIGS: usize = 8;
        let servers = if servers.is_empty() {
            system_servers()
        } else {
            servers
        };
        if let Some(index) = self
            .record_resolvers
            .iter()
            .position(|(s, _)| *s == servers)
        {
            let entry = self.record_resolvers.remove(index).unwrap();
            let resolver = entry.1.clone();
            self.record_resolvers.push_front(entry);
            return Ok(resolver);
        }
        let name_servers = servers
            .iter()
            .filter_map(|server| parse_server_addr(server))
            .map(name_server_config);
        let mut options = ResolverOpts::default();
        options.timeout = Duration::from_secs(3);
        let context = Arc::new(PoolContext::new(options, TlsConfig::new()?));
        let resolver: RecordResolver = name_servers
            .map(|server| {
                NameServerPool::from_config(
                    [server],
                    context.clone(),
                    TokioRuntimeProvider::default(),
                )
            })
            .collect();
        self.record_resolvers
            .push_front((servers, resolver.clone()));
        self.record_resolvers.truncate(MAX_CONFIGS);
        Ok(resolver)
    }
}

fn name_server_config(addr: SocketAddr) -> NameServerConfig {
    let mut config = NameServerConfig::udp_and_tcp(addr.ip());
    for connection in &mut config.connections {
        connection.port = addr.port();
    }
    config
}

async fn try_servers<'a, S, T, F>(
    servers: &'a [S],
    mut query: impl FnMut(&'a S) -> F,
) -> Result<T, NetError>
where
    F: Future<Output = Result<T, NetError>>,
{
    let mut last_error = NetError::NoConnections;
    for server in servers {
        match query(server).await {
            Err(err)
                if err.is_transport_error()
                    || response_code(&err) == Some(ResponseCode::ServFail) =>
            {
                last_error = err;
            }
            result => return result,
        }
    }
    Err(last_error)
}

#[derive(Clone, Default)]
pub struct Resolver(Arc<Mutex<Option<ResolverSnapshot>>>);

type FileStamp = Option<(SystemTime, u64)>;
type DnsFileStamps = [FileStamp; 2];

struct ResolverSnapshot {
    checked_at: Instant,
    stamps: DnsFileStamps,
    state: Arc<ResolverState>,
}

struct ResolverState {
    hosts: Arc<Hosts>,
    resolvers: Result<Vec<TokioResolver>, NetError>,
}

fn address_resolvers(
    config: ResolverConfig,
    mut options: ResolverOpts,
    hosts: &Arc<Hosts>,
) -> Result<Vec<TokioResolver>, NetError> {
    let (domain, search, servers) = config.into_parts();
    options.use_hosts_file = ResolveHosts::Never;
    if servers.len() > 1 {
        options.attempts = 0;
    }
    let build = |servers| -> Result<_, NetError> {
        let config = ResolverConfig::from_parts(domain.clone(), search.clone(), servers);
        let mut resolver =
            TokioResolver::builder_with_config(config, TokioRuntimeProvider::default())
                .with_options(options.clone())
                .build()?;
        resolver.set_hosts(hosts.clone());
        Ok(resolver)
    };
    if servers.is_empty() {
        return Ok(vec![build(servers)?]);
    }
    servers
        .into_iter()
        .map(|server| build(vec![server]))
        .collect()
}

fn system_hosts_path() -> Option<PathBuf> {
    #[cfg(unix)]
    let path = Some("/etc/hosts".into());
    #[cfg(windows)]
    let path = std::env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join("System32\\drivers\\etc\\hosts"));
    #[cfg(not(any(unix, windows)))]
    let path = None;
    path
}

fn file_stamp(path: &Path) -> FileStamp {
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.modified().ok()?, metadata.len()))
}

fn file_stamps(hosts: Option<&Path>) -> DnsFileStamps {
    [
        hosts.and_then(file_stamp),
        #[cfg(unix)]
        file_stamp(Path::new("/etc/resolv.conf")),
        #[cfg(not(unix))]
        None,
    ]
}

fn system_address_resolvers(hosts: &Arc<Hosts>) -> Result<Vec<TokioResolver>, NetError> {
    let (config, options) = hickory_resolver::system_conf::read_system_conf()?;
    address_resolvers(config, options, hosts)
}

fn load_resolver_state(hosts_path: Option<&Path>) -> ResolverState {
    let mut hosts = Hosts::default();
    if let Some(path) = hosts_path
        && let Ok(file) = std::fs::File::open(path)
        && hosts.read_hosts_conf(file).is_err()
    {
        hosts = Hosts::default();
    }
    let hosts = Arc::new(hosts);
    let resolvers = system_address_resolvers(&hosts);
    ResolverState { hosts, resolvers }
}

fn parse_legacy_ipv4(hostname: &str) -> Option<Ipv4Addr> {
    let mut parts = hostname.split('.').peekable();
    let mut address = 0u32;
    for index in 0..4 {
        let part = parts.next()?;
        let (digits, radix) =
            if let Some(hex) = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
                (hex, 16)
            } else if part.starts_with('0') {
                (part, 8)
            } else {
                (part, 10)
            };
        if digits.starts_with('+') {
            return None;
        }
        let value = u32::from_str_radix(digits, radix).ok()?;
        let remaining_bits = 8 * (3 - index);
        if parts.peek().is_none() {
            if value >> remaining_bits > 255 {
                return None;
            }
            return Some(Ipv4Addr::from(address | value));
        }
        if value > 255 {
            return None;
        }
        address |= value << remaining_bits;
    }
    None
}

impl Resolver {
    fn state(&self, hosts_path: impl FnOnce() -> Option<PathBuf>) -> Arc<ResolverState> {
        let mut snapshot = self.0.lock().unwrap();
        let now = Instant::now();
        if let Some(current) = snapshot.as_ref()
            && now.duration_since(current.checked_at) < Duration::from_secs(1)
        {
            return current.state.clone();
        }
        let hosts_path = hosts_path();
        let stamps = file_stamps(hosts_path.as_deref());
        if let Some(current) = snapshot.as_mut()
            && current.stamps == stamps
            && current.state.resolvers.is_ok()
        {
            current.checked_at = now;
            return current.state.clone();
        }
        let state = Arc::new(load_resolver_state(hosts_path.as_deref()));
        *snapshot = Some(ResolverSnapshot {
            checked_at: now,
            stamps,
            state: state.clone(),
        });
        state
    }

    async fn addresses(&self, hostname: &str, family: i32) -> Result<Vec<IpAddr>, NetError> {
        if let Ok(ip) = hostname.parse() {
            return Ok(vec![ip]);
        }
        if let Some(ip) = parse_legacy_ipv4(hostname) {
            return Ok(if family == 6 {
                Vec::new()
            } else {
                vec![ip.into()]
            });
        }
        let ascii =
            to_ascii_hostname(hostname).map_err(|_| NetError::Message("invalid hostname"))?;
        let name = Name::from_ascii(&ascii)?;
        let state = self.state(system_hosts_path);
        Self::lookup_addresses(&state, name, family).await
    }

    async fn lookup_addresses(
        state: &ResolverState,
        name: Name,
        family: i32,
    ) -> Result<Vec<IpAddr>, NetError> {
        let mut result = Vec::new();
        for kind in [RecordType::AAAA, RecordType::A] {
            if let Some(lookup) = state
                .hosts
                .lookup_static_host(&Query::query(name.clone(), kind))
            {
                result.extend(lookup.answers().iter().filter_map(|r| r.data.ip_addr()));
            }
        }
        if !result.is_empty() {
            result.retain(|ip| family == 0 || (family == 4) == ip.is_ipv4());
            return Ok(result);
        }
        let resolvers = state.resolvers.as_ref().map_err(Clone::clone)?;
        try_servers(resolvers, |resolver| {
            let name = name.clone();
            async move {
                match family {
                    4 | 6 => {
                        let kind = if family == 4 {
                            RecordType::A
                        } else {
                            RecordType::AAAA
                        };
                        let lookup = resolver.lookup(name, kind).await?;
                        Ok(lookup
                            .answers()
                            .iter()
                            .filter_map(|r| r.data.ip_addr())
                            .collect())
                    }
                    _ => Ok(resolver.lookup_ip(name).await?.iter().collect()),
                }
            }
        })
        .await
    }

    pub async fn socket_addrs(&self, hostname: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
        let addrs: Vec<_> = self
            .addresses(hostname, 0)
            .await
            .map_err(io::Error::other)?
            .into_iter()
            .map(|ip| SocketAddr::new(ip, port))
            .collect();
        if addrs.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::AddrNotAvailable,
                "no addresses found",
            ));
        }
        Ok(addrs)
    }
}

impl reqwest::dns::Resolve for Resolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let resolver = self.clone();
        Box::pin(async move {
            let addrs: reqwest::dns::Addrs =
                Box::new(resolver.socket_addrs(name.as_str(), 0).await?.into_iter());
            Ok(addrs)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hickory_resolver::proto::{
        op::Message,
        rr::{Record as DnsRecord, rdata::A},
    };
    use tokio::{net::UdpSocket, time::sleep};

    async fn dns_fixture(delay: Duration, ip: Option<Ipv4Addr>) -> SocketAddr {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = socket.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = [0; 512];
            while let Ok((size, peer)) = socket.recv_from(&mut buf).await {
                let request = Message::from_vec(&buf[..size]).unwrap();
                let query = &request.queries[0];
                let mut response = Message::response(request.metadata.id, request.metadata.op_code);
                response.queries.push(query.clone());
                if let Some(ip) = ip {
                    if query.query_type() == RecordType::A {
                        response.add_answer(DnsRecord::from_rdata(
                            query.name().clone(),
                            30,
                            RData::A(A(ip)),
                        ));
                    }
                } else {
                    response.metadata.response_code = ResponseCode::NXDomain;
                }
                sleep(delay).await;
                socket
                    .send_to(&response.to_vec().unwrap(), peer)
                    .await
                    .unwrap();
            }
        });
        addr
    }

    #[tokio::test]
    async fn shared_lookup_nameserver_order_and_timeout() {
        let expected = Ipv4Addr::new(192, 0, 2, 42);
        let answering = dns_fixture(Duration::from_millis(40), Some(expected)).await;
        let nxdomain = dns_fixture(Duration::ZERO, None).await;
        let silent = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        for (primary, secondary) in [
            (answering, nxdomain),
            (silent.local_addr().unwrap(), answering),
        ] {
            let hosts = Arc::new(Hosts::default());
            let resolvers = address_resolvers(
                ResolverConfig::from_name_servers(
                    [primary, secondary].map(name_server_config).to_vec(),
                ),
                ResolverOpts {
                    timeout: Duration::from_millis(500),
                    ..ResolverOpts::default()
                },
                &hosts,
            );
            let state = ResolverState { hosts, resolvers };
            for family in [4, 0] {
                assert_eq!(
                    Resolver::lookup_addresses(
                        &state,
                        Name::from_ascii("review.test.").unwrap(),
                        family,
                    )
                    .await
                    .unwrap(),
                    [IpAddr::from(expected)]
                );
            }
        }
    }

    #[tokio::test]
    async fn shared_lookup_reloads_hosts_after_check_interval() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hosts");
        let resolver = Resolver::default();
        let name = Name::from_ascii("reload.test.").unwrap();
        let lookup = async || {
            let state = resolver.state(|| Some(path.clone()));
            Resolver::lookup_addresses(&state, name.clone(), 4)
                .await
                .unwrap()
        };
        let initial = Ipv4Addr::new(192, 0, 2, 1);
        let updated = Ipv4Addr::new(192, 0, 2, 22);
        std::fs::write(&path, format!("{initial} reload.test\n")).unwrap();
        assert_eq!(lookup().await, [IpAddr::from(initial)]);
        std::fs::write(&path, format!("{updated} reload.test\n")).unwrap();
        assert_eq!(lookup().await, [IpAddr::from(initial)]);
        resolver.0.lock().unwrap().as_mut().unwrap().checked_at -= Duration::from_secs(1);
        assert_eq!(lookup().await, [IpAddr::from(updated)]);
    }
}

struct DnsError {
    code: &'static str,
    syscall: &'static str,
    hostname: Option<String>,
    message: String,
}

impl DnsError {
    fn new(code: &'static str, syscall: &'static str, hostname: Option<String>) -> Self {
        let message = match &hostname {
            Some(host) => format!("{syscall} {code} {host}"),
            None => format!("{syscall} {code}"),
        };
        Self {
            code,
            syscall,
            hostname,
            message,
        }
    }

    fn to_v8<'s>(&self, scope: &mut PinScope<'s, '_>) -> Option<Local<'s, Value>> {
        let mut properties = vec![
            ("code", self.code),
            ("errno", self.code),
            ("syscall", self.syscall),
        ];
        if let Some(hostname) = &self.hostname {
            properties.push(("hostname", hostname));
        }
        crate::host::coded_error(scope, &self.message, &properties)
    }
}

enum Record {
    A { address: String, ttl: u32 },
    Aaaa { address: String, ttl: u32 },
    Cname(String),
    Ns(String),
    Ptr(String),
    Mx { exchange: String, priority: u16 },
    Txt(Vec<String>),
    Soa {
        nsname: String,
        hostmaster: String,
        serial: u32,
        refresh: u32,
        retry: u32,
        expire: u32,
        minttl: u32,
    },
    Srv {
        name: String,
        port: u16,
        priority: u16,
        weight: u16,
    },
    Naptr {
        flags: String,
        service: String,
        regexp: String,
        replacement: String,
        order: u16,
        preference: u16,
    },
    Tlsa {
        cert_usage: u8,
        selector: u8,
        match_type: u8,
        data: Vec<u8>,
    },
    Caa {
        critical: u8,
        tag: String,
        value: String,
    },
}

impl Record {
    fn kind(&self) -> &'static str {
        match self {
            Record::A { .. } => "A",
            Record::Aaaa { .. } => "AAAA",
            Record::Cname(_) => "CNAME",
            Record::Ns(_) => "NS",
            Record::Ptr(_) => "PTR",
            Record::Mx { .. } => "MX",
            Record::Txt(_) => "TXT",
            Record::Soa { .. } => "SOA",
            Record::Srv { .. } => "SRV",
            Record::Naptr { .. } => "NAPTR",
            Record::Tlsa { .. } => "TLSA",
            Record::Caa { .. } => "CAA",
        }
    }
}

fn to_ascii_hostname(hostname: &str) -> Result<String, ()> {
    if hostname.is_ascii() {
        return Ok(hostname.to_string());
    }
    idna::domain_to_ascii_cow(hostname.as_bytes(), idna::AsciiDenyList::EMPTY)
        .map(|s| s.into_owned())
        .map_err(|_| ())
}

fn system_servers() -> Vec<String> {
    let mut servers = Vec::new();
    if let Ok(content) = std::fs::read_to_string("/etc/resolv.conf") {
        for line in content.lines() {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("nameserver")
                && let Some(ip) = rest.split_whitespace().next()
                && ip.parse::<IpAddr>().is_ok()
            {
                servers.push(ip.to_string());
            }
        }
    }
    if servers.is_empty() {
        servers.push("8.8.8.8".to_string());
        servers.push("8.8.4.4".to_string());
    }
    servers
}

fn parse_server_addr(server: &str) -> Option<SocketAddr> {
    if let Ok(sa) = server.parse::<SocketAddr>() {
        return Some(sa);
    }
    if let Ok(ip) = server.parse::<IpAddr>() {
        return Some(SocketAddr::new(ip, 53));
    }
    None
}

#[cfg(unix)]
fn system_lookup(
    hostname: String,
    family: i32,
    hints_flags: i32,
    order: String,
) -> Result<Vec<(String, u8)>, DnsError> {
    let ascii = to_ascii_hostname(&hostname)
        .map_err(|_| DnsError::new("ENOTFOUND", "getaddrinfo", Some(hostname.clone())))?;
    let c_host = CString::new(ascii.as_str())
        .map_err(|_| DnsError::new("ENOTFOUND", "getaddrinfo", Some(hostname.clone())))?;

    let ai_family = match family {
        4 => libc::AF_INET,
        6 => libc::AF_INET6,
        _ => libc::AF_UNSPEC,
    };

    let mut hints: libc::addrinfo = unsafe { std::mem::zeroed() };
    hints.ai_family = ai_family;
    hints.ai_socktype = libc::SOCK_STREAM;
    hints.ai_flags = hints_flags;

    let mut res: *mut libc::addrinfo = std::ptr::null_mut();
    let rc = unsafe { libc::getaddrinfo(c_host.as_ptr(), std::ptr::null(), &hints, &mut res) };
    if rc != 0 {
        let code = match rc {
            libc::EAI_NONAME => "ENOTFOUND",
            #[cfg(target_os = "linux")]
            libc::EAI_NODATA => "ENOTFOUND",
            libc::EAI_AGAIN => "EAI_AGAIN",
            libc::EAI_FAIL => "EAI_FAIL",
            libc::EAI_FAMILY => "EAI_FAMILY",
            libc::EAI_BADFLAGS => "EAI_BADFLAGS",
            libc::EAI_MEMORY => "EAI_MEMORY",
            libc::EAI_SERVICE => "EAI_SERVICE",
            libc::EAI_SOCKTYPE => "EAI_SOCKTYPE",
            _ => "ENOTFOUND",
        };
        return Err(DnsError::new(code, "getaddrinfo", Some(hostname)));
    }

    let mut out = Vec::new();
    let mut cur = res;
    while !cur.is_null() {
        let info = unsafe { &*cur };
        if !info.ai_addr.is_null() {
            if info.ai_family == libc::AF_INET {
                let sa = unsafe { &*(info.ai_addr as *const libc::sockaddr_in) };
                let ip = Ipv4Addr::from(u32::from_be(sa.sin_addr.s_addr)).to_string();
                if !out.iter().any(|(a, f)| a == &ip && *f == 4) {
                    out.push((ip, 4));
                }
            } else if info.ai_family == libc::AF_INET6 {
                let sa = unsafe { &*(info.ai_addr as *const libc::sockaddr_in6) };
                let ip = Ipv6Addr::from(sa.sin6_addr.s6_addr).to_string();
                if !out.iter().any(|(a, f)| a == &ip && *f == 6) {
                    out.push((ip, 6));
                }
            }
        }
        cur = info.ai_next;
    }
    unsafe { libc::freeaddrinfo(res) };

    if out.is_empty() {
        return Err(DnsError::new("ENOTFOUND", "getaddrinfo", Some(hostname)));
    }

    match order.as_str() {
        "ipv4first" => {
            let mut v4 = Vec::new();
            let mut v6 = Vec::new();
            for item in out {
                if item.1 == 4 {
                    v4.push(item);
                } else {
                    v6.push(item);
                }
            }
            v4.extend(v6);
            out = v4;
        }
        "ipv6first" => {
            let mut v6 = Vec::new();
            let mut v4 = Vec::new();
            for item in out {
                if item.1 == 6 {
                    v6.push(item);
                } else {
                    v4.push(item);
                }
            }
            v6.extend(v4);
            out = v6;
        }
        _ => {}
    }

    Ok(out)
}

#[cfg(not(unix))]
fn system_lookup(
    hostname: String,
    family: i32,
    _hints_flags: i32,
    order: String,
) -> Result<Vec<(String, u8)>, DnsError> {
    use std::net::ToSocketAddrs;
    let ascii = to_ascii_hostname(&hostname)
        .map_err(|_| DnsError::new("ENOTFOUND", "getaddrinfo", Some(hostname.clone())))?;
    let iter = (ascii.as_str(), 0u16)
        .to_socket_addrs()
        .map_err(|_| DnsError::new("ENOTFOUND", "getaddrinfo", Some(hostname.clone())))?;
    let mut out = Vec::new();
    for sa in iter {
        let (ip, fam) = match sa.ip() {
            IpAddr::V4(v4) => (v4.to_string(), 4u8),
            IpAddr::V6(v6) => (v6.to_string(), 6u8),
        };
        if family != 0 && family as u8 != fam {
            continue;
        }
        if !out.iter().any(|(a, f)| a == &ip && *f == fam) {
            out.push((ip, fam));
        }
    }
    if out.is_empty() {
        return Err(DnsError::new("ENOTFOUND", "getaddrinfo", Some(hostname)));
    }
    if order == "ipv4first" {
        out.sort_by_key(|(_, f)| if *f == 4 { 0 } else { 1 });
    } else if order == "ipv6first" {
        out.sort_by_key(|(_, f)| if *f == 6 { 0 } else { 1 });
    }
    Ok(out)
}

#[cfg(unix)]
fn do_lookup_service(address: String, port: u16) -> Result<(String, String), DnsError> {
    let ip: IpAddr = address
        .parse()
        .map_err(|_| DnsError::new("EINVAL", "getnameinfo", Some(address.clone())))?;
    let mut host_buf = [0u8; 1025];
    let mut serv_buf = [0u8; 32];
    let addr = socket2::SockAddr::from(SocketAddr::new(ip, port));
    let rc = unsafe {
        libc::getnameinfo(
            addr.as_ptr().cast(),
            addr.len(),
            host_buf.as_mut_ptr().cast(),
            host_buf.len() as libc::socklen_t,
            serv_buf.as_mut_ptr().cast(),
            serv_buf.len() as libc::socklen_t,
            libc::NI_NAMEREQD,
        )
    };
    if rc != 0 {
        let code = match rc {
            libc::EAI_NONAME => "ENOTFOUND",
            libc::EAI_AGAIN => "EAI_AGAIN",
            libc::EAI_FAIL => "EAI_FAIL",
            _ => "ENOTFOUND",
        };
        return Err(DnsError::new(code, "getnameinfo", Some(address)));
    }
    let host = unsafe { CStr::from_ptr(host_buf.as_ptr() as *const libc::c_char) }
        .to_string_lossy()
        .into_owned();
    let serv = unsafe { CStr::from_ptr(serv_buf.as_ptr() as *const libc::c_char) }
        .to_string_lossy()
        .into_owned();
    Ok((host, serv))
}

#[cfg(not(unix))]
fn do_lookup_service(address: String, port: u16) -> Result<(String, String), DnsError> {
    Ok((address, port.to_string()))
}

fn rrtype_info(rrtype: &str) -> Option<(RecordType, &'static str)> {
    Some(match rrtype {
        "A" => (RecordType::A, "queryA"),
        "NS" => (RecordType::NS, "queryNs"),
        "CNAME" => (RecordType::CNAME, "queryCname"),
        "SOA" => (RecordType::SOA, "querySoa"),
        "PTR" => (RecordType::PTR, "queryPtr"),
        "MX" => (RecordType::MX, "queryMx"),
        "TXT" => (RecordType::TXT, "queryTxt"),
        "AAAA" => (RecordType::AAAA, "queryAaaa"),
        "SRV" => (RecordType::SRV, "querySrv"),
        "NAPTR" => (RecordType::NAPTR, "queryNaptr"),
        "TLSA" => (RecordType::TLSA, "queryTlsa"),
        "ANY" => (RecordType::ANY, "queryAny"),
        "CAA" => (RecordType::CAA, "queryCaa"),
        _ => return None,
    })
}

fn record_from_hickory(record: &hickory_resolver::proto::rr::Record) -> Option<Record> {
    fn domain(name: &Name) -> String {
        let mut name = name.clone();
        name.set_fqdn(false);
        name.to_ascii()
    }

    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    Some(match &record.data {
        RData::A(ip) => Record::A {
            address: ip.0.to_string(),
            ttl: record.ttl,
        },
        RData::AAAA(ip) => Record::Aaaa {
            address: ip.0.to_string(),
            ttl: record.ttl,
        },
        RData::CNAME(name) => Record::Cname(domain(&name.0)),
        RData::NS(name) => Record::Ns(domain(&name.0)),
        RData::PTR(name) => Record::Ptr(domain(&name.0)),
        RData::MX(mx) => Record::Mx {
            exchange: domain(&mx.exchange),
            priority: mx.preference,
        },
        RData::TXT(txt) => Record::Txt(txt.txt_data.iter().map(|chunk| text(chunk)).collect()),
        RData::SOA(soa) => Record::Soa {
            nsname: domain(&soa.mname),
            hostmaster: domain(&soa.rname),
            serial: soa.serial,
            refresh: soa.refresh as u32,
            retry: soa.retry as u32,
            expire: soa.expire as u32,
            minttl: soa.minimum,
        },
        RData::SRV(srv) => Record::Srv {
            name: domain(&srv.target),
            port: srv.port,
            priority: srv.priority,
            weight: srv.weight,
        },
        RData::NAPTR(naptr) => Record::Naptr {
            flags: text(&naptr.flags),
            service: text(&naptr.services),
            regexp: text(&naptr.regexp),
            replacement: domain(&naptr.replacement),
            order: naptr.order,
            preference: naptr.preference,
        },
        RData::TLSA(tlsa) => Record::Tlsa {
            cert_usage: tlsa.cert_usage.into(),
            selector: tlsa.selector.into(),
            match_type: tlsa.matching.into(),
            data: tlsa.cert_data.clone(),
        },
        RData::CAA(caa) => Record::Caa {
            critical: caa.flags(),
            tag: caa.tag.clone(),
            value: text(&caa.value),
        },
        _ => return None,
    })
}

fn response_code(error: &NetError) -> Option<ResponseCode> {
    match error {
        NetError::Dns(HickoryDnsError::ResponseCode(code)) => Some(*code),
        NetError::Dns(HickoryDnsError::NoRecordsFound(records)) => Some(records.response_code),
        _ => None,
    }
}

fn lookup_error(error: NetError) -> &'static str {
    match response_code(&error) {
        Some(ResponseCode::NXDomain | ResponseCode::NoError) => "ENOTFOUND",
        Some(ResponseCode::ServFail) => "EAI_AGAIN",
        _ => match error {
            NetError::Proto(_) | NetError::Message("invalid hostname") => "ENOTFOUND",
            NetError::Timeout | NetError::Io(_) | NetError::NoConnections => "EAI_AGAIN",
            _ => "EAI_FAIL",
        },
    }
}

async fn do_lookup(
    resolver: Resolver,
    sem: Arc<Semaphore>,
    hostname: String,
    family: i32,
    hints: i32,
    order: String,
) -> Result<Vec<(String, u8)>, DnsError> {
    if let Ok(ip) = hostname.parse::<IpAddr>() {
        return Ok(vec![(ip.to_string(), if ip.is_ipv4() { 4 } else { 6 })]);
    }
    if hints != 0 {
        let _permit = sem.acquire_owned().await;
        return tokio::task::spawn_blocking(move || system_lookup(hostname, family, hints, order))
            .await
            .unwrap_or_else(|_| Err(DnsError::new("EAI_FAIL", "getaddrinfo", None)));
    }
    let ips = resolver
        .addresses(&hostname, family)
        .await
        .map_err(|error| {
            DnsError::new(lookup_error(error), "getaddrinfo", Some(hostname.clone()))
        })?;
    let mut out = Vec::with_capacity(ips.len());
    for ip in ips {
        let entry = (ip.to_string(), if ip.is_ipv4() { 4 } else { 6 });
        if !out.contains(&entry) {
            out.push(entry);
        }
    }
    if out.is_empty() {
        return Err(DnsError::new("ENOTFOUND", "getaddrinfo", Some(hostname)));
    }
    match order.as_str() {
        "ipv4first" => out.sort_by_key(|(_, family)| *family),
        "ipv6first" => out.sort_by_key(|(_, family)| std::cmp::Reverse(*family)),
        _ => {}
    }
    Ok(out)
}

fn query_error(error: NetError) -> &'static str {
    match response_code(&error) {
        Some(ResponseCode::NoError) => "ENODATA",
        Some(ResponseCode::NXDomain) => "ENOTFOUND",
        Some(ResponseCode::FormErr) => "EFORMERR",
        Some(ResponseCode::ServFail) => "ESERVFAIL",
        Some(ResponseCode::NotImp) => "ENOTIMP",
        Some(ResponseCode::Refused) => "EREFUSED",
        _ => match error {
            NetError::Timeout => "ETIMEOUT",
            NetError::Io(error) if error.kind() == io::ErrorKind::TimedOut => "ETIMEOUT",
            NetError::Io(_) | NetError::NoConnections => "ECONNREFUSED",
            _ => "EBADRESP",
        },
    }
}

async fn do_resolve(
    resolver: Result<RecordResolver, NetError>,
    hostname: String,
    rrtype: String,
    syscall_override: Option<&'static str>,
) -> Result<(Vec<Record>, String), DnsError> {
    let (qtype, default_syscall) = rrtype_info(&rrtype)
        .ok_or_else(|| DnsError::new("EINVAL", "query", Some(hostname.clone())))?;
    let syscall = syscall_override.unwrap_or(default_syscall);
    let error = |code| DnsError::new(code, syscall, Some(hostname.clone()));
    let ascii = to_ascii_hostname(&hostname).map_err(|_| error("ENOTFOUND"))?;
    let mut name = Name::from_ascii(&ascii).map_err(|_| error("EBADNAME"))?;
    name.set_fqdn(true);
    let resolver = resolver.map_err(|err| error(query_error(err)))?;
    let query = Query::query(name, qtype);
    let response = try_servers(&resolver, |server| {
        server
            .lookup(query.clone(), DnsRequestOptions::default())
            .first_answer()
    })
    .await
    .map_err(|err| error(query_error(err)))?;
    let records: Vec<_> = response
        .answers
        .iter()
        .filter(|record| qtype == RecordType::ANY || qtype == record.record_type())
        .filter_map(record_from_hickory)
        .collect();
    if records.is_empty() {
        return Err(error("ENODATA"));
    }
    Ok((records, rrtype))
}

fn record_to_v8<'s>(
    scope: &mut PinScope<'s, '_>,
    rec: Record,
    include_type: bool,
    include_ttl: bool,
) -> Option<Local<'s, Value>> {
    let set_num = |scope: &mut PinScope<'s, '_>, obj: Local<'s, v8::Object>, k: &str, v: f64| {
        let key = js_string(scope, k);
        let val = v8::Number::new(scope, v).into();
        obj.set(scope, key, val)
    };

    let kind = rec.kind();
    let obj = v8::Object::new(scope);
    match rec {
        Record::A { address, ttl } | Record::Aaaa { address, ttl } => {
            if !include_type && !include_ttl {
                return Some(js_string(scope, &address));
            }
            set_str(scope, obj, "address", &address)?;
            set_num(scope, obj, "ttl", ttl as f64)?;
        }
        Record::Cname(val) | Record::Ns(val) | Record::Ptr(val) => {
            if !include_type {
                return Some(js_string(scope, &val));
            }
            set_str(scope, obj, "value", &val)?;
        }
        Record::Mx { exchange, priority } => {
            set_str(scope, obj, "exchange", &exchange)?;
            set_num(scope, obj, "priority", priority as f64)?;
        }
        Record::Txt(chunks) => {
            let elems: Vec<Local<Value>> = chunks.iter().map(|s| js_string(scope, s)).collect();
            let arr = v8::Array::new_with_elements(scope, &elems);
            if !include_type {
                return Some(arr.into());
            }
            let entries_key = js_string(scope, "entries");
            obj.set(scope, entries_key, arr.into())?;
        }
        Record::Soa {
            nsname,
            hostmaster,
            serial,
            refresh,
            retry,
            expire,
            minttl,
        } => {
            set_str(scope, obj, "nsname", &nsname)?;
            set_str(scope, obj, "hostmaster", &hostmaster)?;
            set_num(scope, obj, "serial", serial as f64)?;
            set_num(scope, obj, "refresh", refresh as f64)?;
            set_num(scope, obj, "retry", retry as f64)?;
            set_num(scope, obj, "expire", expire as f64)?;
            set_num(scope, obj, "minttl", minttl as f64)?;
        }
        Record::Srv {
            name,
            port,
            priority,
            weight,
        } => {
            set_str(scope, obj, "name", &name)?;
            set_num(scope, obj, "port", port as f64)?;
            set_num(scope, obj, "priority", priority as f64)?;
            set_num(scope, obj, "weight", weight as f64)?;
        }
        Record::Naptr {
            flags,
            service,
            regexp,
            replacement,
            order,
            preference,
        } => {
            set_str(scope, obj, "flags", &flags)?;
            set_str(scope, obj, "service", &service)?;
            set_str(scope, obj, "regexp", &regexp)?;
            set_str(scope, obj, "replacement", &replacement)?;
            set_num(scope, obj, "order", order as f64)?;
            set_num(scope, obj, "preference", preference as f64)?;
        }
        Record::Tlsa {
            cert_usage,
            selector,
            match_type,
            data,
        } => {
            set_num(scope, obj, "certUsage", cert_usage as f64)?;
            set_num(scope, obj, "selector", selector as f64)?;
            set_num(scope, obj, "match", match_type as f64)?;
            let data_val = byte_array(scope, data)?;
            let data_key = js_string(scope, "data");
            obj.set(scope, data_key, data_val)?;
        }
        Record::Caa {
            critical,
            tag,
            value,
        } => {
            set_num(scope, obj, "critical", critical as f64)?;
            set_str(scope, obj, &tag, &value)?;
        }
    }
    if include_type {
        set_str(scope, obj, "type", kind)?;
    }
    Some(obj.into())
}

pub fn dispatch<'s>(
    scope: &mut PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
) -> Option<Local<'s, Value>> {
    let op = string(scope, args.get(1))?;
    match op.as_str() {
        "constants" => {
            let obj = v8::Object::new(scope);
            #[cfg(unix)]
            let (addrconfig, v4mapped, all) = (libc::AI_ADDRCONFIG, libc::AI_V4MAPPED, libc::AI_ALL);
            #[cfg(not(unix))]
            let (addrconfig, v4mapped, all) = (0, 0, 0);
            for (name, val) in [
                ("ADDRCONFIG", addrconfig),
                ("V4MAPPED", v4mapped),
                ("ALL", all),
            ] {
                let k = js_string(scope, name);
                let v = v8::Integer::new(scope, val).into();
                obj.set(scope, k, v)?;
            }
            Some(obj.into())
        }
        "systemServers" => {
            let servers = system_servers();
            let elems: Vec<Local<Value>> = servers.iter().map(|s| js_string(scope, s)).collect();
            Some(v8::Array::new_with_elements(scope, &elems).into())
        }
        "lookup" => {
            let hostname = string(scope, args.get(2))?;
            let family = args.get(3).int32_value(scope).unwrap_or(0);
            let hints = args.get(4).int32_value(scope).unwrap_or(0);
            let order = string(scope, args.get(5)).unwrap_or_else(|| "verbatim".to_string());
            let resolver = v8::PromiseResolver::new(scope)?;
            let global = Global::new(scope, resolver);
            let runtime = scope.get_slot_mut::<Runtime>()?;
            let sem = runtime.dns.lookup_sem.clone();
            let dns = runtime.dns.resolver.clone();
            runtime.io.submit(
                global,
                do_lookup(dns, sem, hostname, family, hints, order),
                |scope, result| match result {
                    Ok(addrs) => {
                        let mut elems = Vec::with_capacity(addrs.len());
                        for (addr, fam) in addrs {
                            let obj = v8::Object::new(scope);
                            set_str(scope, obj, "address", &addr)?;
                            let fk = js_string(scope, "family");
                            let fv = v8::Integer::new(scope, fam as i32).into();
                            obj.set(scope, fk, fv)?;
                            elems.push(obj.into());
                        }
                        Some(Ok(v8::Array::new_with_elements(scope, &elems).into()))
                    }
                    Err(err) => Some(Err(err.to_v8(scope)?)),
                },
            );
            Some(resolver.get_promise(scope).into())
        }
        "lookupService" => {
            let address = string(scope, args.get(2))?;
            let port = args.get(3).uint32_value(scope).unwrap_or(0) as u16;
            let resolver = v8::PromiseResolver::new(scope)?;
            let global = Global::new(scope, resolver);
            let runtime = scope.get_slot_mut::<Runtime>()?;
            let sem = runtime.dns.lookup_sem.clone();
            runtime.io.submit(
                global,
                async move {
                    let _permit = sem.acquire_owned().await;
                    match tokio::task::spawn_blocking(move || do_lookup_service(address, port)).await
                    {
                        Ok(res) => res,
                        Err(_) => Err(DnsError::new("EAI_FAIL", "getnameinfo", None)),
                    }
                },
                |scope, result| match result {
                    Ok((host, serv)) => {
                        let obj = v8::Object::new(scope);
                        set_str(scope, obj, "hostname", &host)?;
                        set_str(scope, obj, "service", &serv)?;
                        Some(Ok(obj.into()))
                    }
                    Err(err) => Some(Err(err.to_v8(scope)?)),
                },
            );
            Some(resolver.get_promise(scope).into())
        }
        "resolve" => {
            let hostname = string(scope, args.get(2))?;
            let rrtype = string(scope, args.get(3))?;
            let ttl = args.get(4).is_true();
            let is_reverse = args.get(5).is_true();
            let mut servers = Vec::new();
            if let Ok(arr) = Local::<v8::Array>::try_from(args.get(6)) {
                for i in 0..arr.length() {
                    if let Some(item) = arr.get_index(scope, i)
                        && let Some(s) = string(scope, item)
                    {
                        servers.push(s);
                    }
                }
            }
            let resolver = v8::PromiseResolver::new(scope)?;
            let global = Global::new(scope, resolver);
            let syscall_override = if is_reverse {
                Some("getHostByAddr")
            } else {
                None
            };
            let runtime = scope.get_slot_mut::<Runtime>()?;
            let dns = runtime.dns.records(servers);
            runtime.io.submit(
                global,
                async move {
                    (
                        do_resolve(dns, hostname, rrtype, syscall_override).await,
                        ttl,
                    )
                },
                |scope, (result, include_ttl)| match result {
                    Ok((records, rrtype)) => {
                        if rrtype == "SOA" {
                            return match records.into_iter().next() {
                                Some(first) => Some(Ok(record_to_v8(scope, first, false, false)?)),
                                None => Some(Ok(v8::undefined(scope).into())),
                            };
                        }
                        let include_type = rrtype == "ANY";
                        let mut elems = Vec::with_capacity(records.len());
                        for rec in records {
                            elems.push(record_to_v8(scope, rec, include_type, include_ttl)?);
                        }
                        Some(Ok(v8::Array::new_with_elements(scope, &elems).into()))
                    }
                    Err(err) => Some(Err(err.to_v8(scope)?)),
                },
            );
            Some(resolver.get_promise(scope).into())
        }
        _ => None,
    }
}
