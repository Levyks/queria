//! The network connection below the driver, which can tell whether it is still open.

use std::io::{ErrorKind, Result};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};

use futures_util::FutureExt as _;
use futures_util::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;

/// What the driver reads and writes. It shares the connection with the pool.
#[derive(Debug)]
pub struct Socket(pub(crate) Arc<TcpStream>);

/// Whether the server hasn't closed a connection that nobody is using. This doesn't ask the
/// server, and only finds what has arrived.
pub fn is_open(stream: &TcpStream) -> bool {
    match stream.peek(&mut [0]).now_or_never() {
        None => true,
        Some(peeked) => peeked.is_ok_and(|length| length > 0),
    }
}

impl AsyncRead for Socket {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut [u8],
    ) -> Poll<Result<usize>> {
        loop {
            ready!(self.0.poll_read_ready(cx))?;
            match self.0.try_read(buffer) {
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                result => return Poll::Ready(result),
            }
        }
    }
}

impl AsyncWrite for Socket {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8]) -> Poll<Result<usize>> {
        loop {
            ready!(self.0.poll_write_ready(cx))?;
            match self.0.try_write(data) {
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                result => return Poll::Ready(result),
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<()>> {
        Poll::Ready(Ok(()))
    }

    /// It closes when the last one who has it drops it.
    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<()>> {
        Poll::Ready(Ok(()))
    }
}
