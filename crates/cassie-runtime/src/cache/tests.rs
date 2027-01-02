use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use cassie_core::request::accounted::retained::hash_table_bytes;
use cassie_core::request::accounted::AccountingError;
use cassie_core::request::RequestMemory;
use cassie_core::types::Value;

use crate::cache::{
    CacheBypassReason, CacheSettings, ExecutionMode, ExecutionResultCache, ExecutionResultCacheKey,
    ResultVersion,
};
use crate::result::{ResultControls, ResultRenderError};
use crate::{ColumnMeta, QueryResult};

#[derive(Debug)]
struct TestError;

impl From<AccountingError> for TestError {
    fn from(_error: AccountingError) -> Self {
        Self
    }
}

impl From<ResultRenderError> for TestError {
    fn from(_error: ResultRenderError) -> Self {
        Self
    }
}

#[derive(Debug)]
struct TestControls {
    memory: RequestMemory,
    interrupted: bool,
}

impl TestControls {
    fn new(memory: RequestMemory) -> Self {
        Self {
            memory,
            interrupted: false,
        }
    }
}

impl ResultControls for TestControls {
    type Error = TestError;

    fn check_interruption(&self) -> Result<(), Self::Error> {
        if self.interrupted {
            Err(TestError)
        } else {
            Ok(())
        }
    }

    fn check_interruption_at(&self, _lane: usize) -> Result<(), Self::Error> {
        Ok(())
    }

