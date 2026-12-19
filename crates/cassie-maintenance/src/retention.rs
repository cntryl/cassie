//! Pure policy decisions for retention ownership and scheduled enforcement.

pub mod window;

const MICROS_PER_DAY: i64 = 86_400_000_000;

/// The schedule state relevant to retention policy transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScheduleState {
    /// No daily schedule is configured.
    Unscheduled,
    /// Daily enforcement is active.
    Active,
    /// A configured schedule is suspended.
    Suspended,
}

/// The first decision needed to process a scheduled enforcement tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DueWindowPreparation {
    /// The policy has no schedule.
    NoSchedule,
    /// A suspended policy does not run on this tick.
    NotDue,
    /// An existing pending window must be resumed as-is.
    ContinuePending,
    /// An active policy has no next due timestamp.
    MissingNextDue,
    /// The engine must validate the stored time and compare it with the tick.
    CheckDueAt(i64),
}

/// Chooses how a scheduled policy proceeds before timestamp validation.
#[must_use]
pub fn due_window_preparation(
    schedule: ScheduleState,
    pending_cutoff_us: Option<i64>,
    next_due_at_us: Option<i64>,
) -> DueWindowPreparation {
    match schedule {
        ScheduleState::Unscheduled => DueWindowPreparation::NoSchedule,
        ScheduleState::Suspended => DueWindowPreparation::NotDue,
        ScheduleState::Active if pending_cutoff_us.is_some() => {
            DueWindowPreparation::ContinuePending
        }
        ScheduleState::Active => next_due_at_us.map_or(
            DueWindowPreparation::MissingNextDue,
            DueWindowPreparation::CheckDueAt,
        ),
    }
}

/// Returns whether a nanosecond tick is at or after the stored microsecond due time.
#[must_use]
pub fn is_due_at(tick_unix_nanos: i128, next_due_at_us: i64) -> bool {
    tick_unix_nanos >= i128::from(next_due_at_us) * 1_000
}

/// Progress fields used when starting a new scheduled retention window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingWindowProgress {
    /// Durable cutoff for the window.
    pub cutoff_us: Option<i64>,
    /// Duration captured for a window already in progress.
    pub retention_duration: Option<String>,
    /// Last source row visited by the prior batch.
    pub last_row_id: Option<String>,
    /// Number of source rows scanned in the pending window.
    pub scanned: u64,
    /// Number of rows deleted in the pending window.
    pub deleted: u64,
    /// Number of rows skipped in the pending window.
    pub skipped: u64,
}

impl PendingWindowProgress {
    /// Starts a window at `cutoff_us`, clearing prior progress and duration.
    #[must_use]
    pub const fn start(cutoff_us: i64) -> Self {
        Self {
            cutoff_us: Some(cutoff_us),
            retention_duration: None,
            last_row_id: None,
            scanned: 0,
            deleted: 0,
            skipped: 0,
        }
    }
}

/// Prefer the configured duration for legacy windows. Consult the replacement
/// only when the existing duration cannot be applied to the saved cutoff.
#[must_use]
pub fn preferred_legacy_pending_duration<'a>(
    configured: &'a str,
    replacement: &'a str,
    mut usable: impl FnMut(&str) -> bool,
) -> Option<&'a str> {
    [configured, replacement]
        .into_iter()
        .find(|duration| usable(duration))
}

/// The effective duration for processing a pending window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectiveDuration<'a> {
    /// Duration used to calculate the row cutoff.
    pub value: &'a str,
    /// Whether the configured duration should be persisted on this window.
    pub capture_configured: bool,
}

/// Selects the captured duration or the current configured duration.
#[must_use]
pub fn effective_pending_duration<'a>(
    pending_duration: Option<&'a str>,
    configured_duration: &'a str,
) -> EffectiveDuration<'a> {
    pending_duration.map_or(
        EffectiveDuration {
            value: configured_duration,
            capture_configured: true,
        },
        |value| EffectiveDuration {
            value,
            capture_configured: false,
        },
    )
}

/// Inputs needed to commit a completed scheduled retention window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CutoffCompletionInput {
    /// Cutoff whose window has completed.
    pub cutoff_us: i64,
    /// Enforcement time in Unix milliseconds for status metadata.
    pub enforce_at_ms: u64,
    /// Existing next due time, when the schedule had one.
    pub next_due_at_us: Option<i64>,
    /// Cumulative rows deleted in the completed window.
    pub pending_deleted: u64,
    /// Cumulative rows skipped in the completed window.
    pub pending_skipped: u64,
}

/// Completed-window metadata to copy into the persisted retention policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CutoffCompletion {
    /// Last successfully completed cutoff.
    pub last_successful_cutoff_us: Option<i64>,
    /// Last successful enforcement time in Unix milliseconds.
    pub last_enforced_ms: Option<u64>,
    /// Deleted rows in the completed window.
    pub last_deleted: u64,
    /// Skipped rows in the completed window.
    pub last_skipped: u64,
    /// Next daily enforcement time.
    pub next_due_at_us: Option<i64>,
    /// Scanned row count to persist for an active window.
    pub pending_scanned: u64,
    /// Deleted row count to persist for an active window.
    pub pending_deleted: u64,
    /// Skipped row count to persist for an active window.
    pub pending_skipped: u64,
}

