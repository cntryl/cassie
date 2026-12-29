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

/// Refs #1875
#[test]
fn should_reclaim_a_second_capture_at_an_exact_local_limit() {
    // Arrange
    let budget = 16 * 1024;
    let runtime = Arc::new(
        RuntimeState::new(CassieRuntimeLimits {
            query_memory_budget_bytes: budget,
            shared_query_memory_budget_bytes: NonZeroUsize::new(128 * 1024),
            ..CassieRuntimeLimits::default()
        })
        .unwrap(),
    );
    let controls = runtime.query_controls(Instant::now());
    let cache = &runtime.finished_inputs;
    let version = (1, 2, 3, 4);
    drop(runtime.capture_dimension(version, &controls).unwrap());
    let mut capture = runtime.capture_dimension(version, &controls).unwrap();
    let page = TypedBatch::from_columns(
        &controls,
        &[("k".into(), DataType::Int)],
        &[vec![Value::Int64(1)]],
        1,
        None,
    )
    .unwrap();
    assert!(capture.append(&page, &controls));
    drop(page);
    let directory = cache.entries.lock().unwrap();

    // Act
    let mandatory = controls
        .reserve_query_memory(budget)
        .expect("exact local admission");
    drop(directory);
    capture.publish();

    // Assert
    assert_eq!(controls.current_query_memory_bytes(), budget);
    assert_eq!(cache.capacity.current_bytes(), 0);
    assert_eq!(controls.request_memory().budget_refusal_revision(), 0);
    drop(mandatory);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #1875
#[test]
fn should_keep_the_new_owner_of_a_reclaimed_dimension_slot() {
    // Arrange
    let runtime = Arc::new(
        RuntimeState::new(CassieRuntimeLimits {
            shared_query_memory_budget_bytes: NonZeroUsize::new(128 * 1024),
            ..CassieRuntimeLimits::default()
        })
        .unwrap(),
    );
    runtime.install_shared_cache_reclaimer(|| false);
    let producer = runtime.query_controls(Instant::now());
    let cache = &runtime.finished_inputs;
    let stale = runtime.capture_dimension((1, 2, 3, 4), &producer).unwrap();
    let pool = runtime.shared_query_memory_for_sort_test();
    drop(
        pool.reserve(pool.budget())
            .expect("retire provisional slot"),
    );
    let mut next = runtime.capture_dimension((1, 2, 3, 5), &producer).unwrap();
    let page = TypedBatch::from_columns(
        &producer,
        &[("k".into(), DataType::Int)],
        &[vec![Value::Int64(1)]],
        1,
        None,
    )
    .unwrap();
    assert!(next.append(&page, &producer));

    // Act
    stale.publish();
    drop(stale);
    next.publish();
    let view = cache
        .lookup_dimension((1, 2, 3, 5), page.schema(), &producer)
        .unwrap();

    // Assert
    assert!(view.is_some());
    assert!(cache.capacity.current_bytes() > 0);
    drop((next, view, page));
    assert!(cache.try_reclaim());
    assert_eq!(pool.current_bytes(), 0);
}

/// Refs #1875
#[test]
fn should_release_rejected_page_exposure_before_acquiring_the_next_page() {
    // Arrange
    let runtime = Arc::new(
        RuntimeState::new(CassieRuntimeLimits {
            shared_query_memory_budget_bytes: NonZeroUsize::new(128 * 1024),
            query_memory_budget_bytes: 16 * 1024,
            ..CassieRuntimeLimits::default()
        })
        .unwrap(),
    );
    let cache = &runtime.finished_inputs;
    let producer = runtime.query_controls(Instant::now());
    let consumer = runtime.query_controls(Instant::now());
    let version = (1, 2, 3, 4);
    let schema = [("k".into(), DataType::Int)];
    let mut capture = runtime.capture_dimension(version, &producer).unwrap();
    let mut bytes = 0;
    for value in [1, 2] {
        let page =
            TypedBatch::from_columns(&producer, &schema, &[vec![Value::Int64(value)]], 1, None)
                .unwrap();
        bytes = page.finished_bytes(&producer).unwrap().0;
        assert!(capture.append(&page, &producer));
    }
    capture.publish();
    let mut input = cache
        .lookup_dimension(version, &schema, &consumer)
        .unwrap()
        .unwrap();
    let pool = runtime.shared_query_memory_for_sort_test();
    let resident = cache.capacity.current_bytes();

    // Act
    let _ = input.page(0, &consumer).unwrap().unwrap();
    let exposed = consumer.current_query_memory_bytes();
    input.finish_page(0, false);
    let rejected = consumer.current_query_memory_bytes();
    let last = input
        .page(1, &consumer)
        .unwrap()
        .unwrap()
        .value(0, 0)
        .unwrap();
    input.finish_page(1, true);
    let surviving = consumer.current_query_memory_bytes();
    cache.try_reclaim();

    // Assert
    assert_eq!(exposed, bytes);
    assert_eq!(rejected, 0);
    assert_eq!(last, Value::Int64(2));
    assert!((1..bytes).contains(&surviving));
    assert_eq!(pool.current_bytes(), resident);
    drop(input);
    assert_eq!(pool.current_bytes(), 0);
    assert_eq!(consumer.current_query_memory_bytes(), 0);
}

/// Refs #1875
#[test]
fn should_hold_surviving_dimension_pages_through_concat_refusal() {
    // Arrange
    let runtime = Arc::new(
        RuntimeState::new(CassieRuntimeLimits {
            shared_query_memory_budget_bytes: NonZeroUsize::new(128 * 1024),
            query_memory_budget_bytes: 16 * 1024,
            ..CassieRuntimeLimits::default()
        })
        .unwrap(),
    );
    let producer = runtime.query_controls(Instant::now());
    let reader = runtime.query_controls(Instant::now());
    let cache = &runtime.finished_inputs;
    let version = (1, 2, 3, 4);
    let schema = [("k".into(), DataType::Int)];
    let mut capture = runtime.capture_dimension(version, &producer).unwrap();
    for value in [1, 2] {
        let page =
            TypedBatch::from_columns(&producer, &schema, &[vec![Value::Int64(value)]], 1, None)
                .unwrap();
        assert!(capture.append(&page, &producer));
    }
    capture.publish();
    let mut input = cache
        .lookup_dimension(version, &schema, &reader)
        .unwrap()
        .unwrap();
    let mut parts = Vec::new();
    for index in 0..2 {
        let page = input.page(index, &reader).unwrap().unwrap();
        parts.push(page.renamed(&reader, vec!["k".to_owned()]).unwrap());
        input.finish_page(index, true);
    }
    let memory = reader.request_memory();
    let held = memory
        .reserve(memory.budget() - memory.current_bytes())
        .unwrap();
    let resident = cache.capacity.current_bytes();

    // Act
    let refused = TypedBatch::concat_dimension(&reader, &schema, &parts);
    cache.try_reclaim();

    // Assert
    assert!(matches!(
        refused.map_err(CassieError::from),
        Err(CassieError::ResourceLimit(_))
    ));
    assert_eq!(cache.capacity.current_bytes(), resident);
    assert_eq!(reader.current_query_memory_bytes(), memory.budget());
    drop((held, parts, input));
    assert_eq!(cache.capacity.current_bytes(), 0);
    assert_eq!(reader.current_query_memory_bytes(), 0);
}

/// Refs #1875
#[test]
fn should_require_aggregate_shared_headroom_before_exposing_dimension_pages() {
    // Arrange
    let runtime = Arc::new(
        RuntimeState::new(CassieRuntimeLimits {
            shared_query_memory_budget_bytes: NonZeroUsize::new(128 * 1024),
            query_memory_budget_bytes: 16 * 1024,
            ..CassieRuntimeLimits::default()
        })
        .unwrap(),
    );
    let producer = runtime.query_controls(Instant::now());
    let reader = runtime.query_controls(Instant::now());
    let cache = &runtime.finished_inputs;
    let version = (1, 2, 3, 4);
    let schema = [("k".into(), DataType::Int)];
    let mut capture = runtime.capture_dimension(version, &producer).unwrap();
    for value in [1, 2] {
        let page =
            TypedBatch::from_columns(&producer, &schema, &[vec![Value::Int64(value)]], 1, None)
                .unwrap();
        assert!(capture.append(&page, &producer));
    }
    capture.publish();
    let pool = runtime.shared_query_memory_for_sort_test();
    let memory = reader.request_memory();
    let mandatory = memory.reserve(1024).unwrap();
    let remaining = memory.budget() - memory.current_bytes();
    let pressure = pool
        .reserve(pool.budget() - pool.current_bytes() - remaining)
        .unwrap();
    let extra = pool.reserve(1).unwrap();

    // Act
    let short = cache.lookup_dimension(version, &schema, &reader).unwrap();
    let hits = cache.metrics()["hits"].clone();
    drop(extra);
    let exact = cache.lookup_dimension(version, &schema, &reader).unwrap();

    // Assert
    assert!(short.is_none());
    assert_eq!(hits, 0);
    assert!(exact.is_some());
    assert_eq!(cache.metrics()["hits"], 1);
    assert_eq!(memory.budget_refusal_revision(), 0);
    drop((pressure, mandatory, exact));
    assert_eq!(reader.current_query_memory_bytes(), 0);
}
