//! Compare row ID projection with the ordinary scalar index document visitor.

use std::collections::BTreeMap;

use cassie_core::types::{DataType, FieldSchema, Schema};
use serde_json::json;

use super::super::codec::encode_covering_fields;
use super::{
    key_encoding, scalar_index_hit_variable_bytes, CassieError, IndexMeta, Midge,
    ScalarIndexScanRequest,
};
use crate::adapter::request_test_support::TestRequest;
use crate::adapter::StorageFamily;
use crate::catalog::IndexKind;
use cassie_runtime::controls::scan_control::query_scan_control_test_guard;
use cassie_runtime::controls::scan_control::set_query_scan_cancellation_after_entries;

fn fixture() -> (Midge, IndexMeta) {
    let midge = Midge::new_in_memory("postgres").expect("memory fixture");
    let collection = "join_hits";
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
            name: "hits_by_n".into(),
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
        .get_index(collection, "hits_by_n")
        .expect("metadata")
        .expect("stored index");
    (midge, index)
}

fn key(index: &IndexMeta, id: &str) -> Vec<u8> {
    key_encoding::scalar_index_entry_key(
        index.relation_id().expect("relation ID"),
        index.storage_id().expect("index ID"),
        &[json!(7)],
        id,
    )
    .expect("key")
}

fn projected(
    midge: &Midge,
    index: &IndexMeta,
    request: &TestRequest,
) -> Result<Vec<String>, CassieError> {
    let mut ids = Vec::new();
    midge.visit_scalar_index_ids(
        index,
        &ScalarIndexScanRequest::default(),
        &request.context(),
        |id| {
            ids.push(id);
            Ok::<_, CassieError>(true)
        },
    )?;
    Ok(ids)
}

fn ordinary(
    midge: &Midge,
    index: &IndexMeta,
    request: &TestRequest,
) -> Result<Vec<String>, CassieError> {
    let mut ids = Vec::new();
    midge.visit_scalar_index_documents(
        index,
        &ScalarIndexScanRequest::default(),
        &request.context(),
        |document| {
            ids.push(document.id);
            Ok::<_, CassieError>(true)
        },
    )?;
    Ok(ids)
}

