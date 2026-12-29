use std::sync::Arc;
use std::time::Instant;

use super::{entry_key, fixture, probe, put_entry, CassieError, IndexMeta, Midge};
use crate::adapter::request_test_support::TestRequest;
use crate::adapter::{
    NativeStatementReadScope, NativeStatementSnapshot, ScalarIndexBound, ScalarIndexScanRequest,
    StorageFamily, TransactionMode,
};
use crate::catalog::IndexKind;
use cassie_runtime::controls::scan_control::{
    query_scan_control_test_guard, set_query_scan_cancellation_after_entries,
};
use serde_json::json;

fn prefix() -> ScalarIndexScanRequest {
    ScalarIndexScanRequest {
        equality_prefix: vec![json!(7)],
        ..ScalarIndexScanRequest::default()
    }
}

fn with_matches(matches: usize) -> (Midge, IndexMeta) {
    let (midge, index) = fixture();
    let mut tx = midge
        .begin_raw_family_adapter_tx(StorageFamily::Data, TransactionMode::ReadWrite)
        .expect("writer");
    // The fixture already has one hit.
    for row in 1..matches {
        tx.put(entry_key(&index, &row.to_string()), Vec::new(), None)
            .expect("store hit");
    }
    tx.commit(midge.write_options_buffered()).expect("commit");
    (midge, index)
}

fn count(midge: &Midge, index: &IndexMeta, limit: u64) -> (bool, u64) {
    let controls = TestRequest::default();
    let before = midge.query_scan_entries_for_diagnostics();
    let below = midge
        .scalar_index_entries_below(index, &prefix(), &controls.context(), limit)
        .expect("bounded count");
    assert_eq!(controls.current_query_memory_bytes(), 0);
    (below, midge.query_scan_entries_for_diagnostics() - before)
}

/// Refs #1864
#[test]
fn should_reuse_a_large_index_count_only_up_to_its_proven_threshold() {
    // Arrange
    let (midge, index) = with_matches(750);

    // Act
    let first = count(&midge, &index, 750);
    let smaller = count(&midge, &index, 187);
    let equal = count(&midge, &index, 750);
    let larger = count(&midge, &index, 751);
    let larger_again = count(&midge, &index, 751);

    // Assert
    assert_eq!(first, (false, 750));
    assert_eq!(smaller, (false, 0));
    assert_eq!(equal, (false, 0));
    assert_eq!(larger, (true, 750));
    assert_eq!(larger_again, (true, 750));
}

/// Refs #1864
#[test]
fn should_visit_a_larger_threshold_after_a_shorter_index_count() {
    // Arrange
    let (midge, index) = with_matches(751);

    // Act
    let smaller = count(&midge, &index, 187);
    let larger = count(&midge, &index, 750);
    let repeated = count(&midge, &index, 187);

    // Assert
    assert_eq!(smaller, (false, 187));
    assert_eq!(larger, (false, 750));
    assert_eq!(repeated, (false, 0));
}

