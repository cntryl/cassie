//! Observe TCP closure without taking ownership of any frontend bytes.

use tokio::net::TcpStream;

#[cfg(any(target_os = "linux", target_os = "macos"))]
use {
    std::os::fd::{AsFd, OwnedFd},
    tokio::io::{unix::AsyncFd, Interest, Ready},
};

#[cfg(any(target_os = "linux", target_os = "macos"))]
const CLOSE_INTEREST: Interest = Interest::READABLE.add(Interest::ERROR);

pub(super) struct TransportClose {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    descriptor: Option<OwnedFd>,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    registration: Option<Box<AsyncFd<OwnedFd>>>,
}

impl TransportClose {
    pub(super) fn new(socket: &TcpStream) -> Self {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let descriptor = socket
                .as_fd()
                .try_clone_to_owned()
                .inspect_err(|error| tracing::debug!(%error, "pgwire close observer unavailable"))
                .ok();
            Self {
                descriptor,
                registration: None,
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = socket;
            Self {}
        }
    }

    pub(super) async fn wait(&mut self) {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(registration) = self.registration() {
            match read_closed(registration).await {
                Ok(()) => return,
                Err(error) => {
                    tracing::debug!(%error, "pgwire close observation stopped");
                    self.registration = None;
                }
            }
        }
        std::future::pending::<()>().await;
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn registration(&mut self) -> Option<&AsyncFd<OwnedFd>> {
        if self.registration.is_none() {
            let descriptor = self.descriptor.take()?;
            // Keep the second readiness registration off the normal read path.
            // SAFETY: the registration owns the duplicated descriptor, and
            // shared borrows cannot replace or close it before deregistration.
            self.registration =
                unsafe { AsyncFd::register_with_interest(descriptor, CLOSE_INTEREST) }
                    .inspect_err(
                        |error| tracing::debug!(%error, "pgwire close registration failed"),
                    )
                    .ok()
                    .map(Box::new);
        }
        self.registration.as_deref()
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn read_closed(registration: &AsyncFd<OwnedFd>) -> std::io::Result<()> {
    loop {
        let mut event = registration.ready(CLOSE_INTEREST).await?;
        let ready = event.ready();
        if ready.is_read_closed() || ready.is_error() {
            return Ok(());
        }
        // Readability belongs to the sole payload reader. Clearing our interest
        // here leaves that reader's registration and unread bytes intact.
        event.clear_ready_matching(Ready::READABLE);
    }
}
