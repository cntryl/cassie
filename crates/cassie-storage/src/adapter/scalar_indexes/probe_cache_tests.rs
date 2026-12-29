//! A cached index probe visits exactly what a native scan of the same
//! snapshot visits, under the same controls.

use std::collections::BTreeMap;

use cassie_core::types::{DataType, FieldSchema, Schema};
use serde_json::json;

use super::super::codec::encode_covering_fields;
use super::super::{CassieError, IndexMeta, Midge, ScalarIndexScanRequest};
use crate::adapter::request_test_support::TestRequest;
use crate::adapter::{key_encoding, RowCacheMetrics, StorageFamily, TransactionMode};
use crate::catalog::IndexKind;
use cassie_runtime::controls::scan_control::query_scan_control_test_guard;
use cassie_runtime::controls::scan_control::set_query_scan_cancellation_after_entries;

fn fixture() -> (Midge, IndexMeta) {
    let midge = Midge::new_in_memory("postgres").expect("memory fixture");
    let collection = "probe_hits";
    midge
        .create_collection(
            collection,
            Schema {
                fields: vec![FieldSchema {
                    name: "n".into(),
                    data_type: DataType::Int,
                    nullable: false,
                }],
            },
        )
        .expect("collection");
    midge
        .put_index(&IndexMeta {
            definition_semantics_version: 0,
            collection: midge.canonical_collection_name(collection),
            name: "probe_by_n".into(),
            field: "n".into(),
            fields: vec!["n".into()],
            expressions: Vec::new(),
            include_fields: Vec::new(),
            predicate: None,
            kind: IndexKind::Scalar,
            unique: false,
            options: BTreeMap::new(),
        })
        .expect("scalar index");
    let index = midge
        .get_index(collection, "probe_by_n")
        .expect("metadata")
        .expect("stored index");
    put_entry(&midge, &index, "a");
    (midge, index)
}

fn entry_key(index: &IndexMeta, id: &str) -> Vec<u8> {
    key_encoding::scalar_index_entry_key(
        index.relation_id().expect("relation ID"),
        index.storage_id().expect("index ID"),
        &[json!(7)],
        id,
    )
    .expect("key")
}

fn put_entry(midge: &Midge, index: &IndexMeta, id: &str) {
    let record = encode_covering_fields(&BTreeMap::from([("n".into(), json!(7))]));
    midge
        .raw_put(StorageFamily::Data, &entry_key(index, id), &record)
        .expect("store hit");
}

fn probe(
    midge: &Midge,
    index: &IndexMeta,
    request: &TestRequest,
) -> Result<Vec<String>, CassieError> {
    probe_until(midge, index, request, usize::MAX)
}

fn probe_until(
    midge: &Midge,
    index: &IndexMeta,
    request: &TestRequest,
    stop_after: usize,
) -> Result<Vec<String>, CassieError> {
    let prepared = midge.prepare_scalar_index_scan(index)?;
    let mut ids = Vec::new();
    midge.visit_prepared_scalar_index_ids(
        &prepared,
        &ScalarIndexScanRequest {
            equality_prefix: vec![json!(7)],
            ..ScalarIndexScanRequest::default()
        },
        &request.context(),
        |id| {
            ids.push(id);
            Ok::<_, CassieError>(ids.len() < stop_after)
        },
    )?;
    Ok(ids)
}

#[test]
fn should_serve_a_repeated_index_probe_from_the_cache() {
    // Arrange
    let (midge, index) = fixture();
    put_entry(&midge, &index, "b");
    let request = TestRequest::default();
    let first = probe(&midge, &index, &request).expect("first probe");

    // Act
    let second = probe(&midge, &index, &request).expect("second probe");

    // Assert
    assert_eq!(first, ["a", "b"]);
    assert_eq!(second, first);
    let RowCacheMetrics { hits, fills, .. } = midge.index_probe_cache_metrics();
    assert_eq!((hits, fills), (1, 1));
}

