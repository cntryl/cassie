//! Probe counters include misses and NULLs, but not continuation of a fanout.
use super::{batch, controls, HashJoin, HashJoinBuild, NumericComparisonDomain, TypedBatch};
use crate::executor::typed_batch::join::ProbeCursor;
use crate::executor::typed_batch::Column;
use crate::types::lanes::{LaneValidity, RawLanes};
use crate::types::{DataType, Value};
use std::sync::{Arc, LazyLock, Mutex};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::Layer;

#[derive(Clone, Default)]
struct Counts(Arc<Mutex<Vec<(u64, u64)>>>);

#[derive(Default)]
struct Fields {
    probe: bool,
    direct: Option<u64>,
    cell: Option<u64>,
}

impl Visit for Fields {
    fn record_debug(&mut self, _: &Field, _: &dyn std::fmt::Debug) {}

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "event" {
            self.probe = value == "typed_join_probe_keys";
        }
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        match field.name() {
            "direct_integer_heads" => self.direct = Some(value),
            "cell_heads" => self.cell = Some(value),
            _ => {}
        }
    }
}

impl<S: Subscriber> Layer<S> for Counts {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        if event.metadata().target() != "cassie::typed_profile" {
            return;
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        if fields.probe {
            self.0
                .lock()
                .unwrap()
                .push((fields.direct.unwrap(), fields.cell.unwrap()));
        }
    }
}

fn observe<T>(run: impl FnOnce() -> T) -> (T, Vec<(u64, u64)>) {
    // As in scan/typed/profile_tests.rs, avoid sharing a single dispatcher's
    // callsite interest with a concurrently running test.
    static SECOND: LazyLock<tracing::Dispatch> =
        LazyLock::new(|| tracing::Dispatch::new(tracing_subscriber::registry()));
    LazyLock::force(&SECOND);
    let counts = Counts::default();
    let subscriber = tracing_subscriber::registry().with(counts.clone());
    let result = tracing::subscriber::with_default(subscriber, run);
    let recorded = std::mem::take(&mut *counts.0.lock().unwrap());
    (result, recorded)
}

/// Refs #1864
#[test]
fn should_probe_selected_integer_lanes_once_across_fanout_resumption() {
    // Arrange
    let controls = controls();
    // The invalid lane deliberately holds a key in the build.
    let keys = Column::from_lanes(
        &controls,
        &DataType::BigInt,
        RawLanes::I64 {
            values: vec![99, 7, 7, -9, 0],
            validity: LaneValidity::Flags(vec![true, false, true, true, true]),
        },
    )
    .unwrap();
    let schema = [("key".into(), DataType::BigInt)];
    let direct = TypedBatch::from_views(
        &controls,
        &schema,
        std::slice::from_ref(&keys),
        5,
        Some(&[2, 1, 2, 4, 3]),
    )
    .unwrap();
    let gathered = keys.gather(&controls, &[1, 4, 3, 2]).unwrap();
    let gathered =
        TypedBatch::from_views(&controls, &schema, &[gathered], 4, Some(&[3, 0, 3, 1, 2])).unwrap();
    let right = batch(
        &controls,
        DataType::BigInt,
        vec![Value::Int64(7), Value::Int64(0), Value::Int64(7)],
    );
    let build = HashJoinBuild::new(
        &controls,
        &right,
        0,
        NumericComparisonDomain::Exact,
        false,
        |_| Ok(()),
    )
    .unwrap();
    let before = controls.current_query_memory_bytes();

    // Act
    let observations = [&direct, &gathered].map(|left| {
        observe(|| {
            let mut cursor = ProbeCursor::default();
            let mut pairs = Vec::new();
            loop {
                let mut probe = build.probe_batch(left, 0, true, 4).unwrap();
                let Some(output) = probe.pull(&mut cursor, 1).unwrap() else {
                    break;
                };
                pairs.push((
                    output.left[0],
                    output.right[0],
                    output.batch.value(0, 0).unwrap(),
                ));
            }
            pairs
        })
    });

    // Assert
    for (pairs, counts) in observations {
        assert_eq!(
            pairs,
            [
                (0, Some(0), Value::Int64(7)),
                (0, Some(2), Value::Int64(7)),
                (1, None, Value::Null),
                (2, Some(0), Value::Int64(7)),
                (2, Some(2), Value::Int64(7)),
                (3, Some(1), Value::Int64(0)),
                (4, None, Value::Int64(-9)),
            ]
        );
        assert_eq!(
            counts,
            [(1, 0), (0, 0), (1, 0), (1, 0), (0, 0), (1, 0), (1, 0)]
        );
    }
    assert_eq!(controls.current_query_memory_bytes(), before);
}

