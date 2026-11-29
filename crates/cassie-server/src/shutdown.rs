//! Latched shutdown signal shared by the pgwire and REST listeners.

use tokio::sync::watch;

/// A shutdown request that stays set once requested.
///
/// Unlike `tokio::sync::Notify::notify_waiters`, a request made before a
/// listener starts waiting is still observed by [`Shutdown::wait`].
#[derive(Debug)]
pub struct Shutdown {
    requested: watch::Sender<bool>,
}

impl Default for Shutdown {
    fn default() -> Self {
        Self::new()
    }
}

impl Shutdown {
    #[must_use]
    pub fn new() -> Self {
        Self {
            requested: watch::Sender::new(false),
        }
    }

    /// Latch shutdown and wake every current and future waiter.
    pub fn request(&self) {
        self.requested.send_replace(true);
    }

    #[must_use]
    pub fn is_requested(&self) -> bool {
        *self.requested.borrow()
    }

    /// Complete immediately when shutdown was already requested, otherwise
    /// when it is requested.
    pub async fn wait(&self) {
        let mut receiver = self.requested.subscribe();
        // The sender lives in `self`, so the channel cannot close while waiting.
        let _ = receiver.wait_for(|requested| *requested).await;
    }
}

#[cfg(test)]
mod tests {
    use super::Shutdown;

    #[test]
    fn should_complete_wait_when_shutdown_was_requested_before_waiting() {
        // Arrange
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let shutdown = Shutdown::new();
        shutdown.request();

        // Act
        let completed = runtime.block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(30), shutdown.wait())
                .await
                .is_ok()
        });

        // Assert
        assert!(completed);
        assert!(shutdown.is_requested());
    }

    #[test]
    fn should_wake_pending_waiter_when_shutdown_is_requested() {
        // Arrange
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let shutdown = std::sync::Arc::new(Shutdown::new());

        // Act
        let completed = runtime.block_on(async {
            let waiter = tokio::spawn({
                let shutdown = shutdown.clone();
                async move { shutdown.wait().await }
            });
            tokio::task::yield_now().await;
            shutdown.request();
            tokio::time::timeout(std::time::Duration::from_secs(30), waiter)
                .await
                .is_ok()
        });

        // Assert
        assert!(completed);
    }
}
