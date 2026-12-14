//! Server-enforced `idle_session_timeout` and `idle_in_transaction_session_timeout`.

use tokio::io::{AsyncBufReadExt, AsyncWrite};

use super::errors::{PgWireError, PgWireSeverity};
use super::response_buffer::flush_before_waiting;
use super::writers::write_error_response;
use super::PgwireReader;
use crate::app::{CassieSession, IdleTimeoutKind};

/// Outcome of waiting for the next frontend message tag.
pub(super) enum IdleWait {
    /// The next message tag is buffered.
    Tag(u8),
    /// The peer closed or the transport failed.
    Closed,
    /// The idle limit expired and the FATAL error was sent.
    TimedOut,
}

/// Waits for the next client byte, enforcing the session's idle limit.
///
/// Without an authenticated session or with a zero limit the wait is unbounded.
pub(super) async fn wait_for_next_message(
    reader: &mut PgwireReader,
    write_half: &mut (impl AsyncWrite + Unpin),
    session: Option<&CassieSession>,
) -> IdleWait {
    if flush_before_waiting(reader, write_half).await.is_err() {
        return IdleWait::Closed;
    }
    let filled = match session.and_then(CassieSession::idle_timeout) {
        None => reader.fill_buf().await,
        Some((duration, kind)) => {
            let Ok(result) = tokio::time::timeout(duration, reader.fill_buf()).await else {
                let _ = write_error_response(write_half, &timeout_error(kind)).await;
                return IdleWait::TimedOut;
            };
            result
        }
    };
    match filled {
        Ok(buffer) if !buffer.is_empty() => IdleWait::Tag(buffer[0]),
        _ => IdleWait::Closed,
    }
}

fn timeout_error(kind: IdleTimeoutKind) -> PgWireError {
    match kind {
        IdleTimeoutKind::InTransaction => PgWireError::new(
            PgWireSeverity::Fatal,
            "25P03",
            "terminating connection due to idle-in-transaction timeout",
        ),
        IdleTimeoutKind::Session => PgWireError::new(
            PgWireSeverity::Fatal,
            "57P05",
            "terminating connection due to idle-session timeout",
        ),
    }
}