#[test]
fn should_preserve_covering_record_validation_when_visiting_only_row_ids() {
    // Arrange
    let (midge, index) = fixture();
    let entry = key(&index, "r");
    let controls = TestRequest::default();
    let integers = encode_covering_fields(&BTreeMap::from([
        ("é".into(), json!(i64::MIN)),
        ("z".into(), json!(u64::MAX)),
    ]));
    let nested = encode_covering_fields(&BTreeMap::from([(
        "n".into(),
        json!([null, true, false, {"v": [3.25, "text"]}]),
    )]));
    let mut trailing = integers.clone();
    trailing.push(0);
    let mut duplicate = b"SIC1\x02\x01n\x03".to_vec();
    duplicate.extend_from_slice(&1_i64.to_be_bytes());
    duplicate.extend_from_slice(b"\x01n\x03");
    duplicate.extend_from_slice(&2_i64.to_be_bytes());
    let records: &[(&[u8], bool)] = &[
        (b"", true),
        (b"SIC1\x00", true),
        (&integers, true),
        (&duplicate, true),
        (&nested, true),
        (b"SIC1\x01\x01n\x05\x40\x04\x00\x00\x00\x00\x00\x00", true),
        (b"SIC1\x01\x01n\x05\x7f\xf8\x00\x00\x00\x00\x00\x00", false),
        (
            b"SIC1\x01\x01\xff\x03\x00\x00\x00\x00\x00\x00\x00\x00",
            false,
        ),
        (b"SIC1\x01\x01n\x06\x01\xff", false),
        (b"SIC1\x01\x01n\x07\x01\x08\x01\x01\xff\x01", false),
        (b"SIC1\x01\x01n\xff", false),
        (b"SIC1\x01\x01n\x03\x00", false),
        (b"SIC1\x81", false),
        (b"BAD1\x00", false),
        (&trailing, false),
    ];

    for &(record, valid) in records {
        midge
            .raw_put(StorageFamily::Data, &entry, record)
            .expect("store record");

        // Act
        let expected = ordinary(&midge, &index, &controls);
        let result = projected(&midge, &index, &controls);

        // Assert
        assert_eq!(expected.is_ok(), valid, "{record:?}");
        match (expected, result) {
            (Ok(full), Ok(ids)) => {
                assert_eq!(ids, ["r"]);
                assert_eq!(ids, full);
            }
            (Err(CassieError::Parse(full)), Err(CassieError::Parse(error))) => {
                assert_eq!(error, full);
            }
            other => panic!("visitors disagree on {record:?}: {other:?}"),
        }
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

#[test]
fn should_admit_the_entire_scalar_hit_through_the_row_id_callback() {
    // Arrange
    let (midge, index) = fixture();
    let entry = key(&index, "r");
    let record = encode_covering_fields(&BTreeMap::from([("n".into(), json!(7))]));
    midge
        .raw_put(StorageFamily::Data, &entry, &record)
        .expect("store hit");
    let charge = scalar_index_hit_variable_bytes(&entry, &record).expect("hit bytes");
    let short = TestRequest::with_budget(charge - 1);
    let exact = TestRequest::with_budget(charge);
    let mut observed = None;

    // Act
    let refused = projected(&midge, &index, &short);
    midge
        .visit_scalar_index_ids(
            &index,
            &ScalarIndexScanRequest::default(),
            &exact.context(),
            |id| {
                observed = Some((id, exact.current_query_memory_bytes()));
                Ok::<_, CassieError>(false)
            },
        )
        .expect("exact hit budget");

    // Assert
    assert!(matches!(refused, Err(CassieError::ResourceLimit(_))));
    assert_eq!(observed, Some(("r".into(), charge)));
    assert_eq!(short.current_query_memory_bytes(), 0);
    assert_eq!(exact.current_query_memory_bytes(), 0);
}

#[test]
fn should_check_admission_before_row_identity_then_covering_utf8() {
    // Arrange
    let (midge, index) = fixture();
    let mut entry = key(&index, "r");
    let id = entry.len() - 2;
    assert_eq!(entry[id], b'r');
    entry[id] = 0xff;
    let record = b"SIC1\x01\x01\xff\x03\x00\x00\x00\x00\x00\x00\x00\x00";
    midge
        .raw_put(StorageFamily::Data, &entry, record)
        .expect("store bad hit");
    let charge = scalar_index_hit_variable_bytes(&entry, record).expect("size preflight");
    let short = TestRequest::with_budget(charge - 1);
    let exact = TestRequest::with_budget(charge);

    // Act
    let refused = projected(&midge, &index, &short);
    let expected = ordinary(&midge, &index, &exact);
    let admitted = projected(&midge, &index, &exact);

    // Assert
    assert!(matches!(refused, Err(CassieError::ResourceLimit(_))));
    let Err(CassieError::Parse(message)) = expected else {
        panic!("ordinary reader must reject the row ID");
    };
    assert!(message.contains("invalid scalar index key"));
    assert!(matches!(admitted, Err(CassieError::Parse(error)) if error == message));
    assert_eq!(short.current_query_memory_bytes(), 0);
    assert_eq!(exact.current_query_memory_bytes(), 0);
}

#[test]
fn should_stop_row_id_visits_at_the_controlled_cursor_boundary() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let (midge, index) = fixture();
    let record = encode_covering_fields(&BTreeMap::from([("n".into(), json!(7))]));
    for id in ["a", "b"] {
        midge
            .raw_put(StorageFamily::Data, &key(&index, id), &record)
            .expect("store hit");
    }
    let controls = TestRequest::default();
    let mut ids = Vec::new();
    set_query_scan_cancellation_after_entries(Some(2));

    // Act
    let result = midge.visit_scalar_index_ids(
        &index,
        &ScalarIndexScanRequest::default(),
        &controls.context(),
        |id| {
            ids.push(id);
            Ok::<_, CassieError>(true)
        },
    );

    // Assert
    assert!(matches!(result, Err(CassieError::QueryCanceled)));
    assert_eq!(ids, ["a"]);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_visit_the_same_row_ids_through_a_prepared_index_scan() {
    // Arrange
    let (midge, index) = fixture();
    for id in ["a", "b", "c"] {
        midge
            .raw_put(StorageFamily::Data, &key(&index, id), b"")
            .expect("store entry");
    }
    let controls = TestRequest::default();
    let prepared = midge
        .prepare_scalar_index_scan(&index)
        .expect("prepared scan");
    let requests = [
        ScalarIndexScanRequest::default(),
        ScalarIndexScanRequest {
            limit: Some(0),
            ..ScalarIndexScanRequest::default()
        },
    ];

    for request in &requests {
        // Act
        let mut expected = Vec::new();
        midge
            .visit_scalar_index_ids(&index, request, &controls.context(), |id| {
                expected.push(id);
                Ok::<_, CassieError>(true)
            })
            .expect("ordinary visit");
        let mut visited = Vec::new();
        midge
            .visit_prepared_scalar_index_ids(&prepared, request, &controls.context(), |id| {
                visited.push(id);
                Ok::<_, CassieError>(true)
            })
            .expect("prepared visit");

        // Assert
        assert_eq!(visited, expected);
    }
}

#[derive(Debug, PartialEq)]
struct VisitorStop(String);

impl From<CassieError> for VisitorStop {
    fn from(error: CassieError) -> Self {
        Self(format!("storage: {error}"))
    }
}

#[test]
fn should_stop_an_index_visit_where_its_visitor_decides() {
    // Arrange
    let (midge, index) = fixture();
    for id in ["a", "b", "c"] {
        midge
            .raw_put(StorageFamily::Data, &key(&index, id), b"")
            .expect("store entry");
    }
    let controls = TestRequest::default();
    let request = ScalarIndexScanRequest::default();

    // Act
    let mut stopped = Vec::new();
    midge
        .visit_scalar_index_ids(&index, &request, &controls.context(), |id| {
            stopped.push(id);
            Ok::<_, VisitorStop>(stopped.len() < 2)
        })
        .expect("stopped visit");
    let mut failed = Vec::new();
    let error = midge
        .visit_scalar_index_ids(&index, &request, &controls.context(), |id| {
            failed.push(id.clone());
            Err::<bool, _>(VisitorStop(id))
        })
        .expect_err("visitor error");

    // Assert
    assert_eq!(stopped, ["a", "b"]);
    assert_eq!(failed, ["a"]);
    assert_eq!(error, VisitorStop("a".to_owned()));
}

/// Refs #1864
#[test]
fn should_validate_borrowed_index_ids_only_after_the_full_hit_is_admitted() {
    // Arrange
    let (midge, index) = fixture();
    let mut entry = key(&index, "r");
    let id = entry.len() - 2;
    entry[id] = 0xff;
    let record = b"SIC1\x01\x01\xff\x03\x00\x00\x00\x00\x00\x00\x00\x00";
    midge.raw_put(StorageFamily::Data, &entry, record).unwrap();
    let charge = scalar_index_hit_variable_bytes(&entry, record).unwrap();
    let short = TestRequest::with_budget(charge - 1);
    let exact = TestRequest::with_budget(charge);
    let prepared = midge.prepare_scalar_index_scan(&index).unwrap();
    let check = |owner: &TestRequest| {
        midge.visit_prepared_scalar_integer_ids(&prepared, 7, &owner.context(), |_| {
            panic!("an invalid hit cannot reach the callback")
        })
    };

    // Act
    let denied: Result<(), CassieError> = check(&short);
    let invalid: Result<(), CassieError> = check(&exact);

    // Assert
    assert!(matches!(denied, Err(CassieError::ResourceLimit(_))));
    assert!(
        matches!(invalid, Err(CassieError::Parse(message)) if message.contains("invalid scalar index key"))
    );
    assert_eq!(midge.index_probe_cache_metrics().fills, 0);
    assert_eq!(short.current_query_memory_bytes(), 0);
    assert_eq!(exact.current_query_memory_bytes(), 0);
}

/// Refs #1864
#[test]
fn should_enforce_controlled_cancellation_during_a_borrowed_index_replay() {
    // Arrange
    let _guard = query_scan_control_test_guard();
    let (midge, index) = fixture();
    for id in ["a", "b"] {
        midge
            .raw_put(StorageFamily::Data, &key(&index, id), b"")
            .unwrap();
    }
    let request = TestRequest::default();
    let prepared = midge.prepare_scalar_index_scan(&index).unwrap();
    midge
        .visit_prepared_scalar_integer_ids(&prepared, 7, &request.context(), |_| {
            Ok::<_, CassieError>(true)
        })
        .unwrap();
    let mut ids = Vec::new();
    set_query_scan_cancellation_after_entries(Some(2));

    // Act
    let canceled =
        midge.visit_prepared_scalar_integer_ids(&prepared, 7, &request.context(), |id| {
            ids.push(id.to_owned());
            Ok::<_, CassieError>(true)
        });

    // Assert
    assert!(matches!(canceled, Err(CassieError::QueryCanceled)));
    assert_eq!(ids, ["a"]);
    assert_eq!(midge.index_probe_cache_metrics().hits, 1);
    assert_eq!(request.current_query_memory_bytes(), 0);
}
