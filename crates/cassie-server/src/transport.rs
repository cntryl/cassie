use std::future::Future;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

pub(crate) mod tls_identity;

/// Poll work only while its total deadline remains open. The clock check also
/// covers a wake where the deadline passed but Tokio's timer has not fired yet.
pub(crate) async fn run_before_deadline(
    deadline: tokio::time::Instant,
    work: impl Future<Output = ()>,
) -> bool {
    tokio::pin!(work);
    let guarded = std::future::poll_fn(|context| {
        if tokio::time::Instant::now() >= deadline {
            Poll::Ready(false)
        } else {
            work.as_mut().poll(context).map(|()| true)
        }
    });
    tokio::select! {
        biased;
        () = tokio::time::sleep_until(deadline) => false,
        completed = guarded => completed,
    }
}

pub(crate) fn transient_accept_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::Interrupted
            | io::ErrorKind::WouldBlock
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::TimedOut
            | io::ErrorKind::NetworkDown
            | io::ErrorKind::NetworkUnreachable
            | io::ErrorKind::HostUnreachable
    ) || transient_accept_os_error(error)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn transient_accept_os_error(error: &io::Error) -> bool {
    // ENFILE and EMFILE on the supported Unix targets. Linux accept(2) also
    // passes pending network errors through the listener; retry its documented
    // errors even where std maps them to Uncategorized or Unsupported.
    matches!(error.raw_os_error(), Some(23 | 24))
        || cfg!(target_os = "linux")
            && matches!(
                error.raw_os_error(),
                Some(64 | 71 | 92 | 95 | 100 | 101 | 112 | 113)
            )
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn transient_accept_os_error(_: &io::Error) -> bool {
    false
}

pub(crate) struct TimedWriteTransport<T> {
    inner: T,
    idle_timeout: Duration,
    write_deadline: Option<Pin<Box<tokio::time::Sleep>>>,
    timed_out: bool,
}

impl<T> TimedWriteTransport<T> {
    pub(crate) fn new(inner: T, idle_timeout: Duration) -> Self {
        Self {
            inner,
            idle_timeout: idle_timeout.max(Duration::from_millis(1)),
            write_deadline: None,
            timed_out: false,
        }
    }

    /// The peer has part of what was written before a timeout. Anything sent after that would
    /// be read as the rest of it, and waiting for the same peer again would only cost time.
    fn check_open(&self) -> io::Result<()> {
        if self.timed_out {
            return Err(write_timeout());
        }
        Ok(())
    }

    fn pending_or_timed_out(&mut self, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        let deadline = self
            .write_deadline
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(self.idle_timeout)));
        if deadline.as_mut().poll(context).is_ready() {
            self.write_deadline = None;
            self.timed_out = true;
            Poll::Ready(Err(write_timeout()))
        } else {
            Poll::Pending
        }
    }

    fn completed(&mut self) {
        self.write_deadline = None;
    }
}

fn write_timeout() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "transport write idle timeout")
}

impl<T: AsyncRead + Unpin> AsyncRead for TimedWriteTransport<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_read(context, buffer)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for TimedWriteTransport<T> {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        this.check_open()?;
        match Pin::new(&mut this.inner).poll_write(context, buffer) {
            Poll::Ready(result) => {
                this.completed();
                Poll::Ready(result)
            }
            Poll::Pending => match this.pending_or_timed_out(context) {
                Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
                _ => Poll::Pending,
            },
        }
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        this.check_open()?;
        match Pin::new(&mut this.inner).poll_flush(context) {
            Poll::Ready(result) => {
                this.completed();
                Poll::Ready(result)
            }
            Poll::Pending => this.pending_or_timed_out(context),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        this.check_open()?;
        match Pin::new(&mut this.inner).poll_shutdown(context) {
            Poll::Ready(result) => {
                this.completed();
                Poll::Ready(result)
            }
            Poll::Pending => this.pending_or_timed_out(context),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn should_retry_transient_accept_errors_but_propagate_permanent_ones() {
        // Arrange
        let temporary = [
            io::Error::from(io::ErrorKind::Interrupted),
            io::Error::from(io::ErrorKind::ConnectionAborted),
            io::Error::from(io::ErrorKind::NetworkDown),
            io::Error::from(io::ErrorKind::NetworkUnreachable),
            io::Error::from(io::ErrorKind::HostUnreachable),
        ];
        let permanent = io::Error::from(io::ErrorKind::PermissionDenied);

        // Act
        let retried = temporary.iter().all(transient_accept_error);

        // Assert
        assert!(retried);
        assert!(!transient_accept_error(&permanent));
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        assert!(transient_accept_error(&io::Error::from_raw_os_error(24)));
        #[cfg(target_os = "linux")]
        for code in [64, 71, 92, 95, 100, 101, 112, 113] {
            assert!(transient_accept_error(&io::Error::from_raw_os_error(code)));
        }
    }

    #[test]
    fn should_fail_a_stalled_writer_after_its_idle_deadline() {
        // Arrange
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let (stream, _reader) = tokio::io::duplex(1);
            let mut writer = TimedWriteTransport::new(stream, Duration::from_millis(10));

            // Act
            let error = writer
                .write_all(&[1, 2])
                .await
                .expect_err("stalled write must time out");

            // Assert
            assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        });
    }
    #[test]
    fn should_send_nothing_more_after_a_write_has_timed_out() {
        // Arrange
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let (stream, mut reader) = tokio::io::duplex(1);
            let mut writer = TimedWriteTransport::new(stream, Duration::from_millis(10));
            let cut = writer.write_all(b"ab").await;

            // Act
            let first = reader.read_u8().await.expect("the byte before the timeout");
            let next = writer.write_all(b"c").await;
            drop(writer);
            let mut rest = Vec::new();
            reader.read_to_end(&mut rest).await.expect("end of input");

            // Assert
            assert!(cut.is_err());
            assert_eq!(first, b'a');
            assert!(next.is_err());
            assert_eq!(rest, b"");
        });
    }
}
