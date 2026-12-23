use super::super::ScalarIndexScanRequest;
use super::{CassieError, Midge};
use crate::adapter::request_test_support::TestRequest;
use crate::adapter::{FieldSchema, Schema, StorageFamily};
use crate::catalog::{FieldConstraint, IndexKind, IndexMeta};
use cassie_core::types::{extended::ExtendedType, DataType};

const TABLE: &str = "postgres.public.events";
const REBUILDING: &str = "cassie-midge-layout-v8-typed-index-keys-rebuilding";
const REBUILT: &str = "cassie-midge-layout-v8-typed-index-keys";
const INSTANT: DataType = DataType::Extended(ExtendedType::TimestampTz { precision: None });
const LENGTH: DataType = DataType::Extended(ExtendedType::Interval { typmod: -1 });

fn table(data_type: DataType) -> Midge {
    let store = Midge::new_in_memory("postgres").expect("memory store");
    store.ensure_families_ready().expect("bootstrap");
    store.create_namespace("postgres.public").expect("schema");
    let schema = Schema {
        fields: vec![FieldSchema {
            name: "at".to_owned(),
            data_type,
            nullable: true,
        }],
    };
    store.create_collection(TABLE, schema).expect("table");
    store
}

fn index_values(store: &Midge, unique: bool) {
    store
        .put_index(&IndexMeta {
            definition_semantics_version: 0,
            collection: TABLE.to_owned(),
            name: "events_at".to_owned(),
            field: "at".to_owned(),
            fields: vec!["at".to_owned()],
            expressions: Vec::new(),
            include_fields: Vec::new(),
            predicate: None,
            kind: IndexKind::Scalar,
            unique,
            options: std::collections::BTreeMap::new(),
        })
        .expect("index");
}

fn put(store: &Midge, id: &str, at: &str) -> Result<String, CassieError> {
    store.put_document(TABLE, Some(id.to_owned()), serde_json::json!({ "at": at }))
}

/// A table whose unique column was keyed by the text of its `rows` as they were
/// written: the state an older version leaves behind.
fn legacy_store(data_type: DataType, rows: &[&str]) -> Midge {
    let store = table(DataType::Text);
    let mut constraint = FieldConstraint::<()>::new("at");
    constraint.unique = true;
    constraint.unique_name = Some("events_at_key".to_owned());
    store
        .save_constraints(TABLE, &[constraint])
        .expect("unique constraint");
    index_values(&store, true);
    for at in rows {
        put(&store, at, at).expect("legacy row");
    }
    let mut tx = store.begin_data_rw_tx_for(TABLE).expect("transaction");
    Midge::stage_column_type(&mut tx, TABLE, "at", data_type).expect("retype");
    tx.commit(store.write_options_buffered()).expect("commit");
    let row_schema = store.row_schema(TABLE).expect("row schema");
    for at in rows {
        let row = crate::row_blob::encode_row(&row_schema, &serde_json::json!({ "at": at }))
            .expect("encode the row");
        let key = Midge::row_key(row_schema.relation_id, at);
        store
            .raw_put(StorageFamily::Data, &key, &row)
            .expect("store the row");
    }
    store
}

/// What a start does with the keys of the store it opens.
fn open(store: &Midge) -> Result<(), CassieError> {
    store.check_typed_index_keys()?;
    store.upgrade_typed_index_keys()
}

/// The rows whose index key is the key of the stored value `at`.
fn found(store: &Midge, at: &str) -> Vec<String> {
    let index = store
        .get_index(TABLE, "events_at")
        .expect("read index")
        .expect("index");
    let row_schema = store.row_schema(TABLE).expect("row schema");
    let key = super::super::index_key_field_value(&row_schema, "at", &at.into());
    let request = TestRequest::with_budget(1 << 20);
    let (hits, _memory) = store
        .scan_scalar_index_controlled(
            &index,
            &ScalarIndexScanRequest {
                equality_prefix: vec![key],
                ..ScalarIndexScanRequest::default()
            },
            &request.context(),
        )
        .expect("index scan")
        .into_parts();
    hits.into_iter().map(|hit| hit.id).collect()
}

#[test]
fn should_rebuild_keys_made_from_the_text_as_written() {
    // Arrange
    let cases = [
        (INSTANT, "2026-01-05Z", "2026-01-05 00:00:00+00"),
        (LENGTH, "24 hours", "1 day"),
        (
            DataType::Extended(ExtendedType::Inet),
            "10.0.0.1/32",
            "10.0.0.1",
        ),
    ];

    for (data_type, written, stored) in cases {
        let store = legacy_store(data_type, &[written]);
        let before = found(&store, stored);

        // Act
        open(&store).expect("upgrade");

        // Assert
        assert!(before.is_empty(), "{written}");
        assert_eq!(found(&store, stored), [written]);
        assert!(matches!(
            put(&store, "again", stored),
            Err(CassieError::UniqueViolation { .. })
        ));
        assert_eq!(store.storage_layout_version().expect("layout"), REBUILT);
    }
}

