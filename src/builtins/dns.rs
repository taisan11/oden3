use crate::{
    Runtime,
    host::{byte_array, string},
    js_string,
};
use std::{
    ffi::{CStr, CString},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpStream, UdpSocket},
    sync::Semaphore,
    time,
};
use v8::{Global, Local, PinScope, Value};

pub struct Dns {
    lookup_sem: Arc<Semaphore>,
}

impl Default for Dns {
    fn default() -> Self {
        Self {
            lookup_sem: Arc::new(Semaphore::new(4)),
        }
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
    A {
        address: String,
        ttl: u32,
    },
    Aaaa {
        address: String,
        ttl: u32,
    },
    Cname(String),
    Ns(String),
    Ptr(String),
    Mx {
        exchange: String,
        priority: u16,
    },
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
fn do_lookup(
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
fn do_lookup(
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
    let rc = match ip {
        IpAddr::V4(v4) => {
            let mut sa: libc::sockaddr_in = unsafe { std::mem::zeroed() };
            sa.sin_family = libc::AF_INET as libc::sa_family_t;
            sa.sin_port = port.to_be();
            sa.sin_addr = libc::in_addr {
                s_addr: u32::from(v4).to_be(),
            };
            unsafe {
                libc::getnameinfo(
                    &sa as *const _ as *const libc::sockaddr,
                    std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
                    host_buf.as_mut_ptr() as *mut libc::c_char,
                    host_buf.len() as libc::socklen_t,
                    serv_buf.as_mut_ptr() as *mut libc::c_char,
                    serv_buf.len() as libc::socklen_t,
                    libc::NI_NAMEREQD,
                )
            }
        }
        IpAddr::V6(v6) => {
            let mut sa: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
            sa.sin6_family = libc::AF_INET6 as libc::sa_family_t;
            sa.sin6_port = port.to_be();
            sa.sin6_addr = libc::in6_addr {
                s6_addr: v6.octets(),
            };
            unsafe {
                libc::getnameinfo(
                    &sa as *const _ as *const libc::sockaddr,
                    std::mem::size_of::<libc::sockaddr_in6>() as libc::socklen_t,
                    host_buf.as_mut_ptr() as *mut libc::c_char,
                    host_buf.len() as libc::socklen_t,
                    serv_buf.as_mut_ptr() as *mut libc::c_char,
                    serv_buf.len() as libc::socklen_t,
                    libc::NI_NAMEREQD,
                )
            }
        }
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

fn rrtype_info(rrtype: &str) -> Option<(u16, &'static str)> {
    Some(match rrtype {
        "A" => (1, "queryA"),
        "NS" => (2, "queryNs"),
        "CNAME" => (5, "queryCname"),
        "SOA" => (6, "querySoa"),
        "PTR" => (12, "queryPtr"),
        "MX" => (15, "queryMx"),
        "TXT" => (16, "queryTxt"),
        "AAAA" => (28, "queryAaaa"),
        "SRV" => (33, "querySrv"),
        "NAPTR" => (35, "queryNaptr"),
        "TLSA" => (52, "queryTlsa"),
        "ANY" => (255, "queryAny"),
        "CAA" => (257, "queryCaa"),
        _ => return None,
    })
}

fn build_query(name: &str, qtype: u16, id: u16) -> Result<Vec<u8>, ()> {
    let mut buf = Vec::with_capacity(64);
    buf.extend_from_slice(&id.to_be_bytes());
    buf.extend_from_slice(&0x0100u16.to_be_bytes()); // RD=1
    buf.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
    buf.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT=0
    buf.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT=0
    buf.extend_from_slice(&1u16.to_be_bytes()); // ARCOUNT=1 (EDNS0 OPT)

    let trimmed = name.trim_end_matches('.');
    if !trimmed.is_empty() {
        for label in trimmed.split('.') {
            let bytes = label.as_bytes();
            if bytes.is_empty() || bytes.len() > 63 {
                return Err(());
            }
            buf.push(bytes.len() as u8);
            buf.extend_from_slice(bytes);
        }
    }
    buf.push(0);
    buf.extend_from_slice(&qtype.to_be_bytes());
    buf.extend_from_slice(&1u16.to_be_bytes()); // QCLASS=IN

    // EDNS0 OPT record (4096 byte UDP payload)
    buf.push(0);
    buf.extend_from_slice(&41u16.to_be_bytes());
    buf.extend_from_slice(&4096u16.to_be_bytes());
    buf.extend_from_slice(&0u32.to_be_bytes());
    buf.extend_from_slice(&0u16.to_be_bytes());
    Ok(buf)
}

fn read_name(packet: &[u8], mut offset: usize) -> Result<(String, usize), ()> {
    let mut labels = Vec::new();
    let mut jumped = false;
    let mut end_offset = offset;
    let mut jumps = 0;

    loop {
        if offset >= packet.len() {
            return Err(());
        }
        let len = packet[offset];
        if len == 0 {
            if !jumped {
                end_offset = offset + 1;
            }
            break;
        }
        if (len & 0xC0) == 0xC0 {
            if offset + 1 >= packet.len() {
                return Err(());
            }
            let ptr = (((len & 0x3F) as usize) << 8) | (packet[offset + 1] as usize);
            if !jumped {
                end_offset = offset + 2;
                jumped = true;
            }
            offset = ptr;
            jumps += 1;
            if jumps > 64 {
                return Err(());
            }
        } else {
            let len = len as usize;
            offset += 1;
            if offset + len > packet.len() {
                return Err(());
            }
            let label = String::from_utf8_lossy(&packet[offset..offset + len]).into_owned();
            labels.push(label);
            offset += len;
        }
    }
    Ok((labels.join("."), end_offset))
}

fn read_char_string(packet: &[u8], offset: usize) -> Result<(String, usize), ()> {
    if offset >= packet.len() {
        return Err(());
    }
    let len = packet[offset] as usize;
    let start = offset + 1;
    let end = start + len;
    if end > packet.len() {
        return Err(());
    }
    Ok((
        String::from_utf8_lossy(&packet[start..end]).into_owned(),
        end,
    ))
}

fn parse_response(
    packet: &[u8],
    expected_id: u16,
    qtype: u16,
    syscall: &'static str,
    hostname: &str,
) -> Result<Vec<Record>, DnsError> {
    if packet.len() < 12 {
        return Err(DnsError::new(
            "EBADRESP",
            syscall,
            Some(hostname.to_string()),
        ));
    }
    let id = u16::from_be_bytes([packet[0], packet[1]]);
    if id != expected_id {
        return Err(DnsError::new(
            "EBADRESP",
            syscall,
            Some(hostname.to_string()),
        ));
    }
    let flags = u16::from_be_bytes([packet[2], packet[3]]);
    let rcode = flags & 0x000F;
    match rcode {
        0 => {}
        1 => {
            return Err(DnsError::new(
                "EFORMERR",
                syscall,
                Some(hostname.to_string()),
            ));
        }
        2 => {
            return Err(DnsError::new(
                "ESERVFAIL",
                syscall,
                Some(hostname.to_string()),
            ));
        }
        3 => {
            return Err(DnsError::new(
                "ENOTFOUND",
                syscall,
                Some(hostname.to_string()),
            ));
        }
        4 => {
            return Err(DnsError::new(
                "ENOTIMP",
                syscall,
                Some(hostname.to_string()),
            ));
        }
        5 => {
            return Err(DnsError::new(
                "EREFUSED",
                syscall,
                Some(hostname.to_string()),
            ));
        }
        _ => {
            return Err(DnsError::new(
                "EBADRESP",
                syscall,
                Some(hostname.to_string()),
            ));
        }
    }

    let qdcount = u16::from_be_bytes([packet[4], packet[5]]) as usize;
    let ancount = u16::from_be_bytes([packet[6], packet[7]]) as usize;

    let mut offset = 12;
    for _ in 0..qdcount {
        let (_, next) = read_name(packet, offset)
            .map_err(|_| DnsError::new("EBADRESP", syscall, Some(hostname.to_string())))?;
        if next + 4 > packet.len() {
            return Err(DnsError::new(
                "EBADRESP",
                syscall,
                Some(hostname.to_string()),
            ));
        }
        offset = next + 4;
    }

    let mut records = Vec::new();
    for _ in 0..ancount {
        let (_, next) = read_name(packet, offset)
            .map_err(|_| DnsError::new("EBADRESP", syscall, Some(hostname.to_string())))?;
        if next + 10 > packet.len() {
            return Err(DnsError::new(
                "EBADRESP",
                syscall,
                Some(hostname.to_string()),
            ));
        }
        let rtype = u16::from_be_bytes([packet[next], packet[next + 1]]);
        let _rclass = u16::from_be_bytes([packet[next + 2], packet[next + 3]]);
        let ttl = u32::from_be_bytes([
            packet[next + 4],
            packet[next + 5],
            packet[next + 6],
            packet[next + 7],
        ]);
        let rdlen = u16::from_be_bytes([packet[next + 8], packet[next + 9]]) as usize;
        let rdata_start = next + 10;
        let rdata_end = rdata_start + rdlen;
        if rdata_end > packet.len() {
            return Err(DnsError::new(
                "EBADRESP",
                syscall,
                Some(hostname.to_string()),
            ));
        }
        offset = rdata_end;

        if qtype != 255 && rtype != qtype {
            continue;
        }

        match rtype {
            1 if rdlen == 4 => {
                let ip = Ipv4Addr::new(
                    packet[rdata_start],
                    packet[rdata_start + 1],
                    packet[rdata_start + 2],
                    packet[rdata_start + 3],
                );
                records.push(Record::A {
                    address: ip.to_string(),
                    ttl,
                });
            }
            28 if rdlen == 16 => {
                let mut octets = [0u8; 16];
                octets.copy_from_slice(&packet[rdata_start..rdata_end]);
                records.push(Record::Aaaa {
                    address: Ipv6Addr::from(octets).to_string(),
                    ttl,
                });
            }
            2 => {
                if let Ok((name, _)) = read_name(packet, rdata_start) {
                    records.push(Record::Ns(name));
                }
            }
            5 => {
                if let Ok((name, _)) = read_name(packet, rdata_start) {
                    records.push(Record::Cname(name));
                }
            }
            12 => {
                if let Ok((name, _)) = read_name(packet, rdata_start) {
                    records.push(Record::Ptr(name));
                }
            }
            15 if rdlen >= 2 => {
                let priority = u16::from_be_bytes([packet[rdata_start], packet[rdata_start + 1]]);
                if let Ok((exchange, _)) = read_name(packet, rdata_start + 2) {
                    records.push(Record::Mx { exchange, priority });
                }
            }
            16 => {
                let mut pos = rdata_start;
                let mut chunks = Vec::new();
                while pos < rdata_end {
                    if let Ok((s, next_pos)) = read_char_string(packet, pos) {
                        chunks.push(s);
                        pos = next_pos;
                    } else {
                        break;
                    }
                }
                records.push(Record::Txt(chunks));
            }
            6 => {
                if let Ok((nsname, p1)) = read_name(packet, rdata_start)
                    && let Ok((hostmaster, p2)) = read_name(packet, p1)
                    && p2 + 20 <= rdata_end
                {
                    let serial = u32::from_be_bytes([
                        packet[p2],
                        packet[p2 + 1],
                        packet[p2 + 2],
                        packet[p2 + 3],
                    ]);
                    let refresh = u32::from_be_bytes([
                        packet[p2 + 4],
                        packet[p2 + 5],
                        packet[p2 + 6],
                        packet[p2 + 7],
                    ]);
                    let retry = u32::from_be_bytes([
                        packet[p2 + 8],
                        packet[p2 + 9],
                        packet[p2 + 10],
                        packet[p2 + 11],
                    ]);
                    let expire = u32::from_be_bytes([
                        packet[p2 + 12],
                        packet[p2 + 13],
                        packet[p2 + 14],
                        packet[p2 + 15],
                    ]);
                    let minttl = u32::from_be_bytes([
                        packet[p2 + 16],
                        packet[p2 + 17],
                        packet[p2 + 18],
                        packet[p2 + 19],
                    ]);
                    records.push(Record::Soa {
                        nsname,
                        hostmaster,
                        serial,
                        refresh,
                        retry,
                        expire,
                        minttl,
                    });
                }
            }
            33 if rdlen >= 6 => {
                let priority = u16::from_be_bytes([packet[rdata_start], packet[rdata_start + 1]]);
                let weight = u16::from_be_bytes([packet[rdata_start + 2], packet[rdata_start + 3]]);
                let port = u16::from_be_bytes([packet[rdata_start + 4], packet[rdata_start + 5]]);
                if let Ok((name, _)) = read_name(packet, rdata_start + 6) {
                    records.push(Record::Srv {
                        name,
                        port,
                        priority,
                        weight,
                    });
                }
            }
            35 if rdlen >= 4 => {
                let order = u16::from_be_bytes([packet[rdata_start], packet[rdata_start + 1]]);
                let preference =
                    u16::from_be_bytes([packet[rdata_start + 2], packet[rdata_start + 3]]);
                if let Ok((flags, p1)) = read_char_string(packet, rdata_start + 4)
                    && let Ok((service, p2)) = read_char_string(packet, p1)
                    && let Ok((regexp, p3)) = read_char_string(packet, p2)
                    && let Ok((replacement, _)) = read_name(packet, p3)
                {
                    records.push(Record::Naptr {
                        flags,
                        service,
                        regexp,
                        replacement,
                        order,
                        preference,
                    });
                }
            }
            52 if rdlen >= 3 => {
                records.push(Record::Tlsa {
                    cert_usage: packet[rdata_start],
                    selector: packet[rdata_start + 1],
                    match_type: packet[rdata_start + 2],
                    data: packet[rdata_start + 3..rdata_end].to_vec(),
                });
            }
            257 if rdlen >= 2 => {
                let critical = packet[rdata_start];
                let tag_len = packet[rdata_start + 1] as usize;
                let tag_end = rdata_start + 2 + tag_len;
                if tag_end <= rdata_end {
                    let tag =
                        String::from_utf8_lossy(&packet[rdata_start + 2..tag_end]).into_owned();
                    let value = String::from_utf8_lossy(&packet[tag_end..rdata_end]).into_owned();
                    records.push(Record::Caa {
                        critical,
                        tag,
                        value,
                    });
                }
            }
            _ => {}
        }
    }

    if records.is_empty() {
        return Err(DnsError::new(
            "ENODATA",
            syscall,
            Some(hostname.to_string()),
        ));
    }
    Ok(records)
}

async fn query_tcp(server: SocketAddr, query: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut stream = time::timeout(Duration::from_secs(3), TcpStream::connect(server))
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "timeout"))??;
    let len = (query.len() as u16).to_be_bytes();
    stream.write_all(&len).await?;
    stream.write_all(query).await?;
    let mut rlen = [0u8; 2];
    time::timeout(Duration::from_secs(3), stream.read_exact(&mut rlen))
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "timeout"))??;
    let resp_len = u16::from_be_bytes(rlen) as usize;
    let mut resp = vec![0u8; resp_len];
    time::timeout(Duration::from_secs(3), stream.read_exact(&mut resp))
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "timeout"))??;
    Ok(resp)
}

