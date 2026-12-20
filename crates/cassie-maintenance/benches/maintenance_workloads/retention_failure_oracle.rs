use cassie_maintenance::retention::{failure_progress, FailureProgressInput, ScheduleState};

pub const INPUTS: [FailureProgressInput<'static>; 8] = [
    INITIAL_ATTEMPT,
    FailureProgressInput {
        attempted_last_row_id: Some("003"),
        ..INITIAL_ATTEMPT
    },
    FailureProgressInput {
        current_cutoff_us: Some(1_100),
        ..INITIAL_ATTEMPT
    },
    FailureProgressInput {
        current_cutoff_us: Some(1_200),
        current_next_due_at_us: Some(1_900),
        attempted_duration: Some("9 days"),
        ..INITIAL_ATTEMPT
    },
    FailureProgressInput {
        current_last_successful_cutoff_us: Some(600),
        ..INITIAL_ATTEMPT
    },
    FailureProgressInput {
        current_next_due_at_us: Some(1_900),
        ..INITIAL_ATTEMPT
    },
    FailureProgressInput {
        current_schedule: ScheduleState::Suspended,
        ..INITIAL_ATTEMPT
    },
    FailureProgressInput {
        current_cutoff_us: Some(1_200),
        attempted_duration: None,
        ..INITIAL_ATTEMPT
    },
];

const INITIAL_ATTEMPT: FailureProgressInput<'_> = FailureProgressInput {
    current_cutoff_us: None,
    current_duration: None,
    current_last_successful_cutoff_us: Some(500),
    current_next_due_at_us: Some(1_200),
    current_schedule: ScheduleState::Active,
    attempted_cutoff_us: Some(1_200),
    attempted_duration: Some("2 HOURS"),
    attempted_last_row_id: None,
    attempted_last_successful_cutoff_us: Some(500),
    attempted_next_due_at_us: Some(1_200),
    attempted_schedule: ScheduleState::Active,
};

pub fn should_retain_only_progress_owned_by_the_current_or_matching_failed_window() {
    // Arrange
    let expected = [
        (Some(1_200), Some("2 HOURS")),
        (None, None),
        (Some(1_100), None),
        (Some(1_200), Some("9 days")),
        (None, None),
        (None, None),
        (None, None),
        (Some(1_200), None),
    ];
    let already_captured = FailureProgressInput {
        current_cutoff_us: Some(1_200),
        current_duration: Some("7 days".to_owned()),
        ..INITIAL_ATTEMPT
    };

    // Act
    let results = INPUTS.map(failure_progress);
    let existing = failure_progress(already_captured);

    // Assert
    assert_eq!(
        results
            .each_ref()
            .map(|result| (result.cutoff_us, result.duration.as_deref())),
        expected
    );
    assert_eq!(
        (existing.cutoff_us, existing.duration.as_deref()),
        (Some(1_200), Some("7 days"))
    );
}
