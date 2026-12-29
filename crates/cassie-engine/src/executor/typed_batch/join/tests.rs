use super::{HashJoin, HashJoinBuild};
use crate::executor::typed_batch::TypedBatch;
use crate::sql::numeric_comparison::NumericComparisonDomain;
use crate::types::{DataType, Value};
use cassie_runtime::controls::QueryExecutionControls;

#[test]
fn should_preserve_typed_join_row_semantics_in_capped_batches() {
    // Arrange
    let limits = crate::config::CassieRuntimeLimits::default();
    let controls = QueryExecutionControls::from_limits(&limits, std::time::Instant::now());
    let schema = [
        ("key".into(), DataType::BigInt),
        ("payload".into(), DataType::Text),
    ];
    let left = TypedBatch::from_columns(
        &controls,
        &schema,
        &[
            vec![Value::Int64(1), Value::Null, Value::Int64(2)],
            vec![
                Value::String("left".into()),
                Value::String("null".into()),
                Value::String("unmatched".into()),
            ],
        ],
        3,
        Some(&[0, 0, 1, 2]),
    )
    .expect("left input");
    let right = TypedBatch::from_columns(
        &controls,
        &schema,
        &[
            vec![Value::Int64(1), Value::Int64(1), Value::Null],
            vec![
                Value::String("first".into()),
                Value::String("second".into()),
                Value::String("never".into()),
            ],
        ],
        3,
        None,
    )
    .expect("right input");
    let mut join = HashJoin::new(
        &controls,
        &left,
        &right,
        (0, 0, NumericComparisonDomain::Exact, false),
        true,
        2,
        |_| Ok(()),
    )
    .expect("typed join");

    // Act
    let mut values = Vec::new();
    let mut lengths = Vec::new();
    while let Some(output) = join.next_batch(usize::MAX).expect("joined batch") {
        let batch = output.batch;
        lengths.push(batch.len());
        assert_eq!(batch.schema().len(), 4);
        for lane in 0..batch.len() {
            values.push((batch.value(1, lane).unwrap(), batch.value(3, lane).unwrap()));
        }
    }

    // Assert
    assert_eq!(lengths, vec![2, 2, 2]);
    assert_eq!(
        values,
        vec![
            (Value::String("left".into()), Value::String("first".into())),
            (Value::String("left".into()), Value::String("second".into())),
            (Value::String("left".into()), Value::String("first".into())),
            (Value::String("left".into()), Value::String("second".into())),
            (Value::String("null".into()), Value::Null),
            (Value::String("unmatched".into()), Value::Null),
        ]
    );
}

#[test]
fn should_reuse_one_dimension_build_across_fact_probe_batches() {
    // Arrange
    let controls = controls();
    let dimension_schema = [
        ("key".into(), DataType::BigInt),
        ("label".into(), DataType::Text),
    ];
    let dimension = TypedBatch::from_columns(
        &controls,
        &dimension_schema,
        &[
            vec![Value::Int64(10), Value::Int64(10), Value::Int64(20)],
            vec![
                Value::String("first".to_owned()),
                Value::String("second".to_owned()),
                Value::String("third".to_owned()),
            ],
        ],
        3,
        None,
    )
    .expect("filtered dimension batch");
    let fact_schema = [
        ("key".into(), DataType::BigInt),
        ("id".into(), DataType::BigInt),
    ];
    let first_facts = TypedBatch::from_columns(
        &controls,
        &fact_schema,
        &[vec![Value::Int64(99)], vec![Value::Int64(1)]],
        1,
        None,
    )
    .expect("first fact batch");
    let later_facts = TypedBatch::from_columns(
        &controls,
        &fact_schema,
        &[
            vec![Value::Int64(10), Value::Int64(20)],
            vec![Value::Int64(2), Value::Int64(3)],
        ],
        2,
        None,
    )
    .expect("later fact batch");
    let build_visits = std::cell::Cell::new(0);
    let build = HashJoinBuild::new(
        &controls,
        &dimension,
        0,
        NumericComparisonDomain::Exact,
        false,
        |_| {
            build_visits.set(build_visits.get() + 1);
            Ok(())
        },
    )
    .expect("one admitted dimension build");
    assert_eq!(build_visits.get(), dimension.len());

    // Act
    let mut first_probe = build
        .probe_batch(&first_facts, 0, false, 1)
        .expect("first probe");
    let first_outputs = collect_join_pairs(&mut first_probe);
    let mut later_probe = build
        .probe_batch(&later_facts, 0, false, 1)
        .expect("later probe");
    let later_outputs = collect_join_pairs(&mut later_probe);

    // Assert
    assert_eq!(
        first_outputs,
        [] as [(Value, Value); 0],
        "the first fact probe has no matches"
    );
    assert_eq!(
        later_outputs,
        vec![
            (Value::Int64(2), Value::String("first".to_owned())),
            (Value::Int64(2), Value::String("second".to_owned())),
            (Value::Int64(3), Value::String("third".to_owned())),
        ]
    );
    assert_eq!(build.build_rows(), 3);
    assert_eq!(build_visits.get(), dimension.len());
}

