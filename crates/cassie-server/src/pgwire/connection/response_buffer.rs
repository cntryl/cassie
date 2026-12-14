//! Per-connection send buffer for backend messages.
//!
//! As in PostgreSQL, messages accumulate and leave in one write at the
//! points where the client waits for them: `ReadyForQuery`, a frontend `Flush`,
//! a COPY or authentication request, an error, a full buffer, and before the
//! server itself waits for the next frontend message.

use std::future::poll_fn;
use std::pin::Pin;
use std::task::Poll;

use tokio::io::{AsyncBufRead, AsyncWrite, AsyncWriteExt as _, BufWriter};

#[cfg(test)]
#[path = "response_buffer_tests.rs"]
mod tests;

/// PostgreSQL's `PQ_SEND_BUFFER_SIZE`. A larger frame bypasses the buffer.
pub(super) const RESPONSE_BUFFER_BYTES: usize = 8192;

pub(super) fn buffered<W: AsyncWrite>(transport: W) -> BufWriter<W> {
    BufWriter::with_capacity(RESPONSE_BUFFER_BYTES, transport)
}

/// Sends pending output unless the next frontend message is already readable.
///
/// Pipelined messages keep their responses buffered, so a batch ending in
/// Sync still leaves in one write.
pub(super) async fn flush_before_waiting(
    reader: &mut (impl AsyncBufRead + Unpin),
    write_half: &mut (impl AsyncWrite + Unpin),
) -> std::io::Result<()> {
    let readable =
        poll_fn(|context| Poll::Ready(Pin::new(&mut *reader).poll_fill_buf(context).is_ready()))
            .await;
    if readable {
        return Ok(());
    }
    write_half.flush().await
}
