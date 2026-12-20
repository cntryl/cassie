//! Issue #1358: the vector reader consumes #1357 segment pruning. Segments a
//! verified summary excludes are never opened, and no segment that could hold a
//! qualifying or staged row is skipped.

use super::pair::{with_pair, with_pair_config, Pair, COL, ROW};
use cassie_storage::adapter::ColumnVectorReadSnapshot;
use cassie_storage::adapter::StorageFamily;

const ROWS: usize = 1_300;
const CHUNK: usize = 260;
const COLUMNS: &str = "a BIGINT, s TEXT, n INT";

fn row(index: usize) -> String {
    let a = if index % 50 == 7 {
        "NULL".to_owned()
    } else {
        (index * 10).to_string()
    };
    format!("({a}, 's-{:02}', {})", index / 100, index % 5)
}

fn load(pair: &Pair) {
    for (mode, suffix) in [(ROW, ""), (COL, " WITH (storage = column_store)")] {
        pair.run(&format!("CREATE TABLE t_{mode} ({COLUMNS}){suffix}"));
        for start in (0..ROWS).step_by(CHUNK) {
            let values = (start..start + CHUNK)
                .map(row)
                .collect::<Vec<_>>()
                .join(",");
            pair.run(&format!("INSERT INTO t_{mode} VALUES {values}"));
        }
    }
    pair.cassie
        .midge
        .rebuild_column_store_summaries_for_diagnostics("t_col")
        .expect("summaries");
}

fn vector(pair: &Pair) -> ColumnVectorReadSnapshot {
    pair.cassie.midge.column_vector_reads_for_diagnostics()
}

fn remove_first_summary(pair: &Pair) {
    let midge = &pair.cassie.midge;
    let prefix = midge
        .column_store_summary_prefix_for_diagnostics("t_col")
        .expect("summary prefix");
    let summaries = midge
        .raw_scan_prefix(StorageFamily::Data, &prefix)
        .expect("summary scan");
    assert!(summaries.len() > 1, "later summaries remain");
    let (first_key, _) = summaries.first().expect("first summary slot");
    assert_eq!(
        first_key.strip_prefix(prefix.as_slice()),
        Some(&[1_u8][..]),
        "the first summary key represents the None start"
    );
    midge
        .raw_delete(StorageFamily::Data, first_key)
        .expect("remove first summary slot");
}

const SELECTIVE: &str = "SELECT a, n FROM t_col WHERE a >= 12000";

#[test]
fn should_decode_no_values_in_segments_the_summaries_exclude() {
    // Arrange
    with_pair(|pair| {
        load(pair);
        let midge = &pair.cassie.midge;
        midge.set_column_pruning_enabled_for_diagnostics(false);
        let before = vector(pair);
        pair.run(SELECTIVE);
        let unpruned = vector(pair).since(before);
        midge.set_column_pruning_enabled_for_diagnostics(true);
        let skipped_before = midge.column_pruning_for_diagnostics();
        let before = vector(pair);

        // Act
        pair.run(SELECTIVE);
        let pruned = vector(pair).since(before);
        let skipped = midge.column_pruning_for_diagnostics().since(skipped_before);

        // Assert
        assert!(pruned.segments_pruned > 0, "the sorted fixture prunes");
        assert_eq!(pruned.segments_pruned, skipped.segments_skipped);
        assert_eq!(
            unpruned.values_decoded - pruned.values_decoded,
            skipped.rows_skipped * 2,
            "no value of a skipped row is decoded (two fields per row)"
        );
        assert_eq!(pruned.row_documents_built, 0);
    });
}

#[test]
fn should_return_equal_rows_for_pruned_unpruned_heap_reads() {
    // Arrange
    with_pair(|pair| {
        load(pair);
        let midge = &pair.cassie.midge;
        let heap = pair.sorted(&SELECTIVE.replace("t_col", "t_row"));

        // Act
        let pruned = pair.sorted(SELECTIVE);
        midge.set_column_pruning_enabled_for_diagnostics(false);
        let unpruned = pair.sorted(SELECTIVE);
        midge.set_column_pruning_enabled_for_diagnostics(true);

        // Assert
        assert_eq!(pruned, heap);
        assert_eq!(unpruned, heap);
    });
}