async fn query_server(server: SocketAddr, query: &[u8]) -> std::io::Result<Vec<u8>> {
    let bind_addr: SocketAddr = if server.is_ipv6() {
        ([0u16; 8], 0).into()
    } else {
        ([0u8; 4], 0).into()
    };
    let sock = UdpSocket::bind(bind_addr).await?;
    sock.connect(server).await?;
    let mut buf = vec![0u8; 4096];
    for _ in 0..2 {
        sock.send(query).await?;
        match time::timeout(Duration::from_millis(2000), sock.recv(&mut buf)).await {
            Ok(Ok(n)) if n >= 12 => {
                let flags = u16::from_be_bytes([buf[2], buf[3]]);
                if (flags & 0x0200) != 0 {
                    // TC bit set: retry over TCP
                    return query_tcp(server, query).await;
                }
                buf.truncate(n);
                return Ok(buf);
            }
            Ok(Err(e)) => return Err(e),
            _ => continue,
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "timeout"))
}

async fn do_resolve(
    hostname: String,
    rrtype: String,
    servers: Vec<String>,
    syscall_override: Option<&'static str>,
) -> Result<(Vec<Record>, String), DnsError> {
    let (qtype, default_syscall) = rrtype_info(&rrtype)
        .ok_or_else(|| DnsError::new("EINVAL", "query", Some(hostname.clone())))?;
    let syscall = syscall_override.unwrap_or(default_syscall);
    let ascii = to_ascii_hostname(&hostname)
        .map_err(|_| DnsError::new("ENOTFOUND", syscall, Some(hostname.clone())))?;

    let mut id_bytes = [0u8; 2];
    let _ = getrandom::fill(&mut id_bytes);
    let id = u16::from_be_bytes(id_bytes);
    let query = build_query(&ascii, qtype, id)
        .map_err(|_| DnsError::new("EBADNAME", syscall, Some(hostname.clone())))?;

    let server_list = if servers.is_empty() {
        system_servers()
    } else {
        servers
    };

    let mut last_err = DnsError::new("ETIMEOUT", syscall, Some(hostname.clone()));
    for server in &server_list {
        let Some(addr) = parse_server_addr(server) else {
            continue;
        };
        match query_server(addr, &query).await {
            Ok(resp) => {
                return parse_response(&resp, id, qtype, syscall, &hostname)
                    .map(|recs| (recs, rrtype));
            }
            Err(e) => {
                let code = match e.kind() {
                    std::io::ErrorKind::ConnectionRefused => "ECONNREFUSED",
                    std::io::ErrorKind::TimedOut => "ETIMEOUT",
                    _ => "ECONNREFUSED",
                };
                last_err = DnsError::new(code, syscall, Some(hostname.clone()));
            }
        }
    }
    Err(last_err)
}

