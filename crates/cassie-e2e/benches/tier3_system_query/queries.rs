//! Keep the number of SQL calls and the operation count inseparable.

use super::{stress, Value, COLUMN_QUERIES_PER_BATCH, FIXTURE_ROWS};

fn should_report_one_result_cardinality_per_query() {
    // Arrange
    for (calls, rows) in [(1, 20), (1, 50), (COLUMN_QUERIES_PER_BATCH, 1)] {
        let mut executed = 0;
        // Act
        let observed = run_queries(calls, &mut || {
            executed += 1;
            rows
        });
        // Assert
        assert_eq!(executed, calls);
        assert_eq!(observed, rows);
    }
}

pub(super) fn should_reject_incorrect_join_rows() {
    // Arrange
    let mut rows = (0_i64..50)
        .rev()
        .map(|id| {
            vec![
                Value::String(format!("user-{}", id + 100)),
                Value::Int64(id),
            ]
        })
        .collect::<Vec<_>>();
    // Act
    let valid = matches_join_fixture(&rows);
    rows[0] = vec![Value::String("user-148".into()), Value::Int64(48)];
    let duplicate = matches_join_fixture(&rows);
    rows[0] = vec![Value::String("user-149".into()), Value::Int64(50)];
    let wrong_total = matches_join_fixture(&rows);
    rows[0] = vec![Value::String("user-100000".into()), Value::Int64(0)];
    let out_of_range = matches_join_fixture(&rows);
    // Assert
    assert!(valid);
    assert!(!duplicate);
    assert!(!wrong_total);
    assert!(!out_of_range);
    assert!(!matches_join_fixture(&rows[1..]));
}

pub(super) fn measure(
    runner: &mut stress::CassieStressRunner,
    case: stress::StressCase,
    calls: u64,
    mut query: impl FnMut() -> usize,
) {
    assert!(calls > 0);
    should_report_one_result_cardinality_per_query();
    runner.measure_batch(case, calls, || run_queries(calls, &mut query));
}

fn run_queries(calls: u64, query: &mut impl FnMut() -> usize) -> usize {
    let rows = query();
    for _ in 1..calls {
        assert_eq!(query(), rows, "Tier 3 per-query result cardinality");
    }
    rows
}

// LIMIT without ORDER BY permits any 50 different matching pairs.
pub(super) fn matches_join_fixture(rows: &[Vec<Value>]) -> bool {
    let mut ids = [0_usize; 50];
    if rows.len() != ids.len() {
        return false;
    }
    for (slot, row) in ids.iter_mut().zip(rows) {
        let [Value::String(name), Value::Int64(total)] = row.as_slice() else {
            return false;
        };
        let Some(digits) = name.strip_prefix("user-") else {
            return false;
        };
        if digits.starts_with('+') || (digits.len() > 1 && digits.starts_with('0')) {
            return false;
        }
        let Ok(id) = digits.parse::<usize>() else {
            return false;
        };
        if id >= FIXTURE_ROWS || usize::try_from(*total) != Ok(id % 100) {
            return false;
        }
        *slot = id;
    }
    ids.sort_unstable();
    ids.windows(2).all(|pair| pair[0] != pair[1])
}
