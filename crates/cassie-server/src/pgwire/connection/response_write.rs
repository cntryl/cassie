//! Delivery of an encoded terminal frame owned by one statement.

use std::io;
use tokio::io::{AsyncWrite, AsyncWriteExt as _};
use tracing::{Instrument as _, Span};

#[cfg(test)]
mod tests;

pub(super) async fn write_terminal(
    write_half: &mut (impl AsyncWrite + Unpin),
    frame: &[u8],
) -> io::Result<()> {
    let statement = Span::current();
    let phase = if statement.metadata().is_some_and(|metadata| {
        metadata.target() == "cassie::otel"
            && matches!(metadata.name(), "pgwire.simple_query" | "pgwire.execute")
    }) {
        tracing::info_span!(
            target: "cassie::otel",
            parent: &statement,
            "pgwire.response.write",
            otel.kind = "internal",
            otel.status_code = tracing::field::Empty,
        )
    } else {
        Span::none()
    };
    let delivery = send_frame(write_half, frame);
    if phase.is_disabled() {
        return delivery.await;
    }
    let result = delivery.instrument(phase.clone()).await;
    if result.is_err() {
        phase.record("otel.status_code", "ERROR");
    }
    result
}

/// Buffered until `ReadyForQuery`, a frontend `Flush`, or the next input wait.
async fn send_frame(write_half: &mut (impl AsyncWrite + Unpin), frame: &[u8]) -> io::Result<()> {
    write_half.write_all(frame).await
}
