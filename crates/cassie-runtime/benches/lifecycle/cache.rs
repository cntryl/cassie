//! Exercise the standalone cache's data structure without SQL execution.
use std::hint::black_box;
use std::time::Instant;

use super::{
    cache_fixture::{key, payload, settings},
    Sample, BUDGET,
};
use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_core::request::RequestMemory;
use cassie_runtime::{
    cache::{CacheBypassReason, CacheSettings, ExecutionResultCache, ExecutionResultCacheKey},
    controls::{ExecutionSettings, QueryCancellationHandle, QueryExecutionControls},
    QueryResult,
};

fn should_retain_only_the_expected_residents(kind: Policy) -> usize {
    // Arrange
    let fixture = CacheWork::new();
    let payload_bytes = fixture.result.retained_bytes();
    let cache = ExecutionResultCache::default();
    // Act
    let counts = fixture.populate(&cache, kind);
    // Assert
    assert_eq!(counts, kind.expected());
    let entries = if matches!(kind, Policy::Capacity) {
        64
    } else {
        128
    };
    assert_eq!(cache.size(), (entries, entries * fixture.serialized));
    assert_eq!(cache.retained_bytes(), fixture.pool.current_bytes());
    let (missing, present) = match kind {
        Policy::Lru => (6, 128),
        Policy::Capacity => (63, 64),
        Policy::Reclaim => (128, 0),
    };
    assert!(cache.lookup(&fixture.keys[missing]).is_none());
    let answer = cache.lookup(&fixture.keys[present]).expect("resident");
    assert!(answer.shares_storage(&fixture.result));
    let stale = cache.store(&fixture.keys[0], answer.clone(), settings(), || 2, || 1);
    assert_eq!(stale.bypass_reason(), Some(CacheBypassReason::StaleEpoch));
    let too_small = CacheSettings {
        max_bytes: fixture.serialized - 1,
        ..settings()
    };
    let oversized = cache.store(&fixture.keys[0], answer, too_small, || 1, || 1);
    assert_eq!(
        oversized.bypass_reason(),
        Some(CacheBypassReason::OversizedEntry)
    );
    retire(&cache, kind);
    assert_eq!(cache.size(), (0, 0));
    assert_eq!(cache.retained_bytes(), 0);
    assert_eq!(fixture.pool.current_bytes(), payload_bytes);
    assert!(!cache.try_reclaim());
    fixture.pool.peak_bytes()
}

#[derive(Clone, Copy)]
enum Policy {
    Lru,
    Reclaim,
    Capacity,
}

#[derive(Debug, PartialEq, Eq, Default)]
struct Counts {
    hits: u64,
    misses: u64,
    evicted: u64,
}

impl Policy {
    fn expected(self) -> Counts {
        match self {
            Self::Lru => Counts {
                hits: 128,
                misses: 1,
                evicted: 1,
            },
            Self::Capacity => Counts {
                evicted: 64,
                ..Counts::default()
            },
            Self::Reclaim => Counts::default(),
        }
    }
}

struct CacheWork {
    pool: RequestMemory,
    reader: QueryExecutionControls,
    result: QueryResult,
    serialized: usize,
    keys: Vec<ExecutionResultCacheKey>,
}

impl CacheWork {
    fn new() -> Self {
        let pool = RequestMemory::new(BUDGET);
        let owner = || {
            QueryExecutionControls::with_memory(
                ExecutionSettings {
                    query_timeout_ms: 0,
                    ..ExecutionSettings::default()
                },
                Instant::now(),
                QueryCancellationHandle::new(),
                RequestMemory::with_shared_budget(BUDGET, &pool),
            )
        };
        let result = payload(&owner());
        let serialized = serde_json::to_vec(&result).expect("result encoding").len();
        let reader = owner();
        Self {
            pool,
            result,
            reader,
            serialized,
            keys: (0..=128).map(key).collect(),
        }
    }

    fn populate(&self, cache: &ExecutionResultCache, kind: Policy) -> Counts {
        let mut counts = Counts::default();
        let config = if matches!(kind, Policy::Capacity) {
            CacheSettings {
                max_bytes: 64 * self.serialized,
                ..settings()
            }
        } else {
            settings()
        };
        for item in &self.keys[..128] {
            let stored = cache.store(item, self.result.clone(), config, || 1, || 1);
            assert_eq!(stored.bypass_reason(), None);
            counts.evicted += stored.evictions();
        }
        if matches!(kind, Policy::Lru) {
            // Keep one popular key hot while promoting six older entries.
            for index in 0..128 {
                let selected = if index % 20 == 19 { index / 20 } else { 127 };
                let view = cache
                    .lookup_with_controls(&self.keys[selected], &self.reader, true)
                    .expect("admitted");
                counts.hits += u64::from(black_box(view).is_some());
            }
            let extra = &self.keys[128];
            let lookup = cache
                .lookup_with_controls(extra, &self.reader, true)
                .expect("lookup");
            counts.misses += u64::from(lookup.is_none());
            counts.evicted += cache
                .store(extra, self.result.clone(), config, || 1, || 1)
                .evictions();
        }
        counts
    }
}

fn retire(cache: &ExecutionResultCache, kind: Policy) {
    if matches!(kind, Policy::Reclaim) {
        assert!(cache.try_reclaim());
    } else {
        cache.invalidate();
    }
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    for (name, policy) in [
        ("runtime_cache_lru", Policy::Lru),
        ("runtime_cache_capacity", Policy::Capacity),
        ("runtime_cache_reclaim", Policy::Reclaim),
    ] {
        let Some(mut sample) = Sample::enabled(runner, name, 128, OperationUnit::Batch) else {
            continue;
        };
        let peak = should_retain_only_the_expected_residents(policy);
        let expected = policy.expected();
        let work = CacheWork::new();
        let cache = ExecutionResultCache::default();
        sample.case = sample
            .case
            .parameter("standalone_hits", expected.hits.to_string())
            .parameter("standalone_misses", expected.misses.to_string())
            .parameter("evictions", expected.evicted.to_string());
        runner.measure_counted_batch_with_peak(
            sample.ready(),
            8,
            || {
                let actual = work.populate(&cache, policy);
                retire(&cache, policy);
                assert_eq!(actual, expected);
                1
            },
            || work.pool.peak_bytes(),
        );
        assert_eq!(work.pool.peak_bytes(), peak);
        assert_eq!(work.pool.current_bytes(), work.result.retained_bytes());
        assert_eq!(work.reader.current_query_memory_bytes(), 0);
        assert_eq!(cache.size(), (0, 0));
    }
}
