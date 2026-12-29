use super::{batch, controls, HashJoin, NumericComparisonDomain, TypedBatch};
use crate::config::CassieRuntimeLimits;
use crate::types::{DataType, Value};
use cassie_runtime::controls::{QueryCancellationHandle, QueryExecutionControls};
use cassie_runtime::CassieError;
use std::time::Instant;

fn first_join(controls: &QueryExecutionControls) -> TypedBatch {
    let left = TypedBatch::from_columns(
        controls,
        &[
            ("key".into(), DataType::BigInt),
            ("a".into(), DataType::BigInt),
            ("b".into(), DataType::BigInt),
        ],
        &[
            vec![Value::Int64(1), Value::Int64(2), Value::Int64(1)],
            vec![Value::Null, Value::Int64(20), Value::Int64(30)],
            vec![Value::Int64(5), Value::Null, Value::Int64(15)],
        ],
        3,
        Some(&[2, 0, 2, 1]),
    )
    .expect("selected facts");
    let right = batch(
        controls,
        DataType::BigInt,
        vec![Value::Int64(2), Value::Int64(1)],
    );
    let mut join = HashJoin::new(
        controls,
        &left,
        &right,
        (0, 0, NumericComparisonDomain::Exact, false),
        false,
        4,
        |_| Ok(()),
    )
    .expect("first join");
    let joined = join.next_batch(4).expect("probe").expect("matches").batch;
    assert!(joined.columns.get()[0].shares_position_owner(&joined.columns.get()[1]));
    TypedBatch::from_views(
        controls,
        joined.schema(),
        joined.columns.get(),
        joined.len(),
        Some(&[1, 0, 3, 1]),
    )
    .expect("selected join result")
}

