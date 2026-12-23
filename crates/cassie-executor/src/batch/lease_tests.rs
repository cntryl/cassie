use super::*;
use cassie_core::types::Value;
use cassie_runtime::controls::ExecutionSettings;
use std::time::Instant;

fn controls(budget: usize) -> QueryExecutionControls {
    QueryExecutionControls::from_limits(
        ExecutionSettings {
            query_memory_budget_bytes: budget,
            ..ExecutionSettings::default()
        },
        Instant::now(),
    )
}

fn rows(count: i64) -> Batch {
    (0..count)
        .map(|value| {
            BatchRow::new(vec![
                ("n".into(), Value::Int64(value)),
                ("text".into(), Value::String("x".repeat(100))),
            ])
        })
        .collect()
}

/// Rows that all carry one lease, as a scan returns them.
fn leased(controls: &QueryExecutionControls, count: i64, bytes: usize) -> Vec<Batch> {
    let lease = Arc::new(controls.reserve_query_memory(bytes).expect("scan lease"));
    vec![rows(count)
        .into_iter()
        .map(|row| row.with_query_memory(Some(Arc::clone(&lease))))
        .collect()]
}

fn held(batches: &[Batch]) -> usize {
    LEASE_BYTES + rows_bytes(batches.iter().flatten()).expect("row bytes")
}

#[test]
fn should_measure_shared_names_shapes_and_types_once() {
    // Arrange
    let names: Vec<ColumnName> = vec!["n".into(), "text".into()];
    let types = Arc::new(vec![DataType::BigInt, DataType::Text]);
    let shape = crate::batch::SharedShape::default();
    let batch = (0..10)
        .map(|value| {
            shape
                .row(vec![
                    (names[0].clone(), Value::Int64(value)),
                    (names[1].clone(), Value::String("x".repeat(100))),
                ])
                .with_optional_data_types(Some(Arc::clone(&types)))
        })
        .collect::<Batch>();
    let body = size_of::<BatchRow>() + 2 * size_of::<(ColumnName, Value)>() + 100;

    // Act
    let one = rows_bytes(&batch[..1]).expect("one row");
    let ten = rows_bytes(&batch).expect("ten rows");

    // Assert
    assert_eq!(ten - one, 9 * body);
    assert!(one > body);
}

#[test]
fn should_give_back_the_memory_of_rows_an_operator_dropped() {
    // Arrange
    let controls = controls(100_000);
    let mut batches = leased(&controls, 100, 90_000);
    batches[0].truncate(1);

    // Act
    settle(&controls, &mut batches, None).expect("settle");

    // Assert
    assert_eq!(controls.current_query_memory_bytes(), held(&batches));
    assert_eq!(controls.peak_query_memory_bytes(), 90_000);
    drop(batches);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_give_back_the_slots_of_rows_an_operator_dropped() {
    // Arrange
    let controls = controls(100_000);
    let mut batches = leased(&controls, 100, 90_000);
    batches[0].truncate(1);

    // Act
    settle(&controls, &mut batches, None).expect("settle");

    // Assert
    assert_eq!(batches[0].capacity(), 1, "the lease covers one slot");
}

#[test]
fn should_charge_the_rows_for_what_they_hold_beyond_their_lease() {
    // Arrange
    let controls = controls(100_000);
    let mut batches = leased(&controls, 10, 1);

    // Act
    settle(&controls, &mut batches, None).expect("settle");

    // Assert
    assert_eq!(controls.current_query_memory_bytes(), held(&batches));
}

#[test]
fn should_refuse_rows_the_budget_cannot_hold_and_release_everything() {
    // Arrange
    let controls = controls(500);
    let mut batches = leased(&controls, 10, 1);

    // Act
    let result = settle(&controls, &mut batches, None);

    // Assert
    assert!(matches!(result, Err(CassieError::ResourceLimit(_))));
    assert!(batches.is_empty());
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_collapse_a_chain_of_operator_leases_into_one() {
    // Arrange
    let controls = controls(100_000);
    let mut batches = leased(&controls, 3, 1_000);
    for bytes in [2_000, 3_000] {
        let lease = Arc::new(controls.reserve_query_memory(bytes).expect("operator"));
        let mut attacher = LeaseAttacher::new(&controls, lease);
        for row in &mut batches[0] {
            attacher.attach(row).expect("attach");
        }
    }

    // Act
    settle(&controls, &mut batches, None).expect("settle");

    // Assert
    assert!(batches[0].iter().all(|row| row.operator_memory().is_some()));
    let link = size_of::<OperatorMemory>() + 2 * size_of::<usize>();
    assert_eq!(controls.current_query_memory_bytes(), held(&batches) + link);
}

#[test]
fn should_leave_a_lease_that_another_owner_still_holds() {
    // Arrange
    let controls = controls(100_000);
    let mut batches = leased(&controls, 2, 5_000);
    let elsewhere = batches[0][0].clone();

    // Act
    settle(&controls, &mut batches, None).expect("settle");

    // Assert
    assert_eq!(
        controls.current_query_memory_bytes(),
        5_000 + held(&batches)
    );
    drop(elsewhere);
    assert_eq!(controls.current_query_memory_bytes(), held(&batches));
}

#[test]
fn should_link_rows_with_the_same_owners_through_one_node() {
    // Arrange
    let controls = controls(100_000);
    let mut batches = leased(&controls, 50, 1_000);
    let lease = Arc::new(controls.reserve_query_memory(1).expect("operator"));
    let before = controls.current_query_memory_bytes();
    let mut attacher = LeaseAttacher::new(&controls, lease);

    // Act
    for row in &mut batches[0] {
        attacher.attach(row).expect("attach");
    }

    // Assert
    let link = size_of::<OperatorMemory>() + 2 * size_of::<usize>();
    assert_eq!(controls.current_query_memory_bytes(), before + 2 * link);
}
