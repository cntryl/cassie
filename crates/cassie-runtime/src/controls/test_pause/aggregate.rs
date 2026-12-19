//! Request-scoped synchronization for aggregate cancellation tests.

use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::CassieError;

type PauseChannels = (SyncSender<()>, Receiver<()>);

#[derive(Debug)]
pub struct QueryAggregateTestPause {
    channels: Mutex<Option<PauseChannels>>,
}

impl QueryAggregateTestPause {
    #[must_use]
    pub fn new() -> (Self, Receiver<()>, SyncSender<()>) {
        let (selected_tx, selected_rx) = mpsc::sync_channel(1);
        let (resume_tx, resume_rx) = mpsc::sync_channel(1);
        (
            Self {
                channels: Mutex::new(Some((selected_tx, resume_rx))),
            },
            selected_rx,
            resume_tx,
        )
    }

    /// Signals the aggregate test observer and waits for it to resume.
    ///
    /// # Errors
    /// Returns an observer-disconnection or resume-timeout error.
    ///
    /// # Panics
    /// Panics if the test-pause mutex is poisoned.
    pub fn reach(&self) -> Result<(), CassieError> {
        let channels = self.channels.lock().expect("aggregate test pause").take();
        if let Some((selected, resume)) = channels {
            selected.send(()).map_err(|error| {
                CassieError::Execution(format!("aggregate test observer disconnected: {error}"))
            })?;
            resume
                .recv_timeout(Duration::from_secs(10))
                .map_err(|error| {
                    CassieError::Execution(format!("aggregate test resume failed: {error}"))
                })?;
        }
        Ok(())
    }
}

/// Attaches a retained-input pause directly to one cancellation handle.
#[doc(hidden)]
pub fn pause_direct_handle_after_aggregate_input(
    cancellation: &mut crate::controls::QueryCancellationHandle,
) -> (Receiver<()>, SyncSender<()>) {
    let (pause, selected, resume) = QueryAggregateTestPause::new();
    assert!(cancellation.attach_aggregate_test_pause(Arc::new(pause)));
    (selected, resume)
}

#[cfg(test)]
mod tests {
    use super::pause_direct_handle_after_aggregate_input;
    use crate::controls::ExecutionSettings;
    use crate::controls::{QueryCancellationHandle, QueryExecutionControls};
    use std::time::{Duration, Instant};

    #[test]
    fn should_fail_when_aggregate_observer_disconnects() {
        // Arrange
        let mut cancellation = QueryCancellationHandle::new();
        let (selected, _resume) = pause_direct_handle_after_aggregate_input(&mut cancellation);
        drop(selected);
        let controls = QueryExecutionControls::with_cancellation(
            ExecutionSettings::default(),
            Instant::now(),
            cancellation,
        );

        // Act
        let result = controls.aggregate_input_retained();

        // Assert
        assert!(result.is_err());
    }

    #[test]
    fn should_fail_when_aggregate_resumer_disconnects() {
        // Arrange
        let mut cancellation = QueryCancellationHandle::new();
        let (selected, resume) = pause_direct_handle_after_aggregate_input(&mut cancellation);
        let controls = QueryExecutionControls::with_cancellation(
            ExecutionSettings::default(),
            Instant::now(),
            cancellation,
        );
        let worker = std::thread::spawn(move || controls.aggregate_input_retained());
        selected
            .recv_timeout(Duration::from_secs(1))
            .expect("input reached");

        // Act
        drop(resume);
        let result = worker.join().expect("worker");

        // Assert
        assert!(result.is_err());
    }
}
