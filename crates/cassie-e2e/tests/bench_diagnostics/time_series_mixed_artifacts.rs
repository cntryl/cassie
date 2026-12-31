#[path = "../../benches/support/workloads/time_series_mixed/artifacts.rs"]
mod artifacts;

mod tests {
    use super::artifacts::{
        qualification_dispatch, write_report_artifacts, write_retention_deadline_artifact,
        QualificationRoute, RetentionSamples,
    };
    use crate::fixture_dir::FixtureDir;
    use std::env::VarError;
    use std::fs;
    use std::path::PathBuf;

    const RAW_EVIDENCE: &[u8] = br#"{"scenario":"mixed"}"#;

    fn evidence_directory() -> (PathBuf, FixtureDir) {
        let path =
            std::env::temp_dir().join(format!("cassie-mixed-artifacts-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).expect("create isolated evidence directory");
        let cleanup = FixtureDir::new(&path);
        (path, cleanup)
    }

    /// Refs #1350
    #[test]
    fn should_select_full_dispatches_for_time_series_qualification() {
        // Arrange
        let cases = [
            (
                serde_json::json!({"inputs": {"metric": "non-vector", "profile": "full"}}),
                Some(QualificationRoute::AfterProduct),
            ),
            (
                serde_json::json!({"inputs": {"metric": "time-series", "profile": "full"}}),
                Some(QualificationRoute::Direct),
            ),
            (
                serde_json::json!({"inputs": {"metric": "all", "profile": "full"}}),
                None,
            ),
            (
                serde_json::json!({"inputs": {"metric": "non-vector", "profile": "smoke"}}),
                None,
            ),
            (
                serde_json::json!({"inputs": {"metric": "time-series", "profile": "smoke"}}),
                None,
            ),
            (
                serde_json::json!({"inputs": {"metric": "vector", "profile": "full"}}),
                None,
            ),
            (serde_json::json!({}), None),
        ];

        // Act
        let selected = cases
            .each_ref()
            .map(|(event, _)| qualification_dispatch(event));

        // Assert
        assert_eq!(selected, cases.map(|(_, expected)| expected));
    }

    /// Refs #1350
    #[test]
    fn should_retain_statement_progress_on_a_retention_deadline() {
        // Arrange
        let (directory, _cleanup) = evidence_directory();
        let raw = directory.join("retention-deadline.json");
        let progress = serde_json::json!({"attempted_batch": 3, "completed_batches": 2,
                                         "last_observed_progress": {"pending_scanned_rows": 512}});

        // Act
        write_retention_deadline_artifact(&raw, &progress);
        let receipt: serde_json::Value =
            serde_json::from_slice(&fs::read(raw).expect("read failure receipt")).unwrap();

        // Assert
        assert_eq!(
            receipt,
            serde_json::json!({"status": "failed", "error": "DeadlineExceeded",
                                              "final_oracle": null, "evidence": progress})
        );
    }

    /// Refs #1350
    #[test]
    fn should_distinguish_measured_samples_in_the_deadline_receipt() {
        // Arrange
        let (directory, _cleanup) = evidence_directory();
        let raw = directory.join("retention-deadline.json");
        let samples = [
            serde_json::json!({"elapsed_seconds": 1, "backlog_events": 1}),
            serde_json::json!({"elapsed_seconds": 2, "backlog_events": 2}),
            serde_json::json!({"elapsed_seconds": 3, "backlog_events": 3}),
            serde_json::json!({"elapsed_seconds": 4, "backlog_events": 4}),
        ];
        let timeline = RetentionSamples {
            samples: &samples,
            window_sample_range: 1..2,
            shutdown_sample_start: 3,
        };

        // Act
        write_retention_deadline_artifact(&raw, &serde_json::json!({"sample_timeline": timeline}));
        let receipt: serde_json::Value =
            serde_json::from_slice(&fs::read(raw).expect("read failure receipt"))
                .expect("parse failure receipt");

        // Assert
        assert_eq!(
            receipt["evidence"]["sample_timeline"],
            serde_json::json!({
                "samples": samples,
                "window_sample_range": {"start": 1, "end": 2},
                "shutdown_sample_start": 3,
            })
        );
    }

    /// Refs #1350
    #[test]
    fn should_retain_raw_evidence_for_native_mixed_pilot() {
        // Arrange
        let (directory, _cleanup) = evidence_directory();
        let raw = directory.join("mixed.json");

        // Act
        write_report_artifacts(
            &raw,
            RAW_EVIDENCE,
            true,
            &Err(VarError::NotPresent),
            |_, _| {
                panic!("native mixed pilot must only produce raw evidence");
            },
        );

        // Assert
        assert_eq!(fs::read(raw).expect("read raw evidence"), RAW_EVIDENCE);
    }

    /// Refs #1350
    #[test]
    fn should_write_product_receipts_after_raw_mixed_evidence() {
        // Arrange
        let (directory, _cleanup) = evidence_directory();
        let raw = directory.join("mixed.json");
        let receipt = directory.join("product.json");
        let profile = Ok(String::from("full"));
        let mut raw_seen_by_product = Vec::new();

        // Act
        write_report_artifacts(&raw, RAW_EVIDENCE, true, &profile, |raw_path, profile| {
            raw_seen_by_product =
                fs::read(raw_path).expect("read raw evidence at product publication");
            fs::write(&receipt, profile).expect("write product test receipt");
        });

        // Assert
        assert_eq!(raw_seen_by_product, RAW_EVIDENCE);
        assert_eq!(
            fs::read(receipt).expect("read product test receipt"),
            b"full"
        );
    }

    /// Refs #1350
    #[test]
    fn should_write_only_raw_evidence_for_product_baselines() {
        // Arrange
        let (directory, _cleanup) = evidence_directory();
        let raw = directory.join("baseline.json");
        let profile = Ok(String::from("full"));

        // Act
        write_report_artifacts(&raw, RAW_EVIDENCE, false, &profile, |_, _| {
            panic!("baseline must only produce raw evidence");
        });

        // Assert
        assert_eq!(fs::read(raw).expect("read raw evidence"), RAW_EVIDENCE);
    }
}

#[path = "../../benches/support/workloads/time_series_mixed/window.rs"]
mod window;

mod measured_window {
    use super::window::{
        try_paced_send, PacedAcknowledgements, PacedOffer, PacedWindowStep, WindowBacklog,
    };
    use std::sync::mpsc::{self, TryRecvError};
    use std::time::{Duration, Instant};

    /// Refs #1350
    #[test]
    fn should_keep_the_paced_window_open_until_its_deadline() {
        // Arrange
        let started = Instant::now();
        let last_offer = started + Duration::from_secs(7);
        let end = started + Duration::from_secs(8);
        let later = started + Duration::from_secs(9);
        let cases = [
            (last_offer, last_offer),
            (last_offer, end),
            (end, last_offer),
            (later, last_offer),
        ];

        // Act
        let steps = cases.map(|(now, next_batch)| PacedWindowStep::at(now, next_batch, end));

        // Assert
        assert_eq!(
            steps,
            [
                PacedWindowStep::Offer,
                PacedWindowStep::Wait(Duration::from_secs(1)),
                PacedWindowStep::Complete,
                PacedWindowStep::Complete
            ]
        );
    }

    /// Refs #1350
    #[test]
    fn should_retry_a_full_paced_offer_when_capacity_returns() {
        // Arrange
        let (sender, receiver) = mpsc::sync_channel(1);
        sender.try_send(1).expect("prefill writer queue");
        let now = Instant::now();
        let end = now + Duration::from_secs(1);

        // Act
        let PacedOffer::Full(pending) = try_paced_send(&sender, 2, now, end).expect("live writer")
        else {
            panic!("full queue must return the pending batch immediately");
        };
        let queued = receiver.try_recv();
        let retried = try_paced_send(&sender, pending, now, end).expect("live writer");
        let accepted = receiver.try_recv();

        // Assert
        assert_eq!(
            (queued, retried, accepted, receiver.try_recv()),
            (Ok(1), PacedOffer::Accepted, Ok(2), Err(TryRecvError::Empty)),
        );
    }

    /// Refs #1350
    #[test]
    fn should_discard_a_pending_paced_offer_at_the_deadline() {
        // Arrange
        let (sender, receiver) = mpsc::sync_channel(1);
        sender.try_send(1).expect("prefill writer queue");
        let now = Instant::now();
        let end = now + Duration::from_secs(1);
        let PacedOffer::Full(pending) = try_paced_send(&sender, 2, now, end).expect("live writer")
        else {
            panic!("the queued batch must leave the second batch pending");
        };
        receiver.try_recv().expect("restore queue capacity");

        // Act
        let retried = try_paced_send(&sender, pending, end, end).expect("live writer");

        // Assert
        assert_eq!(
            (retried, receiver.try_recv()),
            (PacedOffer::Expired, Err(TryRecvError::Empty))
        );
    }

    /// Refs #1350
    #[test]
    fn should_count_acknowledgements_within_the_paced_window() {
        // Arrange
        let before = Instant::now();
        let start = before + Duration::from_secs(1);
        let end = start + Duration::from_secs(8);
        let mut journal = PacedAcknowledgements::default();
        journal.record(before, 128, 128);
        journal.record(start, 256, 128);
        journal.record(start + Duration::from_millis(7_999), 384, 128);
        journal.record(end, 512, 128);
        journal.record(end + Duration::from_millis(1), 640, 128);

        // Act
        let counts = journal.counts(start..end, 129..641);

        // Assert
        assert_eq!(
            (counts.events, counts.batches, counts.total_before_end),
            (256, 2, 384)
        );
    }

    /// Refs #1350
    #[test]
    fn should_keep_post_window_drain_out_of_the_steady_backlog() {
        // Arrange
        let samples = [0, 128, 256, 512, 0];

        // Act
        let window = WindowBacklog::measure(0, 512, &samples[1..4], 2, 128);

        // Assert
        assert_eq!(window.growth, 512);
        assert!(!window.stable);
    }

    /// Refs #1350
    #[test]
    fn should_exclude_outside_work_from_the_measured_tail() {
        // Arrange
        let samples = [4096, 128, 128, 128, 4096];

        // Act
        let window = WindowBacklog::measure(128, 128, &samples[1..4], 2, 128);

        // Assert
        assert_eq!(window.growth, 0);
        assert!(window.stable);
    }

    /// Refs #1350
    #[test]
    fn should_preserve_exact_boundary_counts_even_without_a_sampler_tick() {
        // Arrange
        let samples = [];

        // Act
        let window = WindowBacklog::measure(128, 0, &samples, 2, 128);

        // Assert
        assert_eq!(window.growth, -128);
        assert!(!window.stable);
    }
}

/// Refs #1350
#[test]
fn should_exclude_corrections_from_steady_acknowledgements_at_every_boundary() {
    // Arrange
    let acknowledgements = window::SteadyAcknowledgements::default();
    acknowledgements.record(128, 0);

    // Act
    acknowledgements.record(128, 128);
    let during_backfill = acknowledgements.count();
    acknowledgements.record(128, 32);

    // Assert
    assert_eq!(during_backfill, 128);
    assert_eq!(acknowledgements.count(), 224);
}
