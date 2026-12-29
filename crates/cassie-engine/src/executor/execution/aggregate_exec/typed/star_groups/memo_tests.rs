use super::super::star_tests::{answer, ledger};
use super::Memo;
use crate::config::CassieRuntimeLimits;
use crate::executor::QueryError;
use crate::types::Value;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use std::time::Instant;

const ENTRY: usize = std::mem::size_of::<u64>() + 64;

fn controls(budget: usize) -> QueryExecutionControls {
    QueryExecutionControls::from_limits(
        &CassieRuntimeLimits {
            query_memory_budget_bytes: budget,
            ..CassieRuntimeLimits::default()
        },
        Instant::now(),
    )
}

/// Refs #1864
#[test]
fn should_keep_small_singleton_identities_out_of_the_boxed_group_map() {
    // Arrange
    let controls = controls(5 * ENTRY);
    let mut memo = Memo::new(&controls, 1).unwrap();
    let identities = [0, 15, 16, u64::MAX, i64::MIN.cast_unsigned()];

    // Act
    for (slot, id) in identities.into_iter().enumerate() {
        memo.remember(&[id], slot).unwrap();
    }
    let positions = identities.map(|id| memo.get(&[id]));
    let boxed = memo.slots.len();
    let retained = controls.current_query_memory_bytes();
    drop(memo);

    // Assert
    assert_eq!(positions, [Some(0), Some(1), Some(2), Some(3), Some(4)]);
    assert_eq!(retained, 5 * ENTRY);
    assert_eq!(controls.current_query_memory_bytes(), 0);
    assert_eq!(boxed, 3);
}

/// Refs #1864
#[test]
fn should_retire_direct_group_positions_at_the_batch_boundary() {
    // Arrange
    let controls = controls(ENTRY);
    let mut first = Memo::new(&controls, 1).unwrap();
    first.remember(&[7], 11).unwrap();

    // Act
    let old = first.get(&[7]);
    drop(first);
    let mut next = Memo::new(&controls, 1).unwrap();
    let initial = next.get(&[7]);
    next.remember(&[7], 0).unwrap();

    // Assert
    assert_eq!(old, Some(11));
    assert_eq!(initial, None);
    assert_eq!(next.get(&[7]), Some(0));
    assert_eq!(controls.current_query_memory_bytes(), ENTRY);
}

/// Refs #1864
#[test]
fn should_admit_direct_group_positions_before_publication() {
    // Arrange
    let short = controls(ENTRY - 1);
    let exact = controls(ENTRY);
    let mut rejected = Memo::new(&short, 1).unwrap();
    let mut admitted = Memo::new(&exact, 1).unwrap();

    // Act
    let denied = rejected.remember(&[15], 0);
    admitted.remember(&[15], 0).unwrap();
    let next = admitted.remember(&[16], 1);

    // Assert
    assert!(matches!(
        denied,
        Err(QueryError::Cassie(CassieError::ResourceLimit(_)))
    ));
    assert!(matches!(
        next,
        Err(QueryError::Cassie(CassieError::ResourceLimit(_)))
    ));
    assert_eq!(rejected.get(&[15]), None);
    assert_eq!(admitted.get(&[15]), Some(0));
    assert_eq!(admitted.get(&[16]), None);
    assert_eq!(short.current_query_memory_bytes(), 0);
    assert_eq!(exact.current_query_memory_bytes(), ENTRY);
}

/// Refs #1864
#[test]
fn should_count_sparse_group_positions_against_the_same_limit_as_direct_slots() {
    // Arrange
    let controls = controls((Memo::LIMIT + 1) * ENTRY);
    let mut memo = Memo::new(&controls, 1).unwrap();
    for slot in 0..Memo::LIMIT - 1 {
        let id = u64::try_from(slot).unwrap() + 16;
        memo.remember(&[id], slot).unwrap();
    }

    // Act
    memo.remember(&[0], Memo::LIMIT - 1).unwrap();
    memo.remember(&[15], Memo::LIMIT).unwrap();
    memo.remember(&[u64::MAX], Memo::LIMIT).unwrap();

    // Assert
    assert_eq!(memo.get(&[16]), Some(0));
    assert_eq!(memo.get(&[0]), Some(Memo::LIMIT - 1));
    assert_eq!(memo.get(&[15]), None);
    assert_eq!(memo.get(&[u64::MAX]), None);
    assert_eq!(controls.current_query_memory_bytes(), Memo::LIMIT * ENTRY);
}

/// Refs #1864
#[test]
fn should_keep_each_composite_identity_in_the_existing_group_map() {
    // Arrange
    let charge = ENTRY + std::mem::size_of::<u64>();
    let controls = controls(2 * charge);
    let mut memo = Memo::new(&controls, 2).unwrap();

    // Act
    memo.remember(&[0, 1], 0).unwrap();
    memo.remember(&[0, 2], 1).unwrap();

    // Assert
    assert_eq!(memo.get(&[0, 1]), Some(0));
    assert_eq!(memo.get(&[0, 2]), Some(1));
    assert_eq!(memo.get(&[0]), None);
    assert_eq!(memo.slots.len(), 2);
    assert_eq!(controls.current_query_memory_bytes(), 2 * charge);
}

/// Refs #1864
#[test]
fn should_merge_duplicate_dimension_labels_without_merging_null_with_the_rollup_total() {
    // Arrange
    let (cassie, session) = ledger();
    for sql in [
        "CREATE TABLE labels (id INT, label TEXT)",
        "INSERT INTO labels VALUES (1, 'x'), (1, 'x'), (2, NULL), (3, 'y')",
    ] {
        cassie.execute_sql(&session, sql, vec![]).unwrap();
    }
    let sql = "SELECT l.label, GROUPING(l.label), SUM(p.credit), COUNT(*) \
        FROM postings p JOIN accounts a ON a.id = p.account_id \
        JOIN labels l ON l.id = a.id GROUP BY ROLLUP(l.label) ORDER BY 2, 1 NULLS LAST";

    // Act
    let (rows, joins) = answer(&cassie, &session, sql);

    // Assert
    let integer = Value::Int64;
    assert_eq!(joins, 0);
    assert_eq!(
        rows,
        [
            vec![
                Value::String("x".into()),
                integer(0),
                integer(2800),
                integer(4)
            ],
            vec![
                Value::String("y".into()),
                integer(0),
                integer(200),
                integer(2)
            ],
            vec![Value::Null, integer(0), integer(0), integer(2)],
            vec![Value::Null, integer(1), integer(3000), integer(8)],
        ]
    );
}
