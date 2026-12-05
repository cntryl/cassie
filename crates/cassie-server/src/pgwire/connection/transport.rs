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
        read_error: Option<io::Error>,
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
                    read_error: None,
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
                read_error: None,
            });
        }
    }

    pub(super) const fn is_tls(&self) -> bool {
        matches!(self, Self::Tls(_))
    }

    pub(super) fn close_observer(&self) -> super::transport_close::TransportClose {
        let socket = match self {
            Self::Plain { socket, .. } => socket,
            Self::Tls(stream) => stream.get_ref().0,
        };
        super::transport_close::TransportClose::new(socket)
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
                read_error,
            } => {
                if *position < *prefix_len {
                    let count = (*prefix_len - *position).min(buffer.remaining());
                    buffer.put_slice(&prefix[*position..*position + count]);
                    *position += count;
                    if *position == *prefix_len && buffer.remaining() > 0 {
                        *read_error = match Pin::new(socket).poll_read(context, buffer) {
                            Poll::Ready(Err(error)) => Some(error),
                            Poll::Ready(Ok(())) | Poll::Pending => None,
                        };
                    }
                    Poll::Ready(Ok(()))
                } else if let Some(error) = read_error.take() {
                    Poll::Ready(Err(error))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_read_available_socket_bytes_with_replayed_startup_prefix() {
        // Arrange
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let mut client = TcpStream::connect(listener.local_addr().unwrap())
                    .await
                    .unwrap();
                let (mut socket, _) = listener.accept().await.unwrap();
                client.write_all(&[0, 0, 0, 7, 0, 3, 0]).await.unwrap();
                let mut prefix = [0; 8];
                socket.read_exact(&mut prefix[..4]).await.unwrap();
                tokio::time::timeout(std::time::Duration::from_secs(5), async {
                    let mut pending = [0; 3];
                    loop {
                        if socket.peek(&mut pending).await.unwrap() == pending.len() {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .expect("all trailing bytes reach the socket");
                let mut transport = PgwireTransport::Plain {
                    socket,
                    prefix,
                    prefix_len: 4,
                    position: 0,
                    read_error: None,
                };

                // Act
                let mut bytes = [0; 8];
                let count = transport.read(&mut bytes).await.unwrap();

                // Assert
                assert_eq!(&bytes[..count], &[0, 0, 0, 7, 0, 3, 0]);
            });
    }
}