#[test]
fn should_read_an_index_entry_written_after_a_cached_probe() {
    // Arrange
    let (midge, index) = fixture();
    let request = TestRequest::default();
    let before = probe(&midge, &index, &request).expect("first probe");
    probe(&midge, &index, &request).expect("cached probe");
    put_entry(&midge, &index, "b");

    // Act
    let after = probe(&midge, &index, &request).expect("probe after write");

    // Assert
    assert_eq!(before, ["a"]);
    assert_eq!(after, ["a", "b"]);
}

#[test]
fn should_read_an_empty_probe_after_its_index_range_is_deleted() {
    // Arrange
    let (midge, index) = fixture();
    let request = TestRequest::default();
    probe(&midge, &index, &request).expect("first probe");
    probe(&midge, &index, &request).expect("cached probe");
    let start = key_encoding::scalar_index_data_prefix(
        index.relation_id().expect("relation ID"),
        index.storage_id().expect("index ID"),
    );
    let mut end = start.clone();
    end.push(0xff);
    let mut tx = midge
        .begin_raw_family_adapter_tx(StorageFamily::Data, TransactionMode::ReadWrite)
        .expect("writer");
    tx.delete_range(start, end).expect("range delete");
    tx.commit(midge.write_options_buffered()).expect("commit");

    // Act
    let after = probe(&midge, &index, &request).expect("probe after delete");

    // Assert
    assert_eq!(after, Vec::<String>::new());
}

#[test]
fn should_charge_a_replayed_entry_as_a_scanned_entry() {
    // Arrange
    let (midge, index) = fixture();
    probe(&midge, &index, &TestRequest::default()).expect("fill probe");
    let short = TestRequest::with_budget(1);

    // Act
    let refused = probe(&midge, &index, &short);

    // Assert
    assert!(matches!(refused, Err(CassieError::ResourceLimit(_))));
    assert_eq!(midge.index_probe_cache_metrics().hits, 1);
    assert_eq!(short.current_query_memory_bytes(), 0);
}

#[test]
fn should_record_no_probe_its_visitor_stopped() {
    // Arrange
    let (midge, index) = fixture();
    put_entry(&midge, &index, "b");
    let request = TestRequest::default();

    // Act
    let stopped = probe_until(&midge, &index, &request, 1).expect("stopped probe");

    // Assert
    assert_eq!(stopped, ["a"]);
    assert_eq!(midge.index_probe_cache_metrics().fills, 0);
}

#[test]
fn should_cancel_a_replayed_probe_like_a_scanned_probe() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let (midge, index) = fixture();
    put_entry(&midge, &index, "b");
    probe(&midge, &index, &TestRequest::default()).expect("fill probe");
    let request = TestRequest::default();
    set_query_scan_cancellation_after_entries(Some(1));

    // Act
    let canceled = probe(&midge, &index, &request);
    set_query_scan_cancellation_after_entries(None);

    // Assert
    assert!(matches!(canceled, Err(CassieError::QueryCanceled)));
    assert_eq!(midge.index_probe_cache_metrics().hits, 1);
    assert_eq!(request.current_query_memory_bytes(), 0);
}

#[path = "count_tests.rs"]
mod count_tests;

/// Refs #1864
#[test]
fn should_distinguish_signed_integer_probe_keys_from_other_seek_shapes() {
    // Arrange
    use super::ProbeKey;
    let values = [i64::MIN, -1, 0, 1, i64::MAX];
    let request = |value| ScalarIndexScanRequest {
        equality_prefix: vec![json!(value)],
        ..ScalarIndexScanRequest::default()
    };

    // Act
    let keys = values.map(|value| ProbeKey::new(1, 2, &request(value)).unwrap().key);
    let mut count = ProbeKey::new(1, 2, &request(0)).unwrap();
    count.use_count(true);
    let pair = ProbeKey::new(
        1,
        2,
        &ScalarIndexScanRequest {
            equality_prefix: vec![json!(0), json!(1)],
            ..ScalarIndexScanRequest::default()
        },
    )
    .unwrap();
    let reversed = ProbeKey::new(
        1,
        2,
        &ScalarIndexScanRequest {
            reverse: true,
            ..request(0)
        },
    )
    .unwrap();

    // Assert
    assert!(keys.windows(2).all(|pair| pair[0] < pair[1]));
    assert_ne!(keys[2], count.key);
    assert_ne!(keys[2], pair.key);
    assert_ne!(keys[2], reversed.key);
    assert_eq!(keys[2].len(), 39);
}