#[test]
fn should_release_the_rebuilt_key_of_a_deleted_row() {
    // Arrange
    let store = legacy_store(INSTANT, &["2026-01-05Z"]);
    open(&store).expect("upgrade");

    // Act
    store.delete_document(TABLE, "2026-01-05Z").expect("delete");
    let reused = put(&store, "again", "2026-01-05 00:00:00+00");

    // Assert
    assert!(reused.is_ok());
    assert_eq!(found(&store, "2026-01-05 00:00:00+00"), ["again"]);
}

#[test]
fn should_name_the_constraint_that_equal_values_keep_from_upgrading() {
    // Arrange
    let rows = ["2026-01-05Z", "2026-01-05 00:00:00+00"];
    let store = legacy_store(INSTANT, &rows);
    let layout = store.storage_layout_version().expect("layout");

    // Act
    let error = open(&store).expect_err("two rows with one instant");

    // Assert
    assert!(error.to_string().contains("events_at_key"), "{error}");
    assert_eq!(store.storage_layout_version().expect("layout"), layout);
    assert_eq!(found(&store, rows[1]), [rows[1]]);
}

#[test]
fn should_refuse_equal_values_before_another_upgrade_starts() {
    // Arrange
    let store = legacy_store(LENGTH, &["24 hours", "1 day"]);
    let layout = store.storage_layout_version().expect("layout");

    // Act
    let checked = store.check_typed_index_keys();

    // Assert
    let error = checked.expect_err("two rows with one length");
    assert!(error.to_string().contains("events_at_key"), "{error}");
    assert_eq!(store.storage_layout_version().expect("layout"), layout);
}

#[test]
fn should_leave_the_keys_of_a_current_store_alone() {
    // Arrange
    let store = legacy_store(INSTANT, &["2026-01-05Z"]);
    store.require_typed_index_key_layout().expect("raise");

    // Act
    open(&store).expect("nothing to upgrade");

    // Assert
    assert_eq!(found(&store, "2026-01-05 00:00:00+00"), [""; 0]);
}

#[test]
fn should_rebuild_after_a_start_that_only_finished_a_schema_change() {
    // Arrange
    let store = legacy_store(INSTANT, &["2026-01-05Z"]);
    store.check_typed_index_keys().expect("check");
    store
        .require_typed_index_key_layout()
        .expect("schema change of the interrupted start");
    let interrupted = store.storage_layout_version().expect("layout");

    // Act
    open(&store).expect("upgrade");

    // Assert
    assert_eq!(interrupted, REBUILDING);
    assert_eq!(store.storage_layout_version().expect("layout"), REBUILT);
    assert_eq!(found(&store, "2026-01-05 00:00:00+00"), ["2026-01-05Z"]);
}

#[test]
fn should_keep_the_earlier_keys_until_the_new_ones_are_written() {
    // Arrange
    let store = legacy_store(INSTANT, &["2026-01-05Z"]);
    let row_schema = store.row_schema(TABLE).expect("row schema");
    let (prefixes, new) = store
        .typed_index_entries(TABLE, &row_schema)
        .expect("entries");
    let family = store.database_family("postgres").expect("family").id();
    let keys = || {
        let read = store
            .engine
            .begin_tx(family, cntryl_midge::TransactionMode::ReadOnly)
            .expect("read");
        let count = |prefix: &Vec<u8>| {
            read.scan(&cntryl_midge::Query::new().prefix(prefix.clone().into()))
                .expect("scan")
                .count()
        };
        prefixes.iter().map(count).sum::<usize>()
    };
    let earlier = keys();

    // Act
    crate::adapter::inject_native_commit_unknown_after_success();
    let interrupted = store.rebuild_typed_index_keys(TABLE, &row_schema);

    // Assert
    assert!(interrupted.is_err());
    assert_eq!(keys(), earlier + new.len());
}

#[test]
fn should_require_the_typed_layout_only_for_keyed_typed_text() {
    // Arrange
    let plain = table(INSTANT);
    let indexed = table(INSTANT);
    let number = table(DataType::BigInt);

    // Act
    open(&plain).expect("nothing to upgrade");
    index_values(&indexed, false);
    index_values(&number, false);

    // Assert
    let raised = |store: &Midge| {
        Midge::keys_typed_text_as_stored(store.storage_layout_version().expect("layout"))
    };
    assert!(!raised(&plain));
    assert!(raised(&indexed));
    assert!(!raised(&number));
}

#[test]
fn should_find_a_new_row_by_its_stored_value() {
    // Arrange
    let store = table(INSTANT);
    index_values(&store, true);

    // Act
    put(&store, "first", "2026-01-05T02:00:00+02").expect("row");
    let second = put(&store, "second", "2026-01-05Z");

    // Assert
    assert_eq!(found(&store, "2026-01-05 00:00:00+00"), ["first"]);
    assert!(matches!(second, Err(CassieError::UniqueViolation { .. })));
}
