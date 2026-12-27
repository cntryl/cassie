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
