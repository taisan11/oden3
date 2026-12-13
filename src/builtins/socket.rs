use std::{
    io::{self, IoSlice},
    net::{SocketAddr, ToSocketAddrs},
    pin::Pin,
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, Interest, ReadBuf},
    net::{TcpListener, TcpStream},
};
use tokio_util::sync::CancellationToken;

const COALESCE_LIMIT: usize = 4096;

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
    write_buffer: Vec<u8>,
}

impl TcpTransport {
    pub fn with_peer_monitor(stream: TcpStream) -> io::Result<(Self, PeerMonitor)> {
        stream.set_nodelay(true)?;
        let socket = stream.into_std()?;
        let peer = socket.try_clone()?;
        Ok((
            Self {
                stream: TcpStream::from_std(socket)?,
                write_buffer: Vec::new(),
            },
            PeerMonitor(peer),
        ))
    }

    #[cfg(test)]
    pub fn nodelay(&self) -> io::Result<bool> {
        self.stream.nodelay()
    }
}

impl AsyncRead for TcpTransport {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buffer)
    }
}

impl AsyncWrite for TcpTransport {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, data)
    }

    fn is_write_vectored(&self) -> bool {
        true
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if let [single] = data {
            return Pin::new(&mut this.stream).poll_write(cx, single);
        }
        let size: usize = data.iter().map(|slice| slice.len()).sum();
        if size > COALESCE_LIMIT {
            return Pin::new(&mut this.stream).poll_write_vectored(cx, data);
        }
        this.write_buffer.clear();
        this.write_buffer.reserve(size);
        for slice in data {
            this.write_buffer.extend_from_slice(slice);
        }
        Pin::new(&mut this.stream).poll_write(cx, &this.write_buffer)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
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
