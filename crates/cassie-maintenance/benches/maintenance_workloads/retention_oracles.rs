use cassie_maintenance::retention::{
    complete_cutoff, due_window_preparation, effective_pending_duration, failure_progress,
    is_due_at, preferred_legacy_pending_duration, window, CollectionOwner, CutoffCompletion,
    CutoffCompletionError, CutoffCompletionInput, DueWindowPreparation, FailureProgressInput,
    PendingWindowProgress, ScheduleState,
};

pub const VARIANTS: usize = 8;
const DAY: i64 = 86_400_000_000;
const FIRST: i64 = 1_728_000_000_000;

#[derive(Clone, Copy)]
pub struct Policy {
    index: usize,
    due: i64,
    reloaded_relation_id: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Tick {
    Inactive(DueWindowPreparation),
    NotYetDue,
    StaleOwner,
    Failed(Option<i64>, Option<String>),
    Completed {
        threshold: i64,
        capture_configured: bool,
        progress: CutoffCompletion,
    },
}

impl Policy {
    pub fn new(index: usize) -> Self {
        Self {
            index: index % VARIANTS,
            due: FIRST + i64::try_from(index).expect("policy count fits") * DAY,
            reloaded_relation_id: if index % VARIANTS == 3 { 9 } else { 7 },
        }
    }

    pub fn evaluate(self) -> Tick {
        let owner = CollectionOwner {
            policy_name: "activity retention",
            policy_collection: "public.activity",
            catalog_collection: "activity",
            relation_id: 7,
        };
        if !owner.matches_policy("activity retention", "public.activity")
            || !owner
                .matches_collection("activity", || Ok::<_, ()>(Some(self.reloaded_relation_id)))
                .expect("preloaded relation lookup")
        {
            return Tick::StaleOwner;
        }
        let schedule = match self.index {
            0 => ScheduleState::Unscheduled,
            1 => ScheduleState::Suspended,
            _ => ScheduleState::Active,
        };
        let pending = (self.index == 4).then_some(self.due);
        let preparation = due_window_preparation(schedule, pending, Some(self.due));
        let cutoff = match preparation {
            DueWindowPreparation::ContinuePending => pending.expect("pending cutoff"),
            DueWindowPreparation::CheckDueAt(next) => {
                let tick = i128::from(self.due) * 1_000;
                if !is_due_at(tick - i128::from(self.index == 2), next) {
                    return Tick::NotYetDue;
                }
                PendingWindowProgress::start(next)
                    .cutoff_us
                    .expect("new cutoff")
            }
            other => return Tick::Inactive(other),
        };
        let instant = window::from_micros(cutoff).expect("valid cutoff");
        let saved = if self.index == 4 {
            Some("2 HOURS")
        } else {
            None
        };
        let configured = match self.index {
            5 => "3 MiNuTeS",
            6 => "1 dAy",
            7 => "invalid",
            _ => "4 hours",
        };
        let duration = effective_pending_duration(saved, configured);
        let threshold = match window::delete_before(instant, duration.value) {
            Ok(threshold) if self.index != 5 => threshold,
            result => {
                // Model a failed first batch after duration capture, or a failed
                // preparation where the reloaded policy has already advanced.
                let attempted_duration = if result.is_ok() {
                    Some(duration.value)
                } else {
                    saved
                };
                let failed = failure_progress(FailureProgressInput {
                    current_cutoff_us: pending,
                    current_duration: None,
                    current_last_successful_cutoff_us: Some(self.due - DAY),
                    current_next_due_at_us: Some(self.due + if self.index == 7 { DAY } else { 0 }),
                    current_schedule: schedule,
                    attempted_cutoff_us: Some(cutoff),
                    attempted_duration,
                    attempted_last_row_id: None,
                    attempted_last_successful_cutoff_us: Some(self.due - DAY),
                    attempted_next_due_at_us: Some(self.due),
                    attempted_schedule: ScheduleState::Active,
                });
                return Tick::Failed(failed.cutoff_us, failed.duration);
            }
        };

        let progress = complete_cutoff(CutoffCompletionInput {
            cutoff_us: cutoff,
            enforce_at_ms: window::millis(instant),
            next_due_at_us: Some(self.due),
            pending_deleted: 7,
            pending_skipped: 2,
        })
        .expect("advance daily schedule");
        Tick::Completed {
            threshold: window::micros(threshold).expect("threshold fits"),
            capture_configured: duration.capture_configured,
            progress,
        }
    }
}

pub fn should_follow_owner_schedule_pending_and_failure_transitions(policies: &[Policy]) {
    // Arrange
    for &policy in policies {
        let due = policy.due;
        let expected = match policy.index {
            0 => Tick::Inactive(DueWindowPreparation::NoSchedule),
            1 => Tick::Inactive(DueWindowPreparation::NotDue),
            2 => Tick::NotYetDue,
            3 => Tick::StaleOwner,
            5 => Tick::Failed(Some(due), Some("3 MiNuTeS".to_owned())),
            7 => Tick::Failed(None, None),
            4 | 6 => Tick::Completed {
                threshold: due
                    - if policy.index == 4 {
                        7_200_000_000
                    } else {
                        DAY
                    },
                capture_configured: policy.index == 6,
                progress: CutoffCompletion {
                    last_successful_cutoff_us: Some(due),
                    last_enforced_ms: Some(u64::try_from(due / 1_000).expect("valid epoch")),
                    last_deleted: 7,
                    last_skipped: 2,
                    next_due_at_us: Some(due + DAY),
                    pending_scanned: 0,
                    pending_deleted: 0,
                    pending_skipped: 0,
                },
            },
            _ => unreachable!("eight policy variants"),
        };
        // Act
        let actual = policy.evaluate();
        // Assert
        assert_eq!(actual, expected, "policy variant {}", policy.index);
    }
}

pub fn should_reject_invalid_next_due_and_skip_stale_relation_lookup() {
    // Arrange
    let completion = CutoffCompletionInput {
        cutoff_us: FIRST,
        enforce_at_ms: 0,
        next_due_at_us: Some(i64::MAX),
        pending_deleted: 0,
        pending_skipped: 0,
    };
    let owner = CollectionOwner {
        policy_name: "activity retention",
        policy_collection: "public.activity",
        catalog_collection: "activity",
        relation_id: 7,
    };
    let cutoff = window::from_micros(FIRST).expect("valid legacy cutoff");
    let usable = |raw: &str| window::delete_before(cutoff, raw).is_ok();
    // Act
    let overflow = complete_cutoff(completion);
    let current = preferred_legacy_pending_duration("2 hours", "3 days", usable);
    let repair = preferred_legacy_pending_duration("invalid", "3 days", usable);
    let stale = owner.matches_collection("new_activity", || -> Result<Option<u64>, ()> {
        panic!("catalog mismatch must avoid a relation lookup")
    });
    let lookup_error = owner.matches_collection("activity", || Err("relation unavailable"));
    // Assert
    assert_eq!(overflow, Err(CutoffCompletionError::NextDueOverflow));
    assert_eq!(current, Some("2 hours"));
    assert_eq!(repair, Some("3 days"));
    assert_eq!(stale, Ok(false));
    assert_eq!(lookup_error, Err("relation unavailable"));
}
