use super::super::ScalarIndexScanRequest;
use super::{CassieError, Midge};
use crate::adapter::request_test_support::TestRequest;
use crate::adapter::{FieldSchema, Schema, StorageFamily};
use crate::catalog::{FieldConstraint, IndexKind, IndexMeta};
use cassie_core::types::DataType;

const TABLE: &str = "postgres.public.events";
const DAYS: [&str; 5] = [
    "10000-01-01",
    "0044-03-15 BC",
    "2024-01-01",
    "infinity",
    "0045-03-15 BC",
];

fn day_table(data_type: DataType) -> Midge {
    let store = Midge::new_in_memory("postgres").expect("memory store");
    store.ensure_families_ready().expect("bootstrap");
    store.create_namespace("postgres.public").expect("schema");
    let schema = Schema {
        fields: vec![FieldSchema {
            name: "day".to_owned(),
            data_type,
            nullable: true,
        }],
    };
    store.create_collection(TABLE, schema).expect("table");
    store
}

fn index_days(store: &Midge) {
    store
        .put_index(&IndexMeta {
            definition_semantics_version: 0,
            collection: TABLE.to_owned(),
            name: "events_day".to_owned(),
            field: "day".to_owned(),
            fields: vec!["day".to_owned()],
            expressions: Vec::new(),
            include_fields: Vec::new(),
            predicate: None,
            kind: IndexKind::Scalar,
            unique: true,
            options: std::collections::BTreeMap::new(),
        })
        .expect("index");
}

fn put_day(store: &Midge, id: &str, day: &str) -> Result<String, CassieError> {
    store.put_document(
        TABLE,
        Some(id.to_owned()),
        serde_json::json!({ "day": day }),
    )
}

/// A table whose unique `day` column was keyed by its text and holds dates: the
/// state an older version leaves behind.
fn legacy_store() -> Midge {
    let store = day_table(DataType::Text);
    let mut constraint = FieldConstraint::<()>::new("day");
    constraint.unique = true;
    constraint.unique_name = Some("events_day_key".to_owned());
    store
        .save_constraints(TABLE, &[constraint])
        .expect("unique constraint");
    index_days(&store);
    for day in DAYS {
        put_day(&store, day, day).expect("legacy row");
    }
    let mut tx = store.begin_data_rw_tx_for(TABLE).expect("transaction");
    Midge::stage_column_type(&mut tx, TABLE, "day", DataType::Date).expect("retype");
    tx.commit(store.write_options_buffered()).expect("commit");
    let row_schema = store.row_schema(TABLE).expect("row schema");
    for day in DAYS {
        let row = crate::row_blob::encode_row(&row_schema, &serde_json::json!({ "day": day }))
            .expect("encode the row");
        store
            .raw_put(
                StorageFamily::Data,
                &Midge::row_key(row_schema.relation_id, day),
                &row,
            )
            .expect("store the row");
    }
    store
}

fn days_in_index_order(store: &Midge) -> Vec<String> {
    let index = store
        .get_index(TABLE, "events_day")
        .expect("read index")
        .expect("index");
    let request = TestRequest::with_budget(1 << 20);
    let (hits, _memory) = store
        .scan_scalar_index_controlled(
            &index,
            &ScalarIndexScanRequest::default(),
            &request.context(),
        )
        .expect("index scan")
        .into_parts();
    hits.into_iter().map(|hit| hit.id).collect()
}

const IN_TIME_ORDER: [&str; 5] = [DAYS[4], DAYS[1], DAYS[2], DAYS[0], DAYS[3]];

#[test]
fn should_rekey_legacy_dates_in_time_order() {
    // Arrange
    let store = legacy_store();
    let before = days_in_index_order(&store);

    // Act
    store.upgrade_date_index_keys().expect("upgrade");

    // Assert
    assert_ne!(before, IN_TIME_ORDER);
    assert_eq!(days_in_index_order(&store), IN_TIME_ORDER);
    assert!(store.has_date_index_key_layout().expect("layout"));
}

#[test]
fn should_keep_legacy_dates_unique_after_rekeying() {
    // Arrange
    let store = legacy_store();
    store.upgrade_date_index_keys().expect("upgrade");

    // Act
    let repeated = DAYS.map(|day| put_day(&store, "again", day));
    store.delete_document(TABLE, DAYS[1]).expect("delete");
    let reused = put_day(&store, "again", DAYS[1]);

    // Assert
    for result in repeated {
        assert!(matches!(result, Err(CassieError::UniqueViolation { .. })));
    }
    assert!(reused.is_ok());
}

#[test]
fn should_finish_an_interrupted_date_upgrade() {
    // Arrange
    let store = legacy_store();
    store
        .rekey_dates(&store.database_names())
        .expect("upgrade that stops before the layout is raised");
    let layout_before = store.has_date_index_key_layout().expect("layout");

    // Act
    store.upgrade_date_index_keys().expect("upgrade");

    // Assert
    assert!(!layout_before);
    assert!(store.has_date_index_key_layout().expect("layout"));
    assert_eq!(days_in_index_order(&store), IN_TIME_ORDER);
}

#[test]
fn should_require_the_date_layout_only_for_keyed_dates() {
    // Arrange
    let plain = day_table(DataType::Date);
    let indexed = day_table(DataType::Date);

    // Act
    plain.upgrade_date_index_keys().expect("nothing to upgrade");
    index_days(&indexed);

    // Assert
    assert!(!plain.has_date_index_key_layout().expect("layout"));
    assert!(indexed.has_date_index_key_layout().expect("layout"));
}

#[test]
fn should_index_new_dates_in_time_order() {
    // Arrange
    let store = day_table(DataType::Date);
    index_days(&store);

    // Act
    for day in DAYS {
        put_day(&store, day, day).expect("row");
    }

    // Assert
    assert_eq!(days_in_index_order(&store), IN_TIME_ORDER);
}
