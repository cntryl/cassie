use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use rustls::ServerConfig;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::server::TlsStream;
use tokio_rustls::TlsAcceptor;

use super::{GSSENC_REQUEST_CODE, MAX_STARTUP_MESSAGE_BYTES, SSL_REQUEST_CODE};

pub(super) enum PgwireTransport {
    Plain {
        socket: TcpStream,
        prefix: [u8; 8],
        prefix_len: usize,
        position: usize,
    },
    Tls(Box<TlsStream<TcpStream>>),
}

impl PgwireTransport {
    pub(super) async fn negotiate(
        mut socket: TcpStream,
        tls_config: Option<Arc<ServerConfig>>,
    ) -> io::Result<Self> {
        // PostgreSQL accepts one SSL and one GSS encryption request, in any
        // order, before the startup packet. A repeat reaches startup parsing,
        // which rejects it as an unsupported protocol.
        let mut ssl_done = false;
        let mut gss_done = false;
        loop {
            let mut prefix = [0_u8; 8];
            socket.read_exact(&mut prefix[..4]).await?;
            let length = i32::from_be_bytes(prefix[..4].try_into().expect("startup length"));
            if length < 8
                || usize::try_from(length).map_or(true, |length| length > MAX_STARTUP_MESSAGE_BYTES)
            {
                return Ok(Self::Plain {
                    socket,
                    prefix,
                    prefix_len: 4,
                    position: 0,
                });
            }
            socket.read_exact(&mut prefix[4..]).await?;
            let code = i32::from_be_bytes(prefix[4..].try_into().expect("startup code"));
            if length == 8 && code == SSL_REQUEST_CODE && !ssl_done {
                let Some(config) = tls_config.clone() else {
                    socket.write_all(b"N").await?;
                    socket.flush().await?;
                    ssl_done = true;
                    continue;
                };
                socket.write_all(b"S").await?;
                socket.flush().await?;
                return TlsAcceptor::from(config)
                    .accept(socket)
                    .await
                    .map(Box::new)
                    .map(Self::Tls);
            }
            if length == 8 && code == GSSENC_REQUEST_CODE && !gss_done {
                socket.write_all(b"N").await?;
                socket.flush().await?;
                gss_done = true;
                continue;
            }
            return Ok(Self::Plain {
                socket,
                prefix,
                prefix_len: 8,
                position: 0,
            });
        }
    }

    pub(super) const fn is_tls(&self) -> bool {
        matches!(self, Self::Tls(_))
    }
}

impl AsyncRead for PgwireTransport {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain {
                socket,
                prefix,
                prefix_len,
                position,
            } => {
                if *position < *prefix_len {
                    let count = (*prefix_len - *position).min(buffer.remaining());
                    buffer.put_slice(&prefix[*position..*position + count]);
                    *position += count;
                    Poll::Ready(Ok(()))
                } else {
                    Pin::new(socket).poll_read(context, buffer)
                }
            }
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_read(context, buffer),
        }
    }
}

impl AsyncWrite for PgwireTransport {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<Result<usize, io::Error>> {
        match self.get_mut() {
            Self::Plain { socket, .. } => Pin::new(socket).poll_write(context, buffer),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_write(context, buffer),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Result<(), io::Error>> {
        match self.get_mut() {
            Self::Plain { socket, .. } => Pin::new(socket).poll_flush(context),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_flush(context),
        }
    }

    fn poll_shutdown(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Result<(), io::Error>> {
        match self.get_mut() {
            Self::Plain { socket, .. } => Pin::new(socket).poll_shutdown(context),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_shutdown(context),
        }
    }
}