/// Refs #1864
#[test]
fn should_match_the_complete_generic_probe_frame_for_signed_integer_seeks() {
    // Arrange
    let values = [i64::MIN, -123_456_789, -1, 0, 1, i64::MAX];
    let relation = 123;
    let index = 777;

    // Act
    let frames = values.map(|value| super::integer_key(relation, index, value));

    // Assert
    for (value, key) in values.into_iter().zip(frames) {
        let request = ScalarIndexScanRequest {
            equality_prefix: vec![json!(value)],
            ..ScalarIndexScanRequest::default()
        };
        let generic = super::ProbeKey::new(relation, index, &request).unwrap();
        assert_eq!(key.as_slice(), generic.key);
        let mut encoder = cntryl_lexkey::Encoder::with_capacity(8);
        encoder.encode_i64_into(value);
        assert_eq!(&key[26..34], encoder.as_slice());
    }
}

/// Refs #1864
#[test]
fn should_share_the_same_ordered_payload_between_borrowed_and_owned_id_visits() {
    // Arrange
    let (midge, index) = fixture();
    put_entry(&midge, &index, "b");
    let request = TestRequest::default();
    let prepared = midge.prepare_scalar_index_scan(&index).unwrap();
    let borrowed = || {
        let mut ids = Vec::new();
        midge
            .visit_prepared_scalar_integer_ids(&prepared, 7, &request.context(), |id| {
                ids.push(id.to_owned());
                Ok::<_, CassieError>(true)
            })
            .unwrap();
        ids
    };

    // Act
    let first = borrowed();
    let second = probe(&midge, &index, &request).unwrap();
    let third = borrowed();
    let metrics = midge.index_probe_cache_metrics();
    put_entry(&midge, &index, "c");
    let changed = borrowed();
    midge.configure_row_cache_budget(0);
    let uncached = borrowed();

    // Assert
    assert_eq!(first, ["a", "b"]);
    assert_eq!(second, first);
    assert_eq!(third, first);
    assert_eq!((metrics.fills, metrics.hits), (1, 2));
    assert_eq!(changed, ["a", "b", "c"]);
    assert_eq!(uncached, changed);
    assert_eq!(request.current_query_memory_bytes(), 0);
}

/// Refs #1864
#[test]
fn should_resolve_borrowed_integer_probes_on_each_readers_snapshot() {
    // Arrange
    use crate::adapter::{NativeStatementReadScope, NativeStatementSnapshot};
    use std::sync::Arc;

    let (midge, index) = fixture();
    let midge = Arc::new(midge);
    let controls = TestRequest::default();
    let prepared = midge.prepare_scalar_index_scan(&index).unwrap();
    let old =
        NativeStatementSnapshot::capture(&midge, "postgres", &controls.context(), false).unwrap();
    let read = || {
        let mut ids = Vec::new();
        midge
            .visit_prepared_scalar_integer_ids(&prepared, 7, &controls.context(), |id| {
                ids.push(id.to_owned());
                Ok::<_, CassieError>(true)
            })
            .unwrap();
        ids
    };
    assert_eq!(read(), ["a"]);
    put_entry(&midge, &index, "b");
    let fresh =
        NativeStatementSnapshot::capture(&midge, "postgres", &controls.context(), false).unwrap();

    // Act
    let current = read();
    let historical = {
        let _scope = NativeStatementReadScope::enter(Some(&old), None);
        read()
    };
    let repeated = {
        let _scope = NativeStatementReadScope::enter(Some(&fresh), None);
        read()
    };

    // Assert
    assert_eq!(current, ["a", "b"]);
    assert_eq!(historical, ["a"]);
    assert_eq!(repeated, current);
    drop((old, fresh));
    assert_eq!(controls.current_query_memory_bytes(), 0);
}
