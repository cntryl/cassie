//! The end of a session whose server stops.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::errors::PgWireError;
use super::writers::write_error_response;
use super::PgwireReader;

#[cfg(test)]
#[path = "server_stop_tests.rs"]
mod tests;

/// A client that sends nothing for this long has no input left to discard.
const QUIET: Duration = Duration::from_millis(100);
/// The most that one client can delay the stop, whether it does not read or keeps sending.
const LIMIT: Duration = Duration::from_secs(1);

/// Tells the client that the server stops, then ends the connection in order.
///
/// A socket closed with unread input resets the connection, which can take the error with
/// it. So the input that the client has already sent, such as `COPY` data, is read first.
pub(super) async fn end_session(
    reader: &mut PgwireReader,
    write_half: &mut (impl AsyncWrite + Unpin),
) {
    let close = async {
        write_error_response(write_half, &PgWireError::server_shutdown()).await?;
        write_half.shutdown().await?;
        let mut input = [0; 1024];
        while let Ok(1..) = tokio::time::timeout(QUIET, reader.read(&mut input)).await? {}
        std::io::Result::Ok(())
    };
    let _ = tokio::time::timeout(LIMIT, close).await;
}
