//! Keep ordinary COPY pressure retries within their originating request.

use std::time::{Duration, Instant};

use crate::adapter::{CassieError, Midge, NativePublicationControlScope, StorageRequestContext};

pub(super) struct CopyRetry<'a, 'request> {
    controls: Option<&'a StorageRequestContext<'request>>,
    deadline: Option<Instant>,
    definitive_stall: bool,
}

impl<'a, 'request> CopyRetry<'a, 'request> {
    pub(super) fn new(controls: Option<&'a StorageRequestContext<'request>>) -> Self {
        let deadline = controls.and_then(|controls| {
            let ambient_query = NativePublicationControlScope::current_request_controls()
                .and_then(|query| query.context().deadline());
            controls
                .deadline()
                .into_iter()
                .chain(ambient_query)
                .chain(NativePublicationControlScope::current_rest_deadline())
                .min()
        });
        Self {
            controls,
            deadline,
            definitive_stall: false,
        }
    }

    pub(super) fn check_interruption(&self) -> Result<(), CassieError> {
        let Some(controls) = self.controls else {
            return Ok(());
        };
        match NativePublicationControlScope::check_interruption(controls) {
            Err(CassieError::DeadlineExceeded) if self.definitive_stall => {
                Err(CassieError::Diagnostic {
                    sql_state: "57014",
                    message: CassieError::DeadlineExceeded.to_string(),
                    detail: Some(
                        "Storage write pressure exhausted the COPY deadline. This batch was not applied; retry after write pressure clears."
                            .to_owned(),
                    ),
                    hint: None,
                })
            }
            result => result,
        }
    }

    pub(super) fn record_failure(&mut self, error: &CassieError) -> Result<(), CassieError> {
        self.definitive_stall = matches!(
            error,
            CassieError::Native(cntryl_midge::MidgeError::WriteStall(_))
        );
        if self.definitive_stall {
            self.check_interruption()?;
        }
        Ok(())
    }

    pub(super) fn wait_for_write_stall(
        &self,
        midge: &Midge,
        database: &str,
        wait: Duration,
    ) -> Result<(), CassieError> {
        self.check_interruption()?;
        let wait = self.budget(wait);
        if !wait.is_zero() {
            let _cleared = midge.wait_for_write_stall_clear(database, wait)?;
            #[cfg(any(test, feature = "storage-test-hooks"))]
            if self.controls.is_some() {
                super::copy_retry_test_hooks::after_wait(wait);
            }
        }
        self.check_interruption()
    }

    pub(super) fn back_off(&self, delay: Duration) -> Result<(), CassieError> {
        self.check_interruption()?;
        std::thread::sleep(self.budget(delay));
        self.check_interruption()
    }

    fn budget(&self, requested: Duration) -> Duration {
        self.deadline.map_or(requested, |deadline| {
            wait_budget_at(requested, Some(deadline), Instant::now())
        })
    }
}

pub(super) fn wait_budget_at(
    requested: Duration,
    deadline: Option<Instant>,
    now: Instant,
) -> Duration {
    deadline.map_or(requested, |deadline| {
        requested.min(deadline.saturating_duration_since(now))
    })
}
