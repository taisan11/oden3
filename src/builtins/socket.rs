use std::{
    io,
    net::{Shutdown, SocketAddr, ToSocketAddrs},
    time::Duration,
};
use tokio::{
    io::Interest,
    net::{
        TcpListener, TcpStream, UdpSocket,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::Mutex,
};
use tokio_util::sync::CancellationToken;

pub fn bind(address: impl ToSocketAddrs) -> io::Result<(std::net::TcpListener, SocketAddr)> {
    let listener = std::net::TcpListener::bind(address)?;
    listener.set_nonblocking(true)?;
    let address = listener.local_addr()?;
    Ok((listener, address))
}

pub fn register(listener: std::net::TcpListener) -> io::Result<TcpListener> {
    TcpListener::from_std(listener)
}

pub(super) struct UdpTransport {
    socket: UdpSocket,
    read: Mutex<(Box<[u8]>, Option<io::Error>)>,
}

impl UdpTransport {
    pub(super) fn open(
        ipv6: bool,
        reuse_addr: bool,
        ipv6_only: bool,
    ) -> io::Result<socket2::Socket> {
        let domain = if ipv6 {
            socket2::Domain::IPV6
        } else {
            socket2::Domain::IPV4
        };
        let socket =
            socket2::Socket::new(domain, socket2::Type::DGRAM, Some(socket2::Protocol::UDP))?;
        socket.set_nonblocking(true)?;
        if reuse_addr {
            socket.set_reuse_address(true)?;
        }
        if ipv6 {
            socket.set_only_v6(ipv6_only)?;
        }
        Ok(socket)
    }

    pub(super) fn register(socket: socket2::Socket) -> io::Result<Self> {
        Ok(Self {
            socket: UdpSocket::from_std(socket.into())?,
            read: Mutex::new((vec![0; 65536].into_boxed_slice(), None)),
        })
    }

    pub(super) fn socket(&self) -> &UdpSocket {
        &self.socket
    }

    pub(super) async fn recv_batch(&self) -> io::Result<Vec<(Vec<u8>, SocketAddr)>> {
        let mut read = self.read.lock().await;
        let (buffer, pending_error) = &mut *read;
        if let Some(err) = pending_error.take() {
            return Err(err);
        }
        let (size, peer) = self.socket.recv_from(buffer).await?;
        let mut packets = vec![(buffer[..size].to_vec(), peer)];
        for _ in 1..16 {
            match self.socket.try_recv_from(buffer) {
                Ok((size, peer)) => packets.push((buffer[..size].to_vec(), peer)),
                Err(err) => {
                    if err.kind() != io::ErrorKind::WouldBlock {
                        *pending_error = Some(err);
                    }
                    break;
                }
            }
        }
        Ok(packets)
    }

    pub(super) async fn send(&self, data: &[u8], target: Option<SocketAddr>) -> io::Result<usize> {
        match target {
            Some(address) => self.socket.send_to(data, address).await,
            None => self.socket.send(data).await,
        }
    }
}

pub struct TcpTransport {
    stream: TcpStream,
}

impl TcpTransport {
    pub fn new(stream: TcpStream) -> Self {
        Self { stream }
    }

    pub async fn connect(address: SocketAddr) -> io::Result<Self> {
        TcpStream::connect(address).await.map(Self::new)
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.stream.local_addr()
    }

    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.stream.peer_addr()
    }

    pub fn set_nodelay(&self, enabled: bool) -> io::Result<()> {
        self.stream.set_nodelay(enabled)
    }

    pub fn set_keepalive(&self, enabled: bool, delay: Duration) -> io::Result<()> {
        set_keepalive(&socket2::SockRef::from(&self.stream), enabled, delay)
    }

    pub(super) fn into_stream(self) -> TcpStream {
        self.stream
    }

    pub async fn write_all(&self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            self.stream.writable().await?;
            match self.stream.try_write(data) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(written) => data = &data[written..],
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    pub fn shutdown_write(&self) -> io::Result<()> {
        socket2::SockRef::from(&self.stream).shutdown(Shutdown::Write)
    }

    pub fn with_peer_monitor(stream: TcpStream) -> io::Result<(Self, PeerMonitor)> {
        stream.set_nodelay(true)?;
        let socket = stream.into_std()?;
        let peer = socket.try_clone()?;
        Ok((
            Self {
                stream: TcpStream::from_std(socket)?,
            },
            PeerMonitor(peer),
        ))
    }

    pub fn into_split(self) -> (OwnedReadHalf, OwnedWriteHalf) {
        self.stream.into_split()
    }

    #[cfg(test)]
    pub fn nodelay(&self) -> io::Result<bool> {
        self.stream.nodelay()
    }
}

pub(super) fn set_keepalive(
    socket: &socket2::Socket,
    enabled: bool,
    delay: Duration,
) -> io::Result<()> {
    if enabled && !delay.is_zero() {
        let keepalive = socket2::TcpKeepalive::new().with_time(delay);
        #[cfg(any(
            target_os = "android",
            target_os = "cygwin",
            target_os = "dragonfly",
            target_os = "emscripten",
            target_os = "freebsd",
            target_os = "fuchsia",
            target_os = "illumos",
            target_os = "ios",
            target_os = "linux",
            target_os = "macos",
            target_os = "netbsd",
            target_os = "nuttx",
            target_os = "tvos",
            target_os = "visionos",
            target_os = "watchos",
            target_os = "windows",
            all(target_os = "wasi", not(target_env = "p1")),
        ))]
        if socket
            .set_tcp_keepalive(
                &keepalive
                    .clone()
                    .with_interval(Duration::from_secs(1))
                    .with_retries(10),
            )
            .is_ok()
        {
            return Ok(());
        }
        socket.set_tcp_keepalive(&keepalive)
    } else {
        socket.set_keepalive(enabled)
    }
}