fn collect_join_pairs(probe: &mut super::HashJoinProbe<'_, '_>) -> Vec<(Value, Value)> {
    let mut pairs = Vec::new();
    while let Some(output) = probe.next_batch(usize::MAX).expect("probe output batch") {
        for lane in 0..output.batch.len() {
            pairs.push((
                output.batch.value(1, lane).expect("fact id"),
                output.batch.value(3, lane).expect("dimension label"),
            ));
        }
    }
    pairs
}

#[test]
fn should_match_exact_numeric_join_keys() {
    // Arrange
    let controls = controls();
    let left = batch(
        &controls,
        DataType::BigInt,
        vec![
            Value::Int64(0),
            Value::Int64(9_007_199_254_740_993),
            Value::Int64(9_007_199_254_740_992),
        ],
    );
    let right = batch(
        &controls,
        DataType::Float,
        vec![
            Value::Float64(-0.0),
            Value::Float64(0.0),
            Value::Float64(9_007_199_254_740_992.0),
        ],
    );
    let mut join = HashJoin::new(
        &controls,
        &left,
        &right,
        (0, 0, NumericComparisonDomain::Exact, false),
        false,
        1,
        |_| Ok(()),
    )
    .unwrap();

    // Act
    let mut rows = Vec::new();
    while let Some(output) = join.next_batch(usize::MAX).unwrap() {
        rows.push((
            output.batch.value(0, 0).unwrap(),
            output.batch.value(1, 0).unwrap(),
        ));
    }

    // Assert
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].0, Value::Int64(0));
    assert_eq!(rows[1].0, Value::Int64(0));
    assert_eq!(rows[2].0, Value::Int64(9_007_199_254_740_992));
    assert!(matches!(rows[0].1, Value::Float64(value) if value.to_bits() == (-0.0_f64).to_bits()));
}

#[test]
fn should_extend_empty_typed_right_input_with_complete_outer_schema() {
    // Arrange
    let controls = controls();
    let left = batch(
        &controls,
        DataType::Boolean,
        vec![Value::Bool(true), Value::Null],
    );
    let right = TypedBatch::from_columns(
        &controls,
        &[
            ("key".into(), DataType::Boolean),
            ("text".into(), DataType::Text),
        ],
        &[vec![], vec![]],
        0,
        None,
    )
    .unwrap();
    let mut join = HashJoin::new(
        &controls,
        &left,
        &right,
        (0, 0, NumericComparisonDomain::Exact, false),
        true,
        1,
        |_| Ok(()),
    )
    .unwrap();

    // Act
    let mut count = 0;
    while let Some(output) = join.next_batch(usize::MAX).unwrap() {
        assert_eq!(output.batch.schema().len(), 3);
        assert_eq!(output.batch.schema()[2].1, DataType::Text);
        assert_eq!(output.batch.value(1, 0).unwrap(), Value::Null);
        assert_eq!(output.batch.value(2, 0).unwrap(), Value::Null);
        count += output.batch.len();
    }

    // Assert
    assert_eq!(count, 2);
    let empty = batch(&controls, DataType::Boolean, vec![]);
    let mut empty_join = HashJoin::new(
        &controls,
        &empty,
        &right,
        (0, 0, NumericComparisonDomain::Exact, false),
        false,
        1,
        |_| Ok(()),
    )
    .unwrap();
    assert!(empty_join.next_batch(usize::MAX).unwrap().is_none());
}

