//! Bounded frontend look-ahead while the protocol dispatcher owns an operation.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

use super::{transport_close::TransportClose, SocketReader};
use crate::shutdown::Shutdown;

// Keep pipelined input bounded independently of the current message size.
pub(super) const LOOK_AHEAD_BYTES: usize = 4 * 1024;
pub(super) type PgwireReader = BufReader<DuplexStream>;

pub(super) struct DispatchAdmission<'a> {
    shutdown: &'a Shutdown,
    disconnected: &'a AtomicBool,
    /// The server stops and reads nothing more, while the client waits for it.
    refused: AtomicBool,
}

impl<'a> DispatchAdmission<'a> {
    pub(super) fn new(shutdown: &'a Shutdown, disconnected: &'a AtomicBool) -> Self {
        Self {
            shutdown,
            disconnected,
            refused: AtomicBool::new(false),
        }
    }

    /// Whether the session ended because the server stops. It did not when a write failed,
    /// when the client left, or when the session had a fatal error of its own.
    pub(super) fn refused(&self) -> bool {
        self.refused.load(Ordering::Relaxed)
    }

    pub(super) fn shutdown_requested(&self) -> bool {
        self.shutdown.is_requested()
    }

    /// Reads the next message, unless the server stops or the client is gone.
    pub(super) async fn read<T>(&self, read: impl Future<Output = T>) -> Option<T> {
        if self.refused() {
            return None;
        }
        self.read_started(read).await
    }

    /// Complete a frame whose tag was already read. When shutdown wins that
    /// poll, only a Sync can reach here. Never wait for missing payload bytes.
    pub(super) async fn read_started<T>(&self, read: impl Future<Output = T>) -> Option<T> {
        if self.disconnected.load(Ordering::Relaxed) {
            return None;
        }
        let result = self.poll_read(read).await?;
        if self.shutdown.is_requested() {
            self.mark_refused();
        }
        (!self.disconnected.load(Ordering::Relaxed)).then_some(result)
    }

    /// Reads more input of a statement that already runs. A client that has left does not end
    /// this read, because the statement notices that itself.
    pub(super) async fn read_more<T>(&self, read: impl Future<Output = T>) -> Option<T> {
        if self.refused() {
            return None;
        }
        self.poll_read(read).await
    }

    async fn poll_read<T>(&self, read: impl Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            result = read => {
                if self.shutdown.is_requested() {
                    self.mark_refused();
                }
                Some(result)
            }
            () = self.shutdown.wait() => self.refuse(),
        }
    }

    fn refuse<T>(&self) -> Option<T> {
        self.mark_refused();
        None
    }

    pub(super) fn mark_refused(&self) {
        let connected = !self.disconnected.load(Ordering::Relaxed);
        self.refused.store(connected, Ordering::Relaxed);
    }
}

/// Keep the one socket reader alive during dispatch, including COPY. The
/// dispatcher consumes look-ahead bytes through the usual frame decoders.
pub(super) async fn read_ahead(
    mut source: SocketReader,
    mut sink: DuplexStream,
    mut close: TransportClose,
) {
    while let Ok(bytes) = source.fill_buf().await {
        if bytes.is_empty() {
            break;
        }
        let written = tokio::select! {
            biased;
            written = sink.write(bytes) => written,
            () = close.wait() => break,
        };
        let Ok(written) = written else { break };
        source.consume(written);
    }
}

#[cfg(test)]
pub(super) async fn test_reader(frame: &[u8]) -> (PgwireReader, DuplexStream) {
    let (source, mut peer) = tokio::io::duplex(frame.len());
    peer.write_all(frame).await.expect("send frontend frame");
    (BufReader::with_capacity(1, source), peer)
}

#[cfg(test)]
mod tests {
    use super::{AtomicBool, DispatchAdmission, Ordering, Shutdown};

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn should_observe_tcp_close_while_frontend_capacity_is_held() {
        // Arrange
        use crate::pgwire::connection::transport::PgwireTransport;
        use crate::transport::TimedWriteTransport;
        use std::time::Duration;
        use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
        use tokio::net::{TcpListener, TcpStream};

        const HANG_GUARD: Duration = Duration::from_secs(10);
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(async {
                let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
                let mut peer = TcpStream::connect(listener.local_addr().expect("address"))
                    .await
                    .expect("peer");
                let (socket, _) = listener.accept().await.expect("socket");
                let transport = PgwireTransport::Plain {
                    socket,
                    prefix: [0; 8],
                    prefix_len: 0,
                    position: 0,
                    read_error: None,
                };
                let close = transport.close_observer();
                let transport = TimedWriteTransport::new(transport, HANG_GUARD);
                let (socket, _write) = tokio::io::split(transport);
                let (mut input, sink) = tokio::io::duplex(1);
                peer.write_all(b"ab").await.expect("send two bytes");

                // Act
                peer.shutdown().await.expect("close write half");
                let closed = tokio::time::timeout(
                    HANG_GUARD,
                    super::read_ahead(BufReader::new(socket), sink, close),
                )
                .await;

                // Assert
                closed.expect("observe TCP close while the handoff is full");
                let mut queued = Vec::new();
                input
                    .read_to_end(&mut queued)
                    .await
                    .expect("read queued byte");
                assert_eq!(queued, b"a");
            });
    }

    #[test]
    fn should_not_admit_a_frame_completed_after_transport_disconnect() {
        // Arrange
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let shutdown = Shutdown::new();
        let disconnected = AtomicBool::new(false);
        let admission = DispatchAdmission::new(&shutdown, &disconnected);

        // Act
        let frame = runtime.block_on(admission.read(async {
            disconnected.store(true, Ordering::Relaxed);
            b'Q'
        }));

        // Assert
        assert_eq!(frame, None);
    }

    #[test]
    fn should_keep_a_completed_read_and_refuse_when_shutdown_wins_the_same_poll() {
        // Arrange
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let shutdown = Shutdown::new();
        shutdown.request();
        let disconnected = AtomicBool::new(false);
        let admission = DispatchAdmission::new(&shutdown, &disconnected);

        // Act
        let read = runtime.block_on(admission.read(std::future::ready(b'S')));

        // Assert
        assert_eq!(read, Some(b'S'));
        assert!(admission.refused());
    }
}