    fn check_canceled(&self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn request_memory(&self) -> &RequestMemory {
        &self.memory
    }

    fn temporal_session(
        &self,
    ) -> Option<Arc<cassie_core::types::extended::temporal::TemporalSession>> {
        None
    }

    fn builtin_array_element_oid(&self, _array_oid: u32) -> Option<u32> {
        None
    }
}

fn key(sql_fingerprint: u64) -> ExecutionResultCacheKey {
    ExecutionResultCacheKey {
        sql_fingerprint,
        params_hash: 0,
        schema_epoch: 1,
        version: ResultVersion::Database(1),
        user: "reader".to_owned(),
        database: Some("postgres".to_owned()),
        search_path: vec!["public".to_owned()],
        temporary_schema: None,
        settings_fingerprint: 0,
        mode: ExecutionMode::SimpleQuery,
        wire_output: false,
    }
}

fn result(controls: &TestControls, payload: &str) -> QueryResult {
    let mut builder = QueryResult::try_builder(controls).expect("builder");
    builder
        .try_push_column(&ColumnMeta::text("payload"))
        .expect("column");
    builder
        .try_push_row(&[Value::String(payload.to_owned())])
        .expect("row");
    builder.try_set_command("SELECT").expect("command");
    builder.finish().expect("result")
}

#[test]
fn should_evict_the_least_recently_used_result_key_after_a_hit() {
    // Arrange
    let controls = TestControls::new(RequestMemory::new(1_048_576));
    let cache = ExecutionResultCache::default();
    let settings = CacheSettings {
        enabled: true,
        max_entries: 2,
        max_bytes: 1_000_000,
    };
    let oldest = key(1);
    let refreshed = key(2);
    let newest = key(3);
    let first = cache.store(&oldest, result(&controls, "oldest"), settings, || 1, || 1);
    assert_eq!(first.bypass_reason(), None);
    assert_eq!(first.evictions(), 0);
    let second = cache.store(
        &refreshed,
        result(&controls, "refreshed"),
        settings,
        || 1,
        || 1,
    );
    assert_eq!(second.bypass_reason(), None);
    assert_eq!(second.evictions(), 0);

    // Act
    assert!(cache.lookup(&oldest).is_some());
    let outcome = cache.store(&newest, result(&controls, "newest"), settings, || 1, || 1);

    // Assert
    assert_eq!(outcome.bypass_reason(), None);
    assert_eq!(outcome.evictions(), 1);
    assert!(cache.lookup(&oldest).is_some());
    assert!(cache.lookup(&refreshed).is_none());
    assert!(cache.lookup(&newest).is_some());
    assert_eq!(cache.size().0, 2);
}

#[test]
fn should_preserve_eviction_order_after_repeated_most_recent_hits() {
    // Arrange
    let producer = TestControls::new(RequestMemory::new(65_536));
    let reader = TestControls::new(RequestMemory::new(65_536));
    let cache = ExecutionResultCache::default();
    let settings = CacheSettings {
        enabled: true,
        max_entries: 2,
        max_bytes: 65_536,
    };
    let older = key(1);
    let recent = ExecutionResultCacheKey {
        params_hash: 7,
        ..older.clone()
    };
    let newest = key(2);
    let store = |key, text| cache.store(key, result(&producer, text), settings, || 1, || 1);
    assert_eq!(store(&older, "older").bypass_reason(), None);
    assert_eq!(store(&recent, "recent").bypass_reason(), None);

    // Act
    let first = cache.lookup(&recent).expect("most recent hit");
    let pinned = cache
        .lookup_with_controls(&recent, &reader, true)
        .expect("view fits")
        .expect("repeated hit");
    let promoted = cache.lookup(&older).expect("older hit");
    let outcome = store(&newest, "newest");

    // Assert
    assert_eq!(outcome.bypass_reason(), None);
    assert_eq!(outcome.evictions(), 1);
    assert_eq!(cache.size().0, 2);
    let state = cache.state.lock().expect("cache state");
    assert!(state.order.iter().eq([&older, &newest]));
    drop(state);
    assert!(cache.lookup(&recent).is_none());
    assert!(cache
        .lookup(&older)
        .expect("promoted")
        .shares_storage(&promoted));
    assert!(cache.lookup(&newest).is_some());
    assert!(first.shares_storage(&pinned));
    drop((first, promoted));
    cache.invalidate();
    assert_eq!(cache.size(), (0, 0));
    assert_eq!(cache.retained_bytes(), 0);
    assert_eq!(pinned.rows(), &[vec![Value::String("recent".into())]]);
    assert_eq!(producer.memory.current_bytes(), pinned.retained_bytes());
    assert_eq!(reader.memory.current_bytes(), pinned.admission().bytes());
    drop(pinned);
    assert_eq!(producer.memory.current_bytes(), 0);
    assert_eq!(reader.memory.current_bytes(), 0);
}

#[test]
fn should_reclaim_cache_ownership_before_reacquiring_after_shared_pressure() {
    // Arrange
    let shared = RequestMemory::new(65_536);
    let producer = TestControls::new(RequestMemory::with_shared_budget(65_536, &shared));
    let requester = TestControls::new(RequestMemory::with_shared_budget(65_536, &shared));
    let cache = Arc::new(ExecutionResultCache::default());
    let key = key(1);
    let initial = cache.store(
        &key,
        result(&producer, &"owned".repeat(64)),
        CacheSettings {
            enabled: true,
            max_entries: 8,
            max_bytes: 1_000_000,
        },
        || 1,
        || 1,
    );
    assert_eq!(initial.bypass_reason(), None);
    assert_eq!(initial.evictions(), 0);
    let reclaimed = Arc::new(AtomicBool::new(false));
    let cache_for_reclaimer = Arc::clone(&cache);
    let reclaimed_by_callback = Arc::clone(&reclaimed);
    shared.install_pressure_reclaimer(move || {
        let did_reclaim = cache_for_reclaimer.try_reclaim();
        reclaimed_by_callback.store(did_reclaim, Ordering::Release);
        did_reclaim
    });
    let blocker = shared
        .reserve(shared.budget() - shared.current_bytes())
        .expect("fill shared allowance");

    // Act
    let hit = cache
        .lookup_with_controls(&key, &requester, true)
        .expect("admitted query result")
        .expect("cache hit remains valid for this lookup");

    // Assert
    assert!(reclaimed.load(Ordering::Acquire));
    assert_eq!(hit.rows(), &[vec![Value::String("owned".repeat(64))]]);
    assert_eq!(cache.size(), (0, 0));
    let state = cache.state.lock().expect("cache state");
    assert!(state.entries.is_empty());
    assert!(state.order.is_empty());
    drop(state);
    assert_eq!(cache.capacities(), (0, 0));
    drop(hit);
    drop(blocker);
    assert_eq!(shared.current_bytes(), 0);
}

#[test]
fn should_check_cancellation_before_reporting_a_cache_miss() {
    // Arrange
    let cache = ExecutionResultCache::default();
    let controls = TestControls {
        memory: RequestMemory::new(1_024),
        interrupted: true,
    };

    // Act
    let lookup = cache.lookup_with_controls(&key(1), &controls, false);

    // Assert
    assert!(lookup.is_err());
    assert_eq!(cache.size(), (0, 0));
}

#[test]
fn should_read_live_epochs_while_the_cache_lock_is_held() {
    // Arrange
    use std::sync::TryLockError;

    let controls = TestControls::new(RequestMemory::new(1_048_576));
    let cache = ExecutionResultCache::default();
    let mut stale = key(1);
    stale.version = ResultVersion::Database(1);
    let data_read_locked = AtomicBool::new(false);

    // Act
    let outcome = cache.store(
        &stale,
        result(&controls, "stale"),
        CacheSettings {
            enabled: true,
            max_entries: 8,
            max_bytes: 1_000_000,
        },
        || {
            data_read_locked.store(
                matches!(cache.state.try_lock(), Err(TryLockError::WouldBlock)),
                Ordering::Release,
            );
            2
        },
        || panic!("schema epoch is not read after a stale data epoch"),
    );

    // Assert
    assert!(data_read_locked.load(Ordering::Acquire));
    assert_eq!(
        outcome.bypass_reason(),
        Some(super::CacheBypassReason::StaleEpoch)
    );
    assert_eq!(cache.size(), (0, 0));
}

#[test]
fn should_leave_existing_cache_owners_unchanged_when_second_container_admission_fails() {
    // Arrange
    let producer = TestControls::new(RequestMemory::new(1_048_576));
    let requester = TestControls::new(RequestMemory::new(1_048_576));
    let cache = ExecutionResultCache::default();
    let shared_result = result(&producer, &"owned".repeat(128));
    let settings = CacheSettings {
        enabled: true,
        max_entries: 8,
        max_bytes: 1_000_000,
    };
    for fingerprint in 0..4 {
        let inserted = cache.store(
            &key(fingerprint),
            shared_result.clone(),
            settings,
            || 1,
            || 1,
        );
        assert_eq!(inserted.bypass_reason(), None);
        assert_eq!(inserted.evictions(), 0);
    }
    let before = (cache.size(), cache.retained_bytes());
    let producer_before = producer.memory.current_bytes();
    let candidate = shared_result
        .try_clone_for_query(&requester)
        .expect("admitted view");
    let new_key = key(1000);
    let key_heap = super::key_clone_bytes(&new_key).expect("key footprint");
    let map_bytes =
        hash_table_bytes::<(ExecutionResultCacheKey, super::Entry)>(8).expect("map footprint");
    let blocker = requester
        .memory
        .reserve(
            requester.memory.budget() - requester.memory.current_bytes() - 2 * key_heap - map_bytes,
        )
        .expect("leave the two key copies and map directory");
    let requester_before = requester.memory.current_bytes();

    // Act
    let outcome = cache.store(&new_key, candidate.clone(), settings, || 1, || 1);
    let after = (cache.size(), cache.retained_bytes());
    let requester_after = requester.memory.current_bytes();
    let producer_after = producer.memory.current_bytes();
    let capacities = cache.capacities();
    let original_keys = (0..4).all(|fingerprint| cache.lookup(&key(fingerprint)).is_some());
    cache.invalidate();
    let invalidated_state = cache.state.lock().expect("invalidated cache state");
    let invalidated_empty =
        invalidated_state.entries.is_empty() && invalidated_state.order.is_empty();
    drop(invalidated_state);
    let invalidated_capacities = cache.capacities();
    drop(candidate);
    drop(blocker);
    drop(shared_result);

    // Assert
    assert_eq!(
        outcome.bypass_reason(),
        Some(super::CacheBypassReason::MemoryBudget)
    );
    assert_eq!(after.0, before.0);
    assert_eq!(after.1, before.1);
    assert_eq!(capacities, (7, 4));
    assert!(original_keys);
    assert!(invalidated_empty);
    assert_eq!(invalidated_capacities, (0, 0));
    assert_eq!(producer_after, producer_before);
    assert_eq!(requester_after, requester_before);
    assert_eq!(requester.memory.current_bytes(), 0);
    assert_eq!(producer.memory.current_bytes(), 0);
}

const ROOMY: CacheSettings = CacheSettings {
    enabled: true,
    max_entries: 8,
    max_bytes: 1_000_000,
};

fn at(sql_fingerprint: u64, version: ResultVersion) -> ExecutionResultCacheKey {
    ExecutionResultCacheKey {
        version,
        ..key(sql_fingerprint)
    }
}

#[test]
fn should_keep_only_table_versions_when_the_database_changes() {
    // Arrange
    let controls = TestControls::new(RequestMemory::new(1_048_576));
    let cache = ExecutionResultCache::default();
    let database = at(1, ResultVersion::Database(1));
    let tables = at(2, ResultVersion::Tables(1));
    for key in [&database, &tables] {
        let stored = cache.store(key, result(&controls, "kept"), ROOMY, || 1, || 1);
        assert_eq!(stored.bypass_reason(), None);
    }
    let payload = cache.size().1 / 2;

    // Act
    cache.invalidate_database_versions();

    // Assert
    assert!(cache.lookup(&database).is_none());
    assert!(cache.lookup(&tables).is_some());
    assert_eq!(cache.size(), (1, payload));
}

#[test]
fn should_replace_a_statements_older_table_version() {
    // Arrange
    let controls = TestControls::new(RequestMemory::new(1_048_576));
    let cache = ExecutionResultCache::default();
    let older = at(1, ResultVersion::Tables(3));
    let newer = at(1, ResultVersion::Tables(4));
    let other = at(2, ResultVersion::Tables(3));
    for key in [&older, &other] {
        let stored = cache.store(key, result(&controls, "older"), ROOMY, || 9, || 1);
        assert_eq!(stored.bypass_reason(), None);
    }

    // Act
    let replaced = cache.store(&newer, result(&controls, "newer"), ROOMY, || 9, || 1);

    // Assert
    assert_eq!(replaced.bypass_reason(), None);
    assert!(cache.lookup(&older).is_none());
    assert!(cache.lookup(&newer).is_some());
    assert!(cache.lookup(&other).is_some());
    assert_eq!(cache.size().0, 2);
}

#[test]
fn should_keep_a_newer_table_version_when_an_older_reader_finishes_late() {
    // Arrange
    let controls = TestControls::new(RequestMemory::new(1_048_576));
    let cache = ExecutionResultCache::default();
    let older = at(1, ResultVersion::Tables(3));
    let newer = at(1, ResultVersion::Tables(4));
    let stored = cache.store(&newer, result(&controls, "newer"), ROOMY, || 9, || 1);
    assert_eq!(stored.bypass_reason(), None);

    // Act
    let late = cache.store(&older, result(&controls, "older"), ROOMY, || 9, || 1);

    // Assert
    assert_eq!(late.bypass_reason(), Some(CacheBypassReason::StaleEpoch));
    assert!(cache.lookup(&older).is_none());
    assert!(cache.lookup(&newer).is_some());
}