/// Refs #1864
#[test]
fn should_reuse_a_complete_large_count_for_every_threshold_without_serving_rows() {
    // Arrange
    let (midge, index) = with_matches(348);
    let mut expected = (1..348).map(|row| row.to_string()).collect::<Vec<_>>();
    expected.push("a".to_owned());
    expected.sort_unstable();
    let controls = TestRequest::default();

    // Act
    let first = count(&midge, &index, 750);
    let smaller = count(&midge, &index, 187);
    let exact = count(&midge, &index, 348);
    let larger = count(&midge, &index, 751);
    let repeated = count(&midge, &index, 750);
    let before = midge.query_scan_entries_for_diagnostics();
    let ids = probe(&midge, &index, &controls).expect("ordered rows");

    // Assert
    assert_eq!(first, (true, 348));
    assert_eq!(smaller, (false, 0));
    assert_eq!(exact, (false, 0));
    assert_eq!(larger, (true, 0));
    assert_eq!(repeated, (true, 0));
    assert_eq!(ids, expected);
    assert_eq!(midge.query_scan_entries_for_diagnostics() - before, 348);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #1864
#[test]
fn should_replay_small_complete_probes_without_an_exact_count_entry() {
    // Arrange
    let (midge, index) = with_matches(64);

    // Act
    let first = count(&midge, &index, 65);
    let second = count(&midge, &index, 65);

    // Assert
    assert_eq!(first, (true, 64));
    assert_eq!(second, (true, 64));
    assert_eq!(midge.index_probe_cache_metrics().fills, 1);
}

/// Refs #1864
#[test]
fn should_keep_index_count_proofs_with_their_own_snapshot_across_a_write() {
    // Arrange
    let (midge, index) = with_matches(749);
    let midge = Arc::new(midge);
    let controls = TestRequest::default();
    let old = NativeStatementSnapshot::capture(&midge, "postgres", &controls.context(), false)
        .expect("old snapshot");
    assert_eq!(count(&midge, &index, 750), (true, 749));
    assert_eq!(count(&midge, &index, 750), (true, 0));
    put_entry(&midge, &index, "new");
    let fresh = NativeStatementSnapshot::capture(&midge, "postgres", &controls.context(), false)
        .expect("fresh snapshot");

    // Act
    let current = count(&midge, &index, 750);
    let historical = {
        let _scope = NativeStatementReadScope::enter(Some(&old), None);
        count(&midge, &index, 750)
    };
    let visible = {
        let _scope = NativeStatementReadScope::enter(Some(&fresh), None);
        count(&midge, &index, 750)
    };
    midge
        .raw_delete(StorageFamily::Data, &entry_key(&index, "new"))
        .expect("remove hit");
    let after = count(&midge, &index, 750);

    // Assert
    assert_eq!(current, (false, 750));
    assert_eq!(historical, (true, 749));
    assert_eq!(visible, (false, 750));
    assert_eq!(after, (true, 749));
    drop((old, fresh));
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #1864
#[test]
fn should_keep_index_counts_separate_from_ordered_rows_given_different_bounds() {
    // Arrange
    let (midge, index) = fixture();
    put_entry(&midge, &index, "b");
    let controls = TestRequest::default();
    let mut request = ScalarIndexScanRequest {
        lower_bound: Some(ScalarIndexBound {
            value: json!(7),
            inclusive: true,
        }),
        ..ScalarIndexScanRequest::default()
    };
    let below = |request: &ScalarIndexScanRequest| {
        midge.scalar_index_entries_below(&index, request, &controls.context(), 2)
    };

    // Act
    let exact = count(&midge, &index, 2);
    let ids = probe(&midge, &index, &controls).expect("ordered row IDs");
    let repeated = count(&midge, &index, 2);
    let inclusive = below(&request).expect("inclusive bound");
    request.lower_bound.as_mut().expect("bound").inclusive = false;
    let exclusive = below(&request).expect("exclusive bound");
    let limited = below(&ScalarIndexScanRequest {
        limit: Some(1),
        ..prefix()
    })
    .expect("limited");
    let empty = below(&ScalarIndexScanRequest {
        limit: Some(0),
        ..prefix()
    })
    .expect("empty");
    let reverse = below(&ScalarIndexScanRequest {
        reverse: true,
        ..prefix()
    })
    .expect("reverse");

    // Assert
    assert_eq!(exact, (false, 2));
    assert_eq!(ids, ["a", "b"]);
    assert_eq!(repeated, (false, 0));
    assert!(!inclusive);
    assert!(exclusive);
    assert!(limited);
    assert!(empty);
    assert!(!reverse);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #1864
#[test]
fn should_revisit_index_entries_when_the_probe_cache_is_disabled() {
    // Arrange
    let (midge, index) = with_matches(65);
    count(&midge, &index, 65);
    midge.configure_row_cache_budget(0);

    // Act
    let first = count(&midge, &index, 65);
    let second = count(&midge, &index, 65);

    // Assert
    assert_eq!(first, (false, 65));
    assert_eq!(second, (false, 65));
    assert_eq!(midge.index_probe_cache_metrics().bytes, 0);
}

/// Refs #1864
#[test]
fn should_preserve_the_controlled_index_visit_after_a_count_proof() {
    // Arrange
    let (midge, index) = with_matches(65);
    let warm = count(&midge, &index, 65);
    let _guard = query_scan_control_test_guard();
    let controls = TestRequest::default();
    set_query_scan_cancellation_after_entries(Some(2));
    let before = midge.query_scan_entries_for_diagnostics();

    // Act
    let canceled = midge.scalar_index_entries_below(&index, &prefix(), &controls.context(), 65);

    // Assert
    assert_eq!(warm, (false, 65));
    assert!(matches!(canceled, Err(CassieError::QueryCanceled)));
    assert_eq!(midge.query_scan_entries_for_diagnostics() - before, 2);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #1864
#[test]
fn should_not_publish_a_count_from_an_interrupted_index_scan() {
    // Arrange
    let (midge, index) = with_matches(65);
    let canceled = {
        let _guard = query_scan_control_test_guard();
        let controls = TestRequest::default();
        set_query_scan_cancellation_after_entries(Some(65));
        midge.scalar_index_entries_below(&index, &prefix(), &controls.context(), 65)
    };

    // Act
    let first = count(&midge, &index, 65);
    let second = count(&midge, &index, 65);

    // Assert
    assert!(matches!(canceled, Err(CassieError::QueryCanceled)));
    assert_eq!(first, (false, 65));
    assert_eq!(second, (false, 0));
}

/// Refs #1864
#[test]
fn should_discard_an_interrupted_large_range_before_its_exact_count_is_known() {
    // Arrange
    let (midge, index) = with_matches(66);
    let canceled = {
        let _guard = query_scan_control_test_guard();
        let controls = TestRequest::default();
        set_query_scan_cancellation_after_entries(Some(66));
        midge.scalar_index_entries_below(&index, &prefix(), &controls.context(), 750)
    };
    let before = midge.index_probe_cache_metrics().fills;

    // Act
    let first = count(&midge, &index, 750);
    let second = count(&midge, &index, 750);

    // Assert
    assert!(matches!(canceled, Err(CassieError::QueryCanceled)));
    assert_eq!(before, 0);
    assert_eq!(first, (true, 66));
    assert_eq!(second, (true, 0));
}

/// Refs #1864
#[test]
fn should_validate_the_index_before_using_an_exact_count() {
    // Arrange
    let (midge, index) = with_matches(65);
    let controls = TestRequest::default();
    let mut invalid = index.clone();
    invalid.kind = IndexKind::FullText;
    let check = || midge.scalar_index_entries_below(&invalid, &prefix(), &controls.context(), 750);
    let cold_error = check();
    let before = midge.index_probe_cache_metrics().fills;
    let first = count(&midge, &index, 750);

    // Act
    let warm_error = check();
    let second = count(&midge, &index, 750);

    // Assert
    assert!(matches!(cold_error, Err(CassieError::Unsupported(_))));
    assert!(matches!(warm_error, Err(CassieError::Unsupported(_))));
    assert_eq!(before, 0);
    assert_eq!(first, (true, 65));
    assert_eq!(second, (true, 0));
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #1864
#[test]
fn should_check_request_controls_before_answering_an_index_count() {
    // Arrange
    let (midge, index) = with_matches(65);
    count(&midge, &index, 65);
    let canceled = TestRequest::default();
    canceled.cancel();
    let mut expired = TestRequest::default();
    expired.deadline = Some(Instant::now());
    let before = midge.query_scan_entries_for_diagnostics();
    let check = |request: &TestRequest| {
        midge.scalar_index_entries_below(&index, &prefix(), &request.context(), 65)
    };

    // Act
    let cancel_error = check(&canceled);
    let deadline_error = check(&expired);

    // Assert
    assert!(matches!(cancel_error, Err(CassieError::QueryCanceled)));
    assert!(matches!(deadline_error, Err(CassieError::DeadlineExceeded)));
    assert_eq!(midge.query_scan_entries_for_diagnostics(), before);
}

/// Refs #1864
#[test]
fn should_discard_a_count_proof_after_rebuilding_its_index() {
    // Arrange
    let (midge, index) = with_matches(65);
    let before = count(&midge, &index, 65);
    // The fixture writes index keys directly. Rebuilding from the empty
    // owning relation must retire them.
    midge
        .rebuild_scalar_index_for_index(&index)
        .expect("rebuild");

    // Act
    let after = count(&midge, &index, 65);

    // Assert
    assert_eq!(before, (false, 65));
    assert_eq!(after, (true, 0));
}