/// Failure to calculate the next scheduled enforcement time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CutoffCompletionError {
    /// Adding one day exceeded the persisted microsecond range.
    NextDueOverflow,
}

/// Completes a cutoff and computes the next daily schedule timestamp.
///
/// # Errors
/// Returns `NextDueOverflow` when the next daily timestamp cannot be represented.
pub fn complete_cutoff(
    input: CutoffCompletionInput,
) -> Result<CutoffCompletion, CutoffCompletionError> {
    let next_due_at_us = input
        .next_due_at_us
        .unwrap_or(input.cutoff_us)
        .checked_add(MICROS_PER_DAY)
        .ok_or(CutoffCompletionError::NextDueOverflow)?;
    Ok(CutoffCompletion {
        last_successful_cutoff_us: Some(input.cutoff_us),
        last_enforced_ms: Some(input.enforce_at_ms),
        last_deleted: input.pending_deleted,
        last_skipped: input.pending_skipped,
        next_due_at_us: Some(next_due_at_us),
        pending_scanned: 0,
        pending_deleted: 0,
        pending_skipped: 0,
    })
}

/// Inputs used when retaining failed-window progress after a concurrent reload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailureProgressInput<'a> {
    /// Pending cutoff found on the reloaded current policy.
    pub current_cutoff_us: Option<i64>,
    /// Captured duration found on the reloaded current policy.
    pub current_duration: Option<String>,
    /// Last successful cutoff found on the reloaded current policy.
    pub current_last_successful_cutoff_us: Option<i64>,
    /// Next due time found on the reloaded current policy.
    pub current_next_due_at_us: Option<i64>,
    /// Schedule state found on the reloaded current policy.
    pub current_schedule: ScheduleState,
    /// Pending cutoff on the attempted batch.
    pub attempted_cutoff_us: Option<i64>,
    /// Captured duration on the attempted batch.
    pub attempted_duration: Option<&'a str>,
    /// Last row ID on the attempted batch.
    pub attempted_last_row_id: Option<&'a str>,
    /// Last successful cutoff on the attempted batch.
    pub attempted_last_successful_cutoff_us: Option<i64>,
    /// Next due time on the attempted batch.
    pub attempted_next_due_at_us: Option<i64>,
    /// Schedule state on the attempted batch.
    pub attempted_schedule: ScheduleState,
}

/// Pending progress to preserve on a reloaded policy after a failed batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailureProgress {
    /// Cutoff retained after applying concurrency checks.
    pub cutoff_us: Option<i64>,
    /// Captured duration retained after applying concurrency checks.
    pub duration: Option<String>,
}

/// Carries pending metadata forward only when it still belongs to the attempt.
#[must_use]
pub fn failure_progress(input: FailureProgressInput<'_>) -> FailureProgress {
    let mut cutoff_us = input.current_cutoff_us;
    if cutoff_us.is_none()
        && input.attempted_last_row_id.is_none()
        && input.current_last_successful_cutoff_us == input.attempted_last_successful_cutoff_us
        && input.current_next_due_at_us == input.attempted_next_due_at_us
        && input.current_schedule == input.attempted_schedule
    {
        cutoff_us = input.attempted_cutoff_us;
    }
    let mut duration = input.current_duration;
    if cutoff_us.is_some() && cutoff_us == input.attempted_cutoff_us && duration.is_none() {
        duration = input.attempted_duration.map(str::to_owned);
    }
    FailureProgress {
        cutoff_us,
        duration,
    }
}

/// Captured policy and relation ownership identity used for stale-owner checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollectionOwner<'a> {
    /// Retention policy name.
    pub policy_name: &'a str,
    /// Collection identity stored in the policy.
    pub policy_collection: &'a str,
    /// Live catalog collection name.
    pub catalog_collection: &'a str,
    /// Storage row-schema relation identity.
    pub relation_id: u64,
}

