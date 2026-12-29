use std::num::NonZeroUsize;
use std::time::Instant;

use super::*;
use crate::config::CassieRuntimeLimits;
use crate::runtime::RuntimeState;
use crate::types::Value;

/// Refs #2097. Pressure can remove the cache's reference while a join still
/// holds the backing. The last reader must release both charges.
#[test]
fn should_keep_an_evicted_dimension_charged_until_the_last_probe_drops() {
    // Arrange
    let budget = 64 * 1024;
    let runtime = Arc::new(
        RuntimeState::new(CassieRuntimeLimits {
            shared_query_memory_budget_bytes: NonZeroUsize::new(budget),
            ..CassieRuntimeLimits::default()
        })
        .unwrap(),
    );
    runtime.install_shared_cache_reclaimer(|| false);
    let cache = &runtime.finished_inputs;
    let producer = runtime.query_controls(Instant::now());
    let batch = TypedBatch::from_columns(
        &producer,
        &[("id".into(), DataType::Int)],
        &[vec![Value::Int64(1)]],
        1,
        None,
    )
    .unwrap();
    let key = (1, 2, 3, 4);
    drop(cache.insert(key, &batch, &producer));
    let consumer = runtime.query_controls(Instant::now());
    let view = cache
        .lookup(key, batch.schema(), &consumer)
        .unwrap()
        .unwrap();
    let bytes = cache.capacity.current_bytes();
    let pool = runtime.shared_query_memory_for_sort_test();
    drop(batch);
    drop(producer);

    // Act
    let pressure = pool.reserve(budget);
    let pinned = (cache.capacity.current_bytes(), pool.current_bytes());
    drop(view);

    // Assert
    assert!(bytes > 0);
    assert!(pressure.is_err());
    assert_eq!(pinned, (bytes, bytes));
    assert_eq!(cache.capacity.current_bytes(), 0);
    assert_eq!(pool.current_bytes(), 0);
    assert_eq!(consumer.current_query_memory_bytes(), 0);
}

/// Refs #1875. Independent readers keep one physical owner and separate
/// request exposure even when pressure removes its directory entry.
#[test]
fn should_release_a_multi_page_input_only_after_the_last_reader_drops() {
    // Arrange
    let budget = 64 * 1024;
    let runtime = Arc::new(
        RuntimeState::new(CassieRuntimeLimits {
            shared_query_memory_budget_bytes: NonZeroUsize::new(budget),
            ..CassieRuntimeLimits::default()
        })
        .unwrap(),
    );
    runtime.install_shared_cache_reclaimer(|| false);
    let cache = &runtime.finished_inputs;
    let schema = [("n".into(), DataType::Int)];
    let key = (1, 2, 3, 4);
    let producer = runtime.query_controls(Instant::now());
    cache.remember(key, &schema, &producer).unwrap();
    let mut capture = cache.begin_capture(key, &schema, &producer).unwrap();
    for value in [9, 4] {
        let page =
            TypedBatch::from_columns(&producer, &schema, &[vec![Value::Int64(value)]], 1, None)
                .unwrap();
        capture.append(&page, &producer).unwrap();
    }
    drop(capture.publish(cache));
    drop(producer);
    let pool = runtime.shared_query_memory_for_sort_test();
    let bytes = cache.capacity.current_bytes();
    let first = runtime.query_controls(Instant::now());
    let second = runtime.query_controls(Instant::now());

    // Act
    let a = cache
        .lookup_bounded(key, &schema, &first, Some(1))
        .unwrap()
        .unwrap();
    let b = cache
        .lookup_bounded(key, &schema, &second, Some(1))
        .unwrap()
        .unwrap();
    let pressure = pool.reserve(budget);
    let retired = cache.lookup_bounded(key, &schema, &first, Some(1)).unwrap();
    drop(a);
    let pinned = (pool.current_bytes(), cache.capacity.current_bytes());

    // Assert
    assert!(pressure.is_err());
    assert!(retired.is_none());
    assert_eq!(pinned, (bytes, bytes));
    assert_eq!(first.current_query_memory_bytes(), 0);
    assert_eq!(second.current_query_memory_bytes(), bytes);
    assert_eq!(b.page(1).unwrap().value(0, 0).unwrap(), Value::Int64(4));
    assert!(b.page(2).is_none());
    drop(b);
    assert_eq!(second.current_query_memory_bytes(), 0);
    assert_eq!(pool.current_bytes(), 0);
    assert_eq!(cache.capacity.current_bytes(), 0);
}

/// Refs #1875
#[test]
fn should_keep_a_newer_finished_dimension_when_an_older_reader_publishes() {
    // Arrange
    let runtime = RuntimeState::new(CassieRuntimeLimits {
        shared_query_memory_budget_bytes: NonZeroUsize::new(128 * 1024),
        ..CassieRuntimeLimits::default()
    })
    .unwrap();
    let controls = runtime.query_controls(Instant::now());
    let cache = &runtime.finished_inputs;
    let schema = [("k".into(), DataType::Int)];
    let page = TypedBatch::from_columns(&controls, &schema, &[vec![Value::Int64(1)]], 1, None)
        .expect("page");
    let newer = (1, 2, 3, 7);
    drop(cache.insert(newer, &page, &controls).expect("newer"));
    let before = cache.metrics();

    // Act
    drop(cache.insert((1, 2, 3, 6), &page, &controls));
    drop(cache.insert(newer, &page, &controls));
    let after = cache.metrics();
    let hit = cache.lookup(newer, &schema, &controls).expect("lookup");

    // Assert
    assert!(hit.is_some());
    assert_eq!(before["evictions"], after["evictions"]);
    assert_eq!(before["retained_bytes"], after["retained_bytes"]);
}

/// Refs #1875
#[test]
fn should_avoid_mandatory_refusal_telemetry_for_optional_dimension_retention() {
    // Arrange
    let runtime = RuntimeState::new(CassieRuntimeLimits {
        shared_query_memory_budget_bytes: NonZeroUsize::new(128 * 1024),
        query_memory_budget_bytes: 16 * 1024,
        ..CassieRuntimeLimits::default()
    })
    .unwrap();
    let controls = runtime.query_controls(Instant::now());
    let memory = controls.request_memory();
    let cache = &runtime.finished_inputs;
    let page = TypedBatch::from_columns(
        &controls,
        &[("k".into(), DataType::Int)],
        &[vec![Value::Int64(1)]],
        1,
        None,
    )
    .expect("page");
    let remaining = memory.budget() - memory.current_bytes();
    let _mandatory = memory.reserve(remaining).expect("fill request");
    let before = memory.budget_refusal_revision();

    // Act
    let skipped = cache.insert((1, 2, 3, 4), &page, &controls);

    // Assert
    assert!(skipped.is_none());
    assert_eq!(memory.budget_refusal_revision(), before);
    assert_eq!(cache.capacity.current_bytes(), 0);
}