fn record_to_v8<'s>(
    scope: &mut PinScope<'s, '_>,
    rec: Record,
    include_type: bool,
    include_ttl: bool,
) -> Option<Local<'s, Value>> {
    let set_str = |scope: &mut PinScope<'s, '_>, obj: Local<'s, v8::Object>, k: &str, v: &str| {
        let key = js_string(scope, k);
        let val = js_string(scope, v);
        obj.set(scope, key, val)
    };
    let set_num = |scope: &mut PinScope<'s, '_>, obj: Local<'s, v8::Object>, k: &str, v: f64| {
        let key = js_string(scope, k);
        let val = v8::Number::new(scope, v).into();
        obj.set(scope, key, val)
    };

    match rec {
        Record::A { address, ttl } => {
            if !include_type && !include_ttl {
                return Some(js_string(scope, &address));
            }
            let obj = v8::Object::new(scope);
            set_str(scope, obj, "address", &address)?;
            set_num(scope, obj, "ttl", ttl as f64)?;
            if include_type {
                set_str(scope, obj, "type", "A")?;
            }
            Some(obj.into())
        }
        Record::Aaaa { address, ttl } => {
            if !include_type && !include_ttl {
                return Some(js_string(scope, &address));
            }
            let obj = v8::Object::new(scope);
            set_str(scope, obj, "address", &address)?;
            set_num(scope, obj, "ttl", ttl as f64)?;
            if include_type {
                set_str(scope, obj, "type", "AAAA")?;
            }
            Some(obj.into())
        }
        Record::Cname(val) => {
            if !include_type {
                return Some(js_string(scope, &val));
            }
            let obj = v8::Object::new(scope);
            set_str(scope, obj, "value", &val)?;
            set_str(scope, obj, "type", "CNAME")?;
            Some(obj.into())
        }
        Record::Ns(val) => {
            if !include_type {
                return Some(js_string(scope, &val));
            }
            let obj = v8::Object::new(scope);
            set_str(scope, obj, "value", &val)?;
            set_str(scope, obj, "type", "NS")?;
            Some(obj.into())
        }
        Record::Ptr(val) => {
            if !include_type {
                return Some(js_string(scope, &val));
            }
            let obj = v8::Object::new(scope);
            set_str(scope, obj, "value", &val)?;
            set_str(scope, obj, "type", "PTR")?;
            Some(obj.into())
        }
        Record::Mx { exchange, priority } => {
            let obj = v8::Object::new(scope);
            set_str(scope, obj, "exchange", &exchange)?;
            set_num(scope, obj, "priority", priority as f64)?;
            if include_type {
                set_str(scope, obj, "type", "MX")?;
            }
            Some(obj.into())
        }
        Record::Txt(chunks) => {
            let elems: Vec<Local<Value>> = chunks.iter().map(|s| js_string(scope, s)).collect();
            let arr = v8::Array::new_with_elements(scope, &elems);
            if !include_type {
                return Some(arr.into());
            }
            let obj = v8::Object::new(scope);
            let entries_key = js_string(scope, "entries");
            obj.set(scope, entries_key, arr.into())?;
            set_str(scope, obj, "type", "TXT")?;
            Some(obj.into())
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
            let obj = v8::Object::new(scope);
            set_str(scope, obj, "nsname", &nsname)?;
            set_str(scope, obj, "hostmaster", &hostmaster)?;
            set_num(scope, obj, "serial", serial as f64)?;
            set_num(scope, obj, "refresh", refresh as f64)?;
            set_num(scope, obj, "retry", retry as f64)?;
            set_num(scope, obj, "expire", expire as f64)?;
            set_num(scope, obj, "minttl", minttl as f64)?;
            if include_type {
                set_str(scope, obj, "type", "SOA")?;
            }
            Some(obj.into())
        }
        Record::Srv {
            name,
            port,
            priority,
            weight,
        } => {
            let obj = v8::Object::new(scope);
            set_str(scope, obj, "name", &name)?;
            set_num(scope, obj, "port", port as f64)?;
            set_num(scope, obj, "priority", priority as f64)?;
            set_num(scope, obj, "weight", weight as f64)?;
            if include_type {
                set_str(scope, obj, "type", "SRV")?;
            }
            Some(obj.into())
        }
        Record::Naptr {
            flags,
            service,
            regexp,
            replacement,
            order,
            preference,
        } => {
            let obj = v8::Object::new(scope);
            set_str(scope, obj, "flags", &flags)?;
            set_str(scope, obj, "service", &service)?;
            set_str(scope, obj, "regexp", &regexp)?;
            set_str(scope, obj, "replacement", &replacement)?;
            set_num(scope, obj, "order", order as f64)?;
            set_num(scope, obj, "preference", preference as f64)?;
            if include_type {
                set_str(scope, obj, "type", "NAPTR")?;
            }
            Some(obj.into())
        }
        Record::Tlsa {
            cert_usage,
            selector,
            match_type,
            data,
        } => {
            let obj = v8::Object::new(scope);
            set_num(scope, obj, "certUsage", cert_usage as f64)?;
            set_num(scope, obj, "selector", selector as f64)?;
            set_num(scope, obj, "match", match_type as f64)?;
            let data_val = byte_array(scope, data)?;
            let data_key = js_string(scope, "data");
            obj.set(scope, data_key, data_val)?;
            if include_type {
                set_str(scope, obj, "type", "TLSA")?;
            }
            Some(obj.into())
        }
        Record::Caa {
            critical,
            tag,
            value,
        } => {
            let obj = v8::Object::new(scope);
            set_num(scope, obj, "critical", critical as f64)?;
            set_str(scope, obj, &tag, &value)?;
            if include_type {
                set_str(scope, obj, "type", "CAA")?;
            }
            Some(obj.into())
        }
    }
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
            let (addrconfig, v4mapped, all) =
                (libc::AI_ADDRCONFIG, libc::AI_V4MAPPED, libc::AI_ALL);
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
            runtime.io.submit(
                global,
                async move {
                    let _permit = sem.acquire_owned().await;
                    match tokio::task::spawn_blocking(move || {
                        do_lookup(hostname, family, hints, order)
                    })
                    .await
                    {
                        Ok(res) => res,
                        Err(_) => Err(DnsError::new("EAI_FAIL", "getaddrinfo", None)),
                    }
                },
                |scope, result| match result {
                    Ok(addrs) => {
                        let mut elems = Vec::with_capacity(addrs.len());
                        for (addr, fam) in addrs {
                            let obj = v8::Object::new(scope);
                            let ak = js_string(scope, "address");
                            let av = js_string(scope, &addr);
                            obj.set(scope, ak, av)?;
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
                    match tokio::task::spawn_blocking(move || do_lookup_service(address, port))
                        .await
                    {
                        Ok(res) => res,
                        Err(_) => Err(DnsError::new("EAI_FAIL", "getnameinfo", None)),
                    }
                },
                |scope, result| match result {
                    Ok((host, serv)) => {
                        let obj = v8::Object::new(scope);
                        let hk = js_string(scope, "hostname");
                        let hv = js_string(scope, &host);
                        obj.set(scope, hk, hv)?;
                        let sk = js_string(scope, "service");
                        let sv = js_string(scope, &serv);
                        obj.set(scope, sk, sv)?;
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
            scope.get_slot_mut::<Runtime>()?.io.submit(
                global,
                async move {
                    (
                        do_resolve(hostname, rrtype, servers, syscall_override).await,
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
