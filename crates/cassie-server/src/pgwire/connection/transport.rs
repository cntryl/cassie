use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use rustls::ServerConfig;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::server::TlsStream;
use tokio_rustls::TlsAcceptor;

use super::{GSSENC_REQUEST_CODE, MAX_STARTUP_MESSAGE_BYTES, SSL_REQUEST_CODE};

pub(super) enum PgwireTransport {
    Plain(TcpStream),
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
            let Some(code) = Self::peek_negotiation_code(&socket).await? else {
                return Ok(Self::Plain(socket));
            };
            let mut request = [0_u8; 8];
            if code == SSL_REQUEST_CODE && !ssl_done {
                socket.read_exact(&mut request).await?;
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
            if code == GSSENC_REQUEST_CODE && !gss_done {
                socket.read_exact(&mut request).await?;
                socket.write_all(b"N").await?;
                socket.flush().await?;
                gss_done = true;
                continue;
            }
            return Ok(Self::Plain(socket));
        }
    }

    /// Returns the request code of a complete eight-byte negotiation request
    /// at the head of the stream, or `None` for any other first packet.
    async fn peek_negotiation_code(socket: &TcpStream) -> io::Result<Option<i32>> {
        let mut prefix = [0_u8; 8];
        loop {
            let count = socket.peek(&mut prefix).await?;
            if count == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "connection closed before pgwire startup",
                ));
            }
            if count >= 4 {
                let length = i32::from_be_bytes(prefix[..4].try_into().expect("startup length"));
                if length < 8
                    || usize::try_from(length)
                        .map_or(true, |length| length > MAX_STARTUP_MESSAGE_BYTES)
                {
                    return Ok(None);
                }
                if count >= prefix.len() {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        if i32::from_be_bytes(prefix[..4].try_into().expect("startup length")) != 8 {
            return Ok(None);
        }
        Ok(Some(i32::from_be_bytes(
            prefix[4..].try_into().expect("startup code"),
        )))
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
            Self::Plain(stream) => Pin::new(stream).poll_read(context, buffer),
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
            Self::Plain(stream) => Pin::new(stream).poll_write(context, buffer),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_write(context, buffer),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Result<(), io::Error>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_flush(context),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_flush(context),
        }
    }

    fn poll_shutdown(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Result<(), io::Error>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_shutdown(context),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_shutdown(context),
        }
    }
}