#[derive(Default)]
pub struct TcpReadBuffer {
    bytes: Vec<u8>,
    terminal: Option<io::Result<()>>,
}

impl TcpReadBuffer {
    pub async fn read_batch(&mut self, transport: &TcpTransport) -> io::Result<Option<Vec<u8>>> {
        const READ_SIZE: usize = 16 * 1024;
        if let Some(result) = self.terminal.take() {
            return result.map(|()| None);
        }
        let stream = &transport.stream;
        let mut end = 0;
        loop {
            if end == 0 {
                stream.readable().await?;
                if self.bytes.is_empty() {
                    self.bytes.resize(4 * READ_SIZE, 0);
                }
            }
            let limit = end + READ_SIZE;
            match stream.try_read(&mut self.bytes[end..limit]) {
                Ok(0) if end == 0 => return Ok(None),
                Ok(0) => {
                    self.terminal = Some(Ok(()));
                    break;
                }
                Ok(n) => {
                    end += n;
                    if n < READ_SIZE || end == self.bytes.len() {
                        break;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    if end != 0 {
                        break;
                    }
                }
                Err(error) if end == 0 => return Err(error),
                Err(error) => {
                    self.terminal = Some(Err(error));
                    break;
                }
            }
        }
        Ok(Some(self.bytes[..end].to_vec()))
    }
}

pub struct PeerMonitor(std::net::TcpStream);

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn tcp_options_change_on_the_underlying_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let transport = TcpTransport::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let _peer = listener.accept().await.unwrap();
        let socket = socket2::SockRef::from(&transport.stream);
        transport.set_nodelay(true).unwrap();
        transport
            .set_keepalive(true, Duration::from_secs(1))
            .unwrap();
        assert!(transport.nodelay().unwrap());
        assert!(socket.keepalive().unwrap());
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            assert_eq!(
                socket.tcp_keepalive_interval().unwrap(),
                Duration::from_secs(1)
            );
            assert_eq!(socket.tcp_keepalive_retries().unwrap(), 10);
        }
        transport.set_nodelay(false).unwrap();
        transport.set_keepalive(false, Duration::ZERO).unwrap();
        assert!(!transport.nodelay().unwrap());
        assert!(!socket.keepalive().unwrap());
    }
}

impl PeerMonitor {
    #[cfg(unix)]
    pub async fn wait_for_error(self, read_eof: CancellationToken) -> io::Result<()> {
        use tokio::io::unix::AsyncFd;

        let interest = Interest::READABLE | Interest::ERROR;
        // SAFETY: this registration owns the cloned socket and its descriptor cannot change.
        let socket = unsafe { AsyncFd::register_with_interest(self.0, interest)? };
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
    pub async fn wait_for_error(self, read_eof: CancellationToken) -> io::Result<()> {
        let socket = TcpStream::from_std(self.0)?;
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
}