/// Refs #1864
#[test]
fn should_release_direct_probe_scratch_given_refusal_or_cancellation() {
    // Arrange
    use cassie_runtime::controls::{QueryCancellationHandle, QueryExecutionControls};
    use cassie_runtime::CassieError;
    use std::cell::Cell;

    let cancel = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &crate::config::CassieRuntimeLimits::default(),
        std::time::Instant::now(),
        cancel.clone(),
    );
    let left = batch(
        &controls,
        DataType::BigInt,
        vec![Value::Int64(7), Value::Null],
    );
    let right = batch(&controls, DataType::BigInt, vec![Value::Int64(7); 3]);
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
    let before = controls.current_query_memory_bytes();
    let occupied = controls
        .reserve_query_memory(controls.query_memory_budget_bytes - before)
        .unwrap();
    let ticks = Cell::new(0);

    // Act
    let (results, counts) = observe(|| {
        let denied = join.next_batch(3).map_err(CassieError::from);
        drop(occupied);
        let interrupted = join
            .next_batch_with_probe(3, || {
                ticks.set(ticks.get() + 1);
                if ticks.get() == 2 {
                    cancel.cancel();
                }
            })
            .map_err(CassieError::from);
        (denied, interrupted)
    });

    // Assert
    assert!(matches!(results.0, Err(CassieError::ResourceLimit(_))));
    assert!(matches!(results.1, Err(CassieError::QueryCanceled)));
    assert_eq!(ticks.get(), 2);
    assert_eq!(counts, []);
    assert_eq!(controls.current_query_memory_bytes(), before);
    drop(join);
    drop(left);
    drop(right);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #1864
#[test]
fn should_count_integer_probes_given_an_empty_match_batch() {
    // Arrange
    let controls = controls();
    let keys = Column::from_distinct_values(
        &controls,
        &DataType::Int,
        &[Value::Int64(3), Value::Null, Value::Int64(8)],
    )
    .unwrap();
    let left = TypedBatch::from_views(
        &controls,
        &[("key".into(), DataType::Int)],
        &[keys],
        3,
        None,
    )
    .unwrap();
    let right = batch(&controls, DataType::BigInt, vec![Value::Int64(0)]);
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
    let before = controls.current_query_memory_bytes();

    // Act
    let (matched, counts) = observe(|| {
        assert!(join.next_batch(0).unwrap().is_none());
        join.next_batch(3).unwrap()
    });

    // Assert
    assert!(matched.is_none());
    assert_eq!(counts, [(3, 0)]);
    assert_eq!(controls.current_query_memory_bytes(), before);
}

/// Refs #1864
#[test]
fn should_use_cell_probes_given_nullable_dictionaries_or_semantic_keys() {
    // Arrange
    let controls = controls();
    let keys = Column::from_distinct_values(
        &controls,
        &DataType::BigInt,
        &[Value::Int64(7), Value::Null, Value::Int64(0)],
    )
    .unwrap();
    let dictionary = keys
        .dictionary(&controls, &[0, 0, 1], &[true, false, true])
        .unwrap();
    let schema = [("key".into(), DataType::BigInt)];
    let coded = TypedBatch::from_views(&controls, &schema, &[dictionary], 3, None).unwrap();
    let direct = TypedBatch::from_views(&controls, &schema, &[keys], 3, None).unwrap();
    let right = batch(
        &controls,
        DataType::BigInt,
        vec![Value::Int64(7), Value::Null],
    );
    let floats = batch(
        &controls,
        DataType::Float,
        vec![Value::Float64(7.0), Value::Float64(7.5), Value::Null],
    );

    // Act
    let observations = [
        (&coded, NumericComparisonDomain::Exact, false),
        (&direct, NumericComparisonDomain::Exact, true),
        (&direct, NumericComparisonDomain::Float8, false),
        (&floats, NumericComparisonDomain::Exact, false),
    ]
    .map(|(left, domain, nulls_equal)| {
        observe(|| {
            let mut join = HashJoin::new(
                &controls,
                left,
                &right,
                (0, 0, domain, nulls_equal),
                false,
                3,
                |_| Ok(()),
            )
            .unwrap();
            let output = join.next_batch(3).unwrap().unwrap();
            (output.left, output.right)
        })
    });

    // Assert
    for (index, ((left, right), counts)) in observations.into_iter().enumerate() {
        assert_eq!(counts, [(0, 3)]);
        if index == 1 {
            assert_eq!(left, [0, 1]);
            assert_eq!(right, [Some(0), Some(1)]);
        } else {
            assert_eq!(left, [0]);
            assert_eq!(right, [Some(0)]);
        }
    }
}
