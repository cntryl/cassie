//! Bounded frontend look-ahead while the protocol dispatcher owns an operation.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

use super::SocketReader;
use crate::shutdown::Shutdown;

// Keep pipelined input bounded independently of the current message size.
pub(super) const LOOK_AHEAD_BYTES: usize = 4 * 1024;
pub(super) type PgwireReader = BufReader<DuplexStream>;

pub(super) struct DispatchAdmission<'a> {
    pub(super) shutdown: &'a Shutdown,
    pub(super) disconnected: &'a AtomicBool,
}

impl DispatchAdmission<'_> {
    pub(super) async fn read<T>(&self, read: impl Future<Output = T>) -> Option<T> {
        if self.disconnected.load(Ordering::Relaxed) {
            return None;
        }
        let result = tokio::select! {
            biased;
            () = self.shutdown.wait() => return None,
            result = read => result,
        };
        (!self.shutdown.is_requested() && !self.disconnected.load(Ordering::Relaxed))
            .then_some(result)
    }
}

/// Keep the one socket reader alive during dispatch, including COPY. The
/// dispatcher consumes look-ahead bytes through the usual frame decoders.
pub(super) async fn read_ahead(mut source: SocketReader, mut sink: DuplexStream) {
    loop {
        let Ok(bytes) = source.fill_buf().await else {
            break;
        };
        if bytes.is_empty() {
            break;
        }
        let Ok(written) = sink.write(bytes).await else {
            break;
        };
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

    #[test]
    fn should_not_admit_a_frame_completed_after_transport_disconnect() {
        // Arrange
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let shutdown = Shutdown::new();
        let disconnected = AtomicBool::new(false);
        let admission = DispatchAdmission {
            shutdown: &shutdown,
            disconnected: &disconnected,
        };

        // Act
        let frame = runtime.block_on(admission.read(async {
            disconnected.store(true, Ordering::Relaxed);
            b'Q'
        }));

        // Assert
        assert_eq!(frame, None);
    }
}