#[test]
fn should_scan_a_segment_whose_summary_no_longer_matches_its_markers() {
    // Arrange
    with_pair(|pair| {
        load(pair);
        for mode in [ROW, COL] {
            pair.run(&format!("UPDATE t_{mode} SET a = 13000 WHERE a = 100"));
        }
        let before = vector(pair);

        // Act
        let column = pair.sorted(SELECTIVE);
        let delta = vector(pair).since(before);

        // Assert
        assert_eq!(column, pair.sorted(&SELECTIVE.replace("t_col", "t_row")));
        assert!(
            column
                .iter()
                .any(|row| row[0] == cassie::types::Value::Int64(13_000)),
            "the updated row in a previously excluded segment is returned"
        );
        assert!(delta.batches > 0);
    });
}

#[test]
fn should_never_prune_a_segment_holding_a_row_the_open_transaction_staged() {
    // Arrange
    with_pair(|pair| {
        load(pair);
        let baseline_before = vector(pair);
        pair.run(SELECTIVE);
        let baseline = vector(pair).since(baseline_before);
        pair.run("BEGIN");
        for mode in [ROW, COL] {
            pair.run(&format!("UPDATE t_{mode} SET a = 13000 WHERE a = 100"));
        }
        let before = vector(pair);

        // Act
        let column = pair.sorted(SELECTIVE);
        let staged = vector(pair).since(before);
        let heap = pair.sorted(&SELECTIVE.replace("t_col", "t_row"));
        pair.run("ROLLBACK");

        // Assert
        assert_eq!(column, heap);
        assert!(
            staged.segments_pruned < baseline.segments_pruned,
            "the segment holding the staged row is read"
        );
    });
}

#[test]
fn should_return_a_leading_match_when_the_first_summary_slot_is_missing() {
    // Arrange
    with_pair_config(
        |config| {
            config.limits.parallel_aggregation_workers = 1;
            config.limits.parallel_scan_workers = 1;
        },
        |pair| {
            load(pair);
            remove_first_summary(pair);
            let heap = pair.sorted("SELECT a, n FROM t_row WHERE a = 0");
            let midge = &pair.cassie.midge;
            midge.set_column_pruning_enabled_for_diagnostics(false);
            let unpruned = pair.sorted("SELECT a, n FROM t_col WHERE a = 0");
            midge.set_column_pruning_enabled_for_diagnostics(true);
            let before = vector(pair);

            // Act
            let pruned = pair.sorted("SELECT a, n FROM t_col WHERE a = 0");
            let delta = vector(pair).since(before);

            // Assert
            assert_eq!(pruned, heap);
            assert_eq!(pruned, unpruned);
            assert_eq!(pruned.len(), 1, "the leading a = 0 row is returned");
            assert!(delta.batches > 0);
            assert!(
                delta.segments_pruned > 0,
                "later verified summaries still prune"
            );
            assert_eq!(delta.parallel_scans, 0);
            assert_eq!(delta.last_serial_label, "column-vector-worker-limit-one");
            assert_eq!(delta.row_documents_built, 0);
        },
    );
}

#[test]
fn should_read_the_missing_leading_range_in_parallel() {
    // Arrange
    with_pair_config(
        |config| {
            config.limits.parallel_aggregation_workers = 4;
            config.limits.parallel_scan_workers = 4;
        },
        |pair| {
            load(pair);
            remove_first_summary(pair);
            let sql = "SELECT a, n FROM t_col WHERE a >= 0";
            let heap = pair.sorted(&sql.replace("t_col", "t_row"));
            let midge = &pair.cassie.midge;
            midge.set_column_pruning_enabled_for_diagnostics(false);
            let unpruned = pair.sorted(sql);
            midge.set_column_pruning_enabled_for_diagnostics(true);
            let before = vector(pair);

            // Act
            let pruned = pair.sorted(sql);
            let delta = vector(pair).since(before);

            // Assert
            assert_eq!(pruned.len(), heap.len(), "all matching rows are returned");
            assert_eq!(pruned, heap);
            assert_eq!(pruned, unpruned);
            assert!(
                delta.parallel_scans > 0,
                "the vector scan uses parallel workers"
            );
            assert!(
                delta.partitions > 1,
                "the vector scan reads multiple ranges"
            );
            assert_eq!(delta.row_documents_built, 0);
        },
    );
}
