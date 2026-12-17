//! Cached point reads return exactly what the snapshot's own read returns.
use std::sync::Arc;

use bytes::Bytes;
use cassie_core::types::{DataType, FieldSchema, Schema};
use serde_json::json;

use super::{RowCache, RowCacheMetrics};
use crate::adapter::publication::{ChangeEpochs, HeapChange};
use crate::adapter::{Midge, TransactionMode};

const RELATION: u64 = 7;

fn epochs_at(publications: usize, relation: u64) -> Arc<ChangeEpochs> {
    let epochs = Arc::new(ChangeEpochs::default());
    for _ in 0..publications {
        drop(epochs.begin([HeapChange::Relation(relation)]));
    }
    epochs
}

#[test]
fn should_serve_an_entry_to_a_snapshot_at_the_same_epoch() {
    // Arrange
    let cache = RowCache::new(1 << 20);
    let epochs = epochs_at(1, RELATION);
    cache.fill(&epochs, RELATION, b"k", 1, b"row");

    // Act
    let hit = cache.lookup(&epochs, RELATION, b"k", 1);

    // Assert
    assert_eq!(hit, Some(Bytes::from_static(b"row")));
}

#[test]
fn should_refuse_an_entry_across_a_change_of_its_relation() {
    // Arrange
    let cache = RowCache::new(1 << 20);
    let epochs = epochs_at(1, RELATION);
    cache.fill(&epochs, RELATION, b"k", 1, b"old");
    drop(epochs.begin([HeapChange::Relation(RELATION)]));

    // Act
    let newer = cache.lookup(&epochs, RELATION, b"k", 2);
    let older_after_newer_fill = {
        cache.fill(&epochs, RELATION, b"k", 2, b"new");
        cache.lookup(&epochs, RELATION, b"k", 1)
    };

    // Assert
    assert_eq!(newer, None);
    assert_eq!(older_after_newer_fill, None);
}

#[test]
fn should_serve_across_changes_to_other_relations() {
    // Arrange
    let cache = RowCache::new(1 << 20);
    let epochs = epochs_at(1, RELATION);
    cache.fill(&epochs, RELATION, b"k", 1, b"row");
    drop(epochs.begin([HeapChange::Relation(RELATION + 1)]));

    // Act
    let hit = cache.lookup(&epochs, RELATION, b"k", 2);
    let after_family_change = {
        drop(epochs.begin([HeapChange::Family]));
        cache.lookup(&epochs, RELATION, b"k", 3)
    };

    // Assert
    assert_eq!(hit, Some(Bytes::from_static(b"row")));
    assert_eq!(after_family_change, None);
}

#[test]
fn should_hold_no_entry_beyond_its_budget() {
    // Arrange
    let disabled = RowCache::new(0);
    let small = RowCache::new(4 * 1024);
    let epochs = epochs_at(1, RELATION);

    // Act
    disabled.fill(&epochs, RELATION, b"k", 1, b"row");
    for index in 0..1_000_u32 {
        small.fill(&epochs, RELATION, &index.to_be_bytes(), 1, &[0; 64]);
    }

    // Assert
    assert_eq!(disabled.lookup(&epochs, RELATION, b"k", 1), None);
    assert!(small.metrics().bytes <= 4 * 1024);
    assert!(small.metrics().evictions > 0);
}

fn heap_fixture() -> (Midge, u64) {
    let midge = Midge::new_in_memory("postgres").expect("memory fixture");
    midge.ensure_families_ready().expect("families");
    let fields = vec![FieldSchema {
        name: "qty".to_owned(),
        data_type: DataType::BigInt,
        nullable: false,
    }];
    midge
        .create_collection("cached_rows", Schema { fields })
        .expect("heap");
    put(&midge, 1);
    let relation = midge.row_schema("cached_rows").expect("schema").relation_id;
    (midge, relation)
}

fn put(midge: &Midge, qty: i64) {
    midge
        .put_document("cached_rows", Some("row".to_owned()), json!({"qty": qty}))
        .expect("row");
}

fn read(midge: &Midge, relation: u64) -> Option<Bytes> {
    let family = midge.database_family("postgres").expect("family").id();
    let tx = midge
        .begin_adapter_tx(family, TransactionMode::ReadOnly)
        .expect("snapshot");
    let key = Midge::row_key(relation, "row");
    midge.cached_row_get(&tx, relation, &key).expect("read")
}

fn native(midge: &Midge, relation: u64) -> Option<Bytes> {
    let family = midge.database_family("postgres").expect("family").id();
    let tx = midge
        .begin_adapter_tx(family, TransactionMode::ReadOnly)
        .expect("snapshot");
    tx.get(&Midge::row_key(relation, "row")).expect("read")
}

#[test]
fn should_serve_a_repeated_point_read_from_the_cache() {
    // Arrange
    let (midge, relation) = heap_fixture();
    let first = read(&midge, relation);

    // Act
    let second = read(&midge, relation);

    // Assert
    assert_eq!(second, first);
    assert_eq!(second, native(&midge, relation));
    let RowCacheMetrics { hits, fills, .. } = midge.row_cache_metrics();
    assert_eq!((hits, fills), (1, 1));
}

#[test]
fn should_read_a_rewritten_row_through_a_new_snapshot() {
    // Arrange
    let (midge, relation) = heap_fixture();
    let before = read(&midge, relation);
    put(&midge, 2);

    // Act
    let after = read(&midge, relation);

    // Assert
    assert_ne!(after, before);
    assert_eq!(after, native(&midge, relation));
}