#[test]
fn should_admit_hash_chain_before_demanding_any_build_lane() {
    // Arrange
    let controls = controls();
    let left = batch(&controls, DataType::BigInt, vec![Value::Int64(1)]);
    let right = batch(&controls, DataType::BigInt, vec![Value::Int64(1); 1024]);
    let occupied = controls
        .reserve_query_memory(
            controls.query_memory_budget_bytes - controls.current_query_memory_bytes(),
        )
        .unwrap();
    let called = std::cell::Cell::new(false);

    // Act
    let result = HashJoin::new(
        &controls,
        &left,
        &right,
        (0, 0, NumericComparisonDomain::Exact, false),
        false,
        2,
        |_| {
            called.set(true);
            Ok(())
        },
    );

    // Assert
    assert!(matches!(
        result.map_err(cassie_runtime::CassieError::from),
        Err(cassie_runtime::CassieError::ResourceLimit(_))
    ));
    assert!(!called.get());
    drop(occupied);
}

#[test]
fn should_release_native_hash_state_when_build_is_canceled() {
    // Arrange
    let limits = crate::config::CassieRuntimeLimits::default();
    let cancellation = cassie_runtime::controls::QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &limits,
        std::time::Instant::now(),
        cancellation.clone(),
    );
    let left = batch(&controls, DataType::BigInt, vec![Value::Int64(1)]);
    let right = batch(&controls, DataType::BigInt, vec![Value::Int64(1); 16]);
    let before = controls.current_query_memory_bytes();

    // Act
    let result = HashJoin::new(
        &controls,
        &left,
        &right,
        (0, 0, NumericComparisonDomain::Exact, false),
        false,
        2,
        |lane| {
            if lane == 1 {
                cancellation.cancel();
            }
            Ok(())
        },
    );

    // Assert
    assert!(matches!(
        result.map_err(cassie_runtime::CassieError::from),
        Err(cassie_runtime::CassieError::QueryCanceled)
    ));
    assert_eq!(controls.current_query_memory_bytes(), before);
}

#[test]
fn should_release_match_maps_when_hot_key_expansion_is_canceled() {
    // Arrange
    let limits = crate::config::CassieRuntimeLimits::default();
    let cancellation = cassie_runtime::controls::QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &limits,
        std::time::Instant::now(),
        cancellation.clone(),
    );
    let left = batch(&controls, DataType::BigInt, vec![Value::Int64(1)]);
    let right = batch(&controls, DataType::BigInt, vec![Value::Int64(1); 1024]);
    let mut join = HashJoin::new(
        &controls,
        &left,
        &right,
        (0, 0, NumericComparisonDomain::Exact, false),
        false,
        64,
        |_| Ok(()),
    )
    .unwrap();
    let before = controls.current_query_memory_bytes();
    let ticks = std::cell::Cell::new(0);

    // Act
    let result = join.next_batch_with_probe(usize::MAX, || {
        ticks.set(ticks.get() + 1);
        if ticks.get() == 3 {
            cancellation.cancel();
        }
    });

    // Assert
    assert!(matches!(
        result.map_err(cassie_runtime::CassieError::from),
        Err(cassie_runtime::CassieError::QueryCanceled)
    ));
    assert_eq!(ticks.get(), 3);
    assert_eq!(controls.current_query_memory_bytes(), before);
    drop(join);
    drop(left);
    drop(right);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

fn controls() -> QueryExecutionControls {
    QueryExecutionControls::from_limits(
        &crate::config::CassieRuntimeLimits::default(),
        std::time::Instant::now(),
    )
}

fn batch(controls: &QueryExecutionControls, data_type: DataType, values: Vec<Value>) -> TypedBatch {
    let domain = values.len();
    TypedBatch::from_columns(
        controls,
        &[("key".into(), data_type)],
        &[values],
        domain,
        None,
    )
    .unwrap()
}

use crate::executor::typed_batch::tests::families as payload_fixture;

