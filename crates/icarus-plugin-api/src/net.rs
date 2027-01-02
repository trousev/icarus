//! The network door: a plugin asks the host for a TCP stream and never chooses the route itself.
//!
//! The host consults enabled network providers (the tailscale plugin is one) before falling back
//! to plain TCP. A plugin that calls `Call::network()?.connect(host, port)` therefore reaches a
//! tailnet host while the tailscale plugin is on and connected, and an ordinary host otherwise,
//! without naming tailscale anywhere.

use std::pin::Pin;
use std::task::{Context, Poll};

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use crate::Result;

/// A connected TCP stream from [`Network::connect`], usable wherever tokio's `TcpStream` is
/// (including `tokio-rustls` and IMAP/SMTP clients).
pub struct NetStream {
    inner: Box<dyn NetStreamInner>,
}

trait NetStreamInner: AsyncRead + AsyncWrite + Unpin + Send {}

impl<T> NetStreamInner for T where T: AsyncRead + AsyncWrite + Unpin + Send + 'static {}

impl NetStream {
    pub fn new<S>(stream: S) -> Self
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        Self {
            inner: Box::new(stream),
        }
    }
}

impl std::fmt::Debug for NetStream {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("NetStream")
    }
}

impl AsyncRead for NetStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut *self.as_mut().inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for NetStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut *self.as_mut().inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut *self.as_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut *self.as_mut().inner).poll_shutdown(cx)
    }
}

/// A plugin's network: the host routes the call through the enabled providers and falls back to a
/// plain TCP connection. Declare `Capability::Network` and call [`crate::Call::network`].
#[async_trait]
pub trait Network: Send + Sync {
    /// Open a TCP connection to `host:port`. `host` may be a hostname or an IP literal.
    async fn connect(&self, host: &str, port: u16) -> Result<NetStream>;
}

/// What a plugin with `Capability::NetworkProvider` contributes to the host's network door.
#[async_trait]
pub trait NetworkProvider: Send + Sync {
    /// Open a stream if `host` belongs to this provider's network. `Ok(None)` says "not mine"
    /// and lets the host try the next provider or plain TCP; `Err` means the host is theirs but
    /// the connection failed.
    async fn connect(&self, host: &str, port: u16) -> Result<Option<NetStream>>;
}
