use std::{
    io,
    net::{SocketAddr, ToSocketAddrs},
};
use tokio::{
    io::Interest,
    net::{
        TcpListener, TcpStream,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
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

pub struct TcpTransport {
    stream: TcpStream,
}

impl TcpTransport {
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

pub struct PeerMonitor(std::net::TcpStream);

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