impl CollectionOwner<'_> {
    /// A reloaded policy must still have its original name and storage owner.
    #[must_use]
    pub fn matches_policy(&self, policy_name: &str, policy_collection: &str) -> bool {
        self.policy_name == policy_name && self.policy_collection == policy_collection
    }

    /// Compare the catalog spelling before reading the storage relation identity.
    ///
    /// # Errors
    /// Propagates a failed relation identity lookup when the catalog owner matches.
    pub fn matches_collection<E>(
        &self,
        catalog_collection: &str,
        relation_id: impl FnOnce() -> Result<Option<u64>, E>,
    ) -> Result<bool, E> {
        Ok(self.catalog_collection == catalog_collection
            && relation_id()? == Some(self.relation_id))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        complete_cutoff, due_window_preparation, effective_pending_duration, failure_progress,
        is_due_at, preferred_legacy_pending_duration, CollectionOwner, CutoffCompletionError,
        CutoffCompletionInput, DueWindowPreparation, FailureProgressInput, PendingWindowProgress,
        ScheduleState,
    };

    #[test]
    fn should_reset_progress_when_starting_a_due_window() {
        // Arrange
        let next_due_at_us = 10_000_000;

        // Act
        let preparation = due_window_preparation(ScheduleState::Active, None, Some(next_due_at_us));
        let is_due = is_due_at(10_000_000_500, next_due_at_us);
        let progress = PendingWindowProgress::start(20_000_000);

        // Assert
        assert_eq!(
            preparation,
            DueWindowPreparation::CheckDueAt(next_due_at_us)
        );
        assert!(is_due);
        assert!(!is_due_at(9_999_999_999, next_due_at_us));
        assert_eq!(progress.cutoff_us, Some(20_000_000));
        assert_eq!(progress.retention_duration, None);
        assert_eq!(progress.last_row_id, None);
        assert_eq!(
            (progress.scanned, progress.deleted, progress.skipped),
            (0, 0, 0)
        );
    }

    #[test]
    fn should_resume_pending_work_without_requiring_a_next_due_timestamp() {
        // Arrange
        let schedule = ScheduleState::Active;
        let cutoff_us = Some(20_000_000);
        let next_due_at_us = None;

        // Act
        let preparation = due_window_preparation(schedule, cutoff_us, next_due_at_us);

        // Assert
        assert_eq!(preparation, DueWindowPreparation::ContinuePending);
    }

    #[test]
    fn should_use_the_saved_duration_for_an_open_window() {
        // Arrange
        let pending_duration = Some("30 days");
        let configured_duration = "7 days";

        // Act
        let selection = effective_pending_duration(pending_duration, configured_duration);

        // Assert
        assert_eq!(selection.value, "30 days");
        assert!(!selection.capture_configured);
    }

    #[test]
    fn should_prefer_the_existing_duration_for_a_legacy_pending_window() {
        // Arrange
        let mut checked = Vec::new();

        // Act
        let selected = preferred_legacy_pending_duration("30 days", "7 days", |duration| {
            checked.push(duration.to_owned());
            true
        });

        // Assert
        assert_eq!(selected, Some("30 days"));
        assert_eq!(checked, ["30 days"]);
    }

    #[test]
    fn should_schedule_the_next_daily_tick_on_cutoff_completion() {
        // Arrange
        let input = CutoffCompletionInput {
            cutoff_us: 12,
            enforce_at_ms: 5,
            next_due_at_us: Some(20),
            pending_deleted: 4,
            pending_skipped: 3,
        };

        // Act
        let completed = complete_cutoff(input).expect("next daily tick");

        // Assert
        assert_eq!(completed.last_successful_cutoff_us, Some(12));
        assert_eq!(completed.last_enforced_ms, Some(5));
        assert_eq!((completed.last_deleted, completed.last_skipped), (4, 3));
        assert_eq!(completed.next_due_at_us, Some(86_400_000_020));
        assert_eq!(
            (completed.pending_scanned, completed.pending_deleted),
            (0, 0)
        );
    }

    #[test]
    fn should_preserve_only_failure_progress_with_the_same_schedule_owner() {
        // Arrange
        let input = FailureProgressInput {
            current_cutoff_us: None,
            current_duration: None,
            current_last_successful_cutoff_us: Some(1),
            current_next_due_at_us: Some(2),
            current_schedule: ScheduleState::Active,
            attempted_cutoff_us: Some(3),
            attempted_duration: Some("30 days"),
            attempted_last_row_id: None,
            attempted_last_successful_cutoff_us: Some(1),
            attempted_next_due_at_us: Some(2),
            attempted_schedule: ScheduleState::Active,
        };

        // Act
        let progress = failure_progress(input);

        // Assert
        assert_eq!(progress.cutoff_us, Some(3));
        assert_eq!(progress.duration.as_deref(), Some("30 days"));
    }

    #[test]
    fn should_reject_a_replaced_collection_owner() {
        // Arrange
        let expected = CollectionOwner {
            policy_name: "events_retention",
            policy_collection: "postgres.public.events",
            catalog_collection: "postgres.public.events",
            relation_id: 12,
        };

        // Act
        let replaced =
            expected.matches_collection("postgres.public.events", || Ok::<_, ()>(Some(13)));
        let renamed = expected
            .matches_collection("postgres.public.other", || -> Result<Option<u64>, ()> {
                panic!("storage lookup after a catalog mismatch")
            });
        let moved = expected.matches_policy("events_retention", "postgres.public.other");

        // Assert
        assert_eq!(replaced, Ok(false));
        assert_eq!(renamed, Ok(false));
        assert!(!moved);
    }

    #[test]
    fn should_reject_next_due_time_overflow_when_completing_a_window() {
        // Arrange
        let input = CutoffCompletionInput {
            cutoff_us: 0,
            enforce_at_ms: 0,
            next_due_at_us: Some(i64::MAX),
            pending_deleted: 0,
            pending_skipped: 0,
        };

        // Act
        let completed = complete_cutoff(input);

        // Assert
        assert_eq!(completed, Err(CutoffCompletionError::NextDueOverflow));
    }
}