/// Refs #1864
#[test]
fn should_share_a_composed_map_across_nullable_parents_in_a_second_join() {
    // Arrange
    let controls = controls();
    let left = first_join(&controls);
    let right = batch(
        &controls,
        DataType::BigInt,
        vec![Value::Int64(1), Value::Int64(1), Value::Int64(2)],
    );
    let mut join = HashJoin::new(
        &controls,
        &left,
        &right,
        (0, 0, NumericComparisonDomain::Exact, false),
        false,
        7,
        |_| Ok(()),
    )
    .expect("second join");

    // Act
    let output = join.next_batch(7).expect("probe").expect("matches").batch;
    drop(join);
    drop(left);
    drop(right);

    // Assert
    let pairs = (0..output.len())
        .map(|lane| {
            (
                output.value(1, lane).expect("first payload"),
                output.value(2, lane).expect("second payload"),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        pairs,
        [
            (Value::Null, Value::Int64(5)),
            (Value::Null, Value::Int64(5)),
            (Value::Int64(30), Value::Int64(15)),
            (Value::Int64(30), Value::Int64(15)),
            (Value::Int64(20), Value::Null),
            (Value::Null, Value::Int64(5)),
            (Value::Null, Value::Int64(5)),
        ]
    );
    let columns = output.columns.get();
    assert!(columns[0].shares_position_owner(&columns[1]));
    assert!(columns[1].shares_position_owner(&columns[2]));
    assert!(!columns[2].shares_position_owner(&columns[3]));
    assert!(!columns[3].shares_position_owner(&columns[4]));
    drop(output);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #1864
#[test]
fn should_distinguish_equal_length_maps_from_unrelated_gathers() {
    // Arrange
    let controls = controls();
    let source = batch(
        &controls,
        DataType::BigInt,
        vec![Value::Int64(10), Value::Int64(20), Value::Int64(30)],
    );
    let parent = &source.columns.get()[0];
    let one = parent.gather(&controls, &[2, 0, 1]).expect("first map");
    let two = parent.gather(&controls, &[1, 2, 0]).expect("different map");
    let left = TypedBatch::from_views(
        &controls,
        &[
            ("one".into(), DataType::BigInt),
            ("two".into(), DataType::BigInt),
        ],
        &[one, two],
        3,
        Some(&[1, 2, 0]),
    )
    .expect("permuted input");
    let right = batch(&controls, DataType::BigInt, vec![Value::Int64(1)]);

    // Act
    let output = super::super::gather_output(&controls, &left, &right, &[0, 1, 2], &[Some(0); 3])
        .expect("output");

    // Assert
    let columns = output.columns.get();
    assert!(!columns[0].shares_position_owner(&columns[1]));
    assert_eq!(output.value(0, 0).unwrap(), Value::Int64(10));
    assert_eq!(output.value(1, 0).unwrap(), Value::Int64(30));
    assert_eq!(output.value(0, 2).unwrap(), Value::Int64(30));
    assert_eq!(output.value(1, 2).unwrap(), Value::Int64(20));
}

/// Refs #1864
#[test]
fn should_check_each_parent_domain_before_reusing_an_inner_owner() {
    // Arrange
    let controls = controls();
    let wide = batch(
        &controls,
        DataType::BigInt,
        vec![Value::Int64(1), Value::Int64(2)],
    );
    let narrow = batch(&controls, DataType::BigInt, vec![Value::Int64(3)]);
    let map = crate::executor::typed_batch::shared_map(&controls, &[0, 1]).expect("map");
    let first = wide.columns.get()[0]
        .gather_with_join_map(&controls, map.clone())
        .expect("first view");
    // Deliberately violate the internal map contract for the second parent.
    let second = narrow.columns.get()[0]
        .gather_with_join_map(&controls, map)
        .expect("narrow view");
    let left = TypedBatch::from_views(
        &controls,
        &[
            ("wide".into(), DataType::BigInt),
            ("narrow".into(), DataType::BigInt),
        ],
        &[first, second],
        2,
        None,
    )
    .expect("input");
    let before = controls.current_query_memory_bytes();

    // Act
    let result = super::super::gather_output(&controls, &left, &narrow, &[1], &[Some(0)]);

    // Assert
    assert!(matches!(
        result,
        Err(crate::executor::QueryError::General(message))
        if message.contains("gather code is outside parent domain")
    ));
    assert_eq!(controls.current_query_memory_bytes(), before);
}

/// Refs #1864
#[test]
fn should_restart_map_sharing_after_an_intervening_direct_column() {
    // Arrange
    let controls = controls();
    let joined = first_join(&controls);
    let columns = joined.columns.get();
    let left = TypedBatch::from_views(
        &controls,
        &[
            ("p".into(), DataType::BigInt),
            ("q".into(), DataType::BigInt),
            ("r".into(), DataType::BigInt),
            ("s".into(), DataType::BigInt),
            ("t".into(), DataType::BigInt),
        ],
        &[
            columns[0].clone(),
            columns[1].clone(),
            columns[3].clone(),
            columns[2].clone(),
            columns[1].clone(),
        ],
        joined.len(),
        Some(&[1, 0, 3, 1]),
    )
    .expect("interrupted runs");
    let right = batch(&controls, DataType::BigInt, vec![Value::Int64(1)]);

    // Act
    let output = output(&controls, &left, &right).expect("combined maps");

    // Assert
    let columns = output.columns.get();
    assert!(columns[0].shares_position_owner(&columns[1]));
    assert!(!columns[1].shares_position_owner(&columns[2]));
    assert!(!columns[1].shares_position_owner(&columns[3]));
    assert!(columns[3].shares_position_owner(&columns[4]));
    assert_eq!(output.value(1, 0).unwrap(), Value::Int64(20));
    assert_eq!(output.value(3, 0).unwrap(), Value::Null);
    assert_eq!(output.value(4, 0).unwrap(), Value::Int64(20));
}

/// Refs #1864
#[test]
fn should_retire_only_the_last_alias_of_a_composed_nullable_dictionary() {
    // Arrange
    let controls = controls();
    let source = batch(
        &controls,
        DataType::BigInt,
        vec![Value::Int64(10), Value::Int64(20), Value::Int64(30)],
    );
    let parent = &source.columns.get()[0];
    let dictionary = parent
        .dictionary(&controls, &[2, 0, 1], &[true, false, true])
        .expect("coded values");
    let map = crate::executor::typed_batch::shared_map(&controls, &[1, 2, 0]).expect("map");
    let first = parent
        .gather_with_join_map(&controls, map.clone())
        .expect("sequence view");
    let second = dictionary
        .gather_with_join_map(&controls, map)
        .expect("dictionary view");
    let left = TypedBatch::from_views(
        &controls,
        &[
            ("a".into(), DataType::BigInt),
            ("b".into(), DataType::BigInt),
        ],
        &[first, second],
        3,
        None,
    )
    .expect("input");

    // Act
    let output = super::super::gather_output(&controls, &left, &source, &[2, 0, 2], &[Some(0); 3])
        .expect("output");
    let retained = output.columns.get()[1].clone();
    assert!(retained.shares_position_owner(&output.columns.get()[0]));
    drop((output, left, dictionary, source));

    // Assert
    assert_eq!(retained.cell(0).unwrap().to_owned(), Value::Int64(30));
    assert_eq!(retained.cell(1).unwrap().to_owned(), Value::Null);
    assert_eq!(retained.cell(2).unwrap().to_owned(), Value::Int64(30));
    assert!(controls.current_query_memory_bytes() > 0);
    drop(retained);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #1864
#[test]
fn should_keep_slice_parents_on_the_original_gather_path() {
    // Arrange
    let controls = controls();
    let source = batch(
        &controls,
        DataType::BigInt,
        vec![Value::Int64(10), Value::Int64(20), Value::Int64(30)],
    );
    let slice = source.columns.get()[0]
        .slice(&controls, 1, 2)
        .expect("slice");
    let map = crate::executor::typed_batch::shared_map(&controls, &[1, 0]).expect("map");
    let view = slice
        .gather_with_join_map(&controls, map)
        .expect("view over slice");
    let left = TypedBatch::from_views(
        &controls,
        &[
            ("a".into(), DataType::BigInt),
            ("b".into(), DataType::BigInt),
        ],
        &[view.clone(), view],
        2,
        None,
    )
    .expect("views");

    // Act
    let output = super::super::gather_output(&controls, &left, &source, &[1, 0], &[Some(1), None])
        .expect("output");

    // Assert
    assert!(!output.columns.get()[0].shares_position_owner(&output.columns.get()[1]));
    assert_eq!(output.value(0, 0).unwrap(), Value::Int64(20));
    assert_eq!(output.value(1, 1).unwrap(), Value::Int64(30));
    assert_eq!(output.value(2, 1).unwrap(), Value::Null);
}

fn output(
    controls: &QueryExecutionControls,
    left: &TypedBatch,
    right: &TypedBatch,
) -> Result<TypedBatch, crate::executor::QueryError> {
    super::super::gather_output(controls, left, right, &[2, 0, 2, 1], &[Some(0); 4])
}

fn limited_controls(bytes: usize) -> QueryExecutionControls {
    QueryExecutionControls::from_limits(
        &CassieRuntimeLimits {
            query_memory_budget_bytes: bytes,
            ..CassieRuntimeLimits::default()
        },
        Instant::now(),
    )
}

/// Refs #1864
#[test]
fn should_admit_the_first_composed_map_before_its_column_view() {
    // Arrange
    let source = controls();
    let left = first_join(&source);
    let right = batch(&source, DataType::BigInt, vec![Value::Int64(1)]);
    let cancellation = QueryCancellationHandle::new();
    let scratch = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancellation.clone(),
    );
    cancellation.cancel();
    // Stop at the first column after the output scratch is admitted.
    assert!(output(&scratch, &left, &right).is_err());
    let initial = scratch.peak_query_memory_bytes();
    let map = crate::executor::typed_batch::owner_bytes::<Vec<usize>>(4 * size_of::<usize>())
        .expect("composed owner");
    let exact = limited_controls(initial + map);
    let short = limited_controls(initial + map - 1);

    // Act
    let admitted = output(&exact, &left, &right);
    let refused = output(&short, &left, &right);

    // Assert
    // The exact budget fits the map alone. Both requests must still refuse.
    assert!(matches!(
        admitted.map_err(CassieError::from),
        Err(CassieError::ResourceLimit(_))
    ));
    assert!(matches!(
        refused.map_err(CassieError::from),
        Err(CassieError::ResourceLimit(_))
    ));
    assert_eq!(exact.peak_query_memory_bytes(), initial + map);
    assert_eq!(short.peak_query_memory_bytes(), initial);
    assert_eq!(exact.current_query_memory_bytes(), 0);
    assert_eq!(short.current_query_memory_bytes(), 0);
}

/// Refs #1864
#[test]
fn should_release_composed_map_owners_at_the_exact_admission_boundary() {
    // Arrange
    let source = controls();
    let left = first_join(&source);
    let right = batch(&source, DataType::BigInt, vec![Value::Int64(1)]);
    let before = source.current_query_memory_bytes();
    let reference = controls();
    drop(output(&reference, &left, &right).expect("reference"));
    let peak = reference.peak_query_memory_bytes();
    let exact = limited_controls(peak);
    let limited = limited_controls(peak - 1);

    // Act
    let refused = output(&limited, &left, &right);
    let admitted = output(&exact, &left, &right).expect("exact peak");

    // Assert
    assert!(matches!(
        refused.map_err(CassieError::from),
        Err(CassieError::ResourceLimit(_))
    ));
    assert_eq!(limited.current_query_memory_bytes(), 0);
    assert_eq!(source.current_query_memory_bytes(), before);
    assert_eq!(admitted.value(1, 0).expect("payload"), Value::Int64(20));
    drop(admitted);
    assert_eq!(exact.current_query_memory_bytes(), 0);
    assert_eq!(reference.current_query_memory_bytes(), 0);
}

/// Refs #1864
#[test]
fn should_release_provisional_composed_output_on_cancellation() {
    // Arrange
    let source = controls();
    let left = first_join(&source);
    let right = batch(&source, DataType::BigInt, vec![Value::Int64(1)]);
    let before = source.current_query_memory_bytes();
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancellation.clone(),
    );
    cancellation.cancel();

    // Act
    let canceled = output(&controls, &left, &right);

    // Assert
    assert!(matches!(
        canceled.map_err(CassieError::from),
        Err(CassieError::QueryCanceled)
    ));
    assert_eq!(controls.current_query_memory_bytes(), 0);
    assert_eq!(source.current_query_memory_bytes(), before);
}