#[test]
fn should_keep_every_typed_payload_family_alive_after_join_inputs_drop() {
    // Arrange
    let controls = controls();
    let families = payload_fixture::logical_families();
    let mut schema = vec![("key".into(), DataType::BigInt)];
    schema.extend(
        families
            .iter()
            .enumerate()
            .map(|(index, (data_type, _))| (format!("payload_{index}").into(), data_type.clone())),
    );
    let mut values = vec![vec![Value::Int64(1); 3]];
    values.extend(families.iter().map(|(_, values)| values.clone()));
    let left = TypedBatch::from_columns(&controls, &schema, &values, 3, None).unwrap();
    let right = batch(&controls, DataType::BigInt, vec![Value::Int64(1)]);
    let mut join = HashJoin::new(
        &controls,
        &left,
        &right,
        (0, 0, NumericComparisonDomain::Exact, false),
        false,
        3,
        |_| Ok(()),
    )
    .unwrap();

    // Act
    let output = join.next_batch(usize::MAX).unwrap().unwrap();
    drop(join);
    drop(left);
    drop(right);

    // Assert
    assert!(controls.current_query_memory_bytes() > 0);
    for (index, (data_type, expected)) in families.iter().enumerate() {
        assert_eq!(&output.batch.schema()[index + 1].1, data_type);
        for (lane, expected) in expected.iter().enumerate() {
            let actual = output.batch.value(index + 1, lane).unwrap();
            match (&actual, expected) {
                (Value::Float64(actual), Value::Float64(expected)) => {
                    assert_eq!(actual.to_bits(), expected.to_bits());
                }
                _ => assert_eq!(&actual, expected),
            }
        }
    }
    drop(output);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[path = "numeric_probe_tests.rs"]
mod numeric_probe_tests;

#[path = "probe_keys_tests.rs"]
mod probe_keys_tests;

#[path = "composed_tests.rs"]
mod composed_tests;

fn key_batch(
    controls: &QueryExecutionControls,
    data_type: DataType,
    keys: Vec<Value>,
) -> TypedBatch {
    let rows = keys.len();
    TypedBatch::from_columns(controls, &[("key".into(), data_type)], &[keys], rows, None)
        .expect("key batch")
}

fn matched_lanes(build: &HashJoinBuild<'_>, left: &TypedBatch) -> Vec<(usize, Option<usize>)> {
    let mut probe = build.probe_batch(left, 0, false, 64).expect("probe");
    let mut pairs = Vec::new();
    while let Some(batch) = probe.next_batch(usize::MAX).expect("match batch") {
        pairs.extend(batch.left.iter().copied().zip(batch.right.iter().copied()));
    }
    pairs
}

/// Refs #1864
#[test]
fn should_build_duplicate_chains_directly_from_selected_integer_keys() {
    // Arrange
    let controls = controls();
    let keys = batch(
        &controls,
        DataType::BigInt,
        vec![Value::Int64(7), Value::Null, Value::Int64(2)],
    );
    let gathered = keys.columns.get()[0]
        .gather(&controls, &[2, 0, 1])
        .expect("gathered keys");
    let right = TypedBatch::from_views(
        &controls,
        keys.schema(),
        &[gathered],
        3,
        Some(&[1, 2, 0, 1]),
    )
    .expect("selected keys");
    let left = batch(
        &controls,
        DataType::BigInt,
        vec![Value::Int64(7), Value::Int64(2)],
    );
    let before = controls.current_query_memory_bytes();
    let probes = std::cell::Cell::new(0);
    super::BUILD_CELLS.with(std::cell::Cell::take);

    // Act
    let build = HashJoinBuild::new(
        &controls,
        &right,
        0,
        NumericComparisonDomain::Exact,
        false,
        |lane| {
            assert_eq!(lane, probes.get());
            probes.set(lane + 1);
            Ok(())
        },
    )
    .expect("integer build");
    let pairs = matched_lanes(&build, &left);
    let build_rows = build.build_rows();
    drop(build);

    // Assert
    assert_eq!(pairs, [(0, Some(0)), (0, Some(3)), (1, Some(2))]);
    assert_eq!(build_rows, 3);
    assert_eq!(probes.get(), 4);
    assert_eq!(controls.current_query_memory_bytes(), before);
    assert_eq!(super::BUILD_CELLS.with(std::cell::Cell::take), 0);
}

#[test]
fn should_match_integer_build_keys_exactly_for_every_numeric_probe() {
    // Arrange
    let limits = crate::config::CassieRuntimeLimits::default();
    let controls = QueryExecutionControls::from_limits(&limits, std::time::Instant::now());
    let right = key_batch(
        &controls,
        DataType::BigInt,
        vec![
            Value::Int64(3),
            Value::Null,
            Value::Int64(3),
            Value::Int64(7),
        ],
    );
    let integers = key_batch(
        &controls,
        DataType::Int,
        vec![
            Value::Int64(3),
            Value::Null,
            Value::Int64(8),
            Value::Int64(7),
        ],
    );
    let floats = key_batch(
        &controls,
        DataType::Float,
        vec![
            Value::Float64(3.0),
            Value::Float64(3.5),
            Value::Float64(7.0),
        ],
    );
    let build = HashJoinBuild::new(
        &controls,
        &right,
        0,
        NumericComparisonDomain::Exact,
        false,
        |_| Ok(()),
    )
    .expect("integer build");

    // Act
    let from_integers = matched_lanes(&build, &integers);
    let from_floats = matched_lanes(&build, &floats);

    // Assert
    assert_eq!(build.build_rows(), 3);
    assert_eq!(from_integers, [(0, Some(0)), (0, Some(2)), (3, Some(3))]);
    assert_eq!(from_floats, [(0, Some(0)), (0, Some(2)), (2, Some(3))]);
}

#[test]
fn should_share_checked_match_positions_within_each_input_domain() {
    // Arrange
    let controls = controls();
    let schema = [
        ("key".into(), DataType::BigInt),
        ("payload".into(), DataType::BigInt),
    ];
    let left = TypedBatch::from_columns(
        &controls,
        &schema,
        &[
            vec![Value::Int64(1), Value::Int64(2), Value::Int64(1)],
            vec![Value::Int64(10), Value::Int64(20), Value::Int64(30)],
        ],
        3,
        Some(&[2, 0, 2, 1]),
    )
    .expect("left source");
    let right = TypedBatch::from_columns(
        &controls,
        &schema,
        &[
            vec![Value::Int64(2), Value::Int64(1), Value::Int64(1)],
            vec![Value::Int64(200), Value::Null, Value::Int64(101)],
        ],
        3,
        Some(&[2, 1, 0]),
    )
    .expect("right source");
    let mut join = HashJoin::new(
        &controls,
        &left,
        &right,
        (0, 0, NumericComparisonDomain::Exact, false),
        false,
        7,
        |_| Ok(()),
    )
    .expect("hash join");

    // Act
    let batch = join.next_batch(7).expect("probe").expect("matches").batch;
    drop(join);
    drop(left);
    drop(right);

    // Assert
    let columns = batch.columns.get();
    assert!(columns[0].shares_position_owner(&columns[1]));
    assert!(columns[2].shares_position_owner(&columns[3]));
    assert!(!columns[0].shares_position_owner(&columns[2]));
    let pairs = (0..batch.len())
        .map(|lane| (batch.value(1, lane).unwrap(), batch.value(3, lane).unwrap()))
        .collect::<Vec<_>>();
    let first = Value::Int64(101);
    assert_eq!(
        pairs,
        [
            (Value::Int64(30), first.clone()),
            (Value::Int64(30), Value::Null),
            (Value::Int64(10), first.clone()),
            (Value::Int64(10), Value::Null),
            (Value::Int64(30), first),
            (Value::Int64(30), Value::Null),
            (Value::Int64(20), Value::Int64(200)),
        ]
    );
    drop(batch);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_preserve_outer_nulls_in_a_batch_with_composed_left_columns() {
    // Arrange
    use crate::executor::typed_batch::Column;

    let controls = controls();
    let source = Column::from_values(
        &controls,
        &DataType::BigInt,
        &[Value::Int64(51), Value::Int64(72), Value::Int64(93)],
    )
    .expect("source column");
    let composed = source
        .slice(&controls, 1, 2)
        .expect("slice")
        .gather(&controls, &[1, 0])
        .expect("gather");
    let direct = Column::from_values(
        &controls,
        &DataType::BigInt,
        &[Value::Int64(3), Value::Int64(4)],
    )
    .expect("direct column");
    let left = TypedBatch::from_views(
        &controls,
        &[
            ("key".into(), DataType::BigInt),
            ("payload".into(), DataType::BigInt),
        ],
        &[composed, direct],
        2,
        None,
    )
    .expect("left source");
    let right = batch(
        &controls,
        DataType::BigInt,
        vec![Value::Int64(50), Value::Null],
    );

    // Act
    let output = super::gather_output(
        &controls,
        &left,
        &right,
        &[1, 0, 1],
        &[None, Some(0), Some(1)],
    )
    .expect("outer output");

    // Assert
    let rows = (0..output.len())
        .map(|lane| {
            (
                output.value(0, lane).unwrap(),
                output.value(1, lane).unwrap(),
                output.value(2, lane).unwrap(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            (Value::Int64(72), Value::Int64(4), Value::Null),
            (Value::Int64(93), Value::Int64(3), Value::Int64(50)),
            (Value::Int64(72), Value::Int64(4), Value::Null),
        ]
    );
}

#[test]
fn should_release_provisional_join_maps_after_a_budget_refusal() {
    // Arrange
    let source_controls = controls();
    let left = batch(
        &source_controls,
        DataType::BigInt,
        vec![Value::Int64(2), Value::Int64(3)],
    );
    let right = batch(
        &source_controls,
        DataType::BigInt,
        vec![Value::Int64(5), Value::Int64(7)],
    );
    let retained_input_bytes = source_controls.current_query_memory_bytes();
    let output = |controls: &QueryExecutionControls| {
        super::gather_output(
            controls,
            &left,
            &right,
            &[1, 0, 1],
            &[Some(1), Some(0), Some(1)],
        )
    };
    let probe = controls();
    drop(output(&probe).expect("measure admitted output"));
    let peak = probe.peak_query_memory_bytes();
    let budget = |query_memory_budget_bytes| {
        QueryExecutionControls::from_limits(
            &crate::config::CassieRuntimeLimits {
                query_memory_budget_bytes,
                ..crate::config::CassieRuntimeLimits::default()
            },
            std::time::Instant::now(),
        )
    };
    let denied = budget(peak - 1);
    let sufficient = budget(peak);

    // Act
    let refused = output(&denied);
    let admitted = output(&sufficient).expect("exact peak");

    // Assert
    assert!(matches!(
        refused.map_err(cassie_runtime::CassieError::from),
        Err(cassie_runtime::CassieError::ResourceLimit(_))
    ));
    assert_eq!(denied.current_query_memory_bytes(), 0);
    assert_eq!(
        source_controls.current_query_memory_bytes(),
        retained_input_bytes
    );
    assert_eq!(admitted.value(0, 1).unwrap(), Value::Int64(2));
    drop(admitted);
    assert_eq!(sufficient.current_query_memory_bytes(), 0);
}

/// Refs #1864
#[test]
fn should_bound_join_output_column_clocks_without_skipping_view_checks() {
    // Arrange
    let controls = controls();
    for (width, clocks) in [(3, 1), (257, 2)] {
        let schema = (0..width)
            .map(|column| (format!("c{column}").into(), DataType::BigInt))
            .collect::<Vec<_>>();
        let values = vec![vec![Value::Int64(1)]; width];
        let input = TypedBatch::from_columns(&controls, &schema, &values, 1, None).unwrap();
        let retained = controls.current_query_memory_bytes();
        crate::executor::typed_batch::row_bridge_tests::CLOCKS.set(0);

        // Act
        let output = super::gather_output(&controls, &input, &input, &[0], &[Some(0)]).unwrap();
        let observed = crate::executor::typed_batch::row_bridge_tests::CLOCKS.take();

        // Assert
        assert_eq!(output.schema().len(), width * 2);
        // Both column loops, one check per view, and the two from_views boundaries.
        assert_eq!(observed, clocks * 2 + width * 2 + 2);
        drop(output);
        assert_eq!(controls.current_query_memory_bytes(), retained);
    }
}
