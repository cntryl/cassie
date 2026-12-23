use super::super::ScalarIndexScanRequest;
use super::{key_encoding, CassieError, Midge};
use crate::adapter::request_test_support::TestRequest;
use crate::adapter::{FieldSchema, Schema, StorageFamily};
use crate::catalog::{DomainTypeMeta, FieldConstraint, IndexKind, IndexMeta};
use cassie_core::types::extended::{index_key::numeric_index_carrier, ExtendedType};
use cassie_core::types::{DataType, DomainType};

const TABLE: &str = "postgres.public.amounts";
const DOMAIN: &str = "postgres.public.amount";

fn numeric() -> DataType {
    DataType::Extended(ExtendedType::Numeric(None))
}

/// A table whose unique `value` column was keyed by its text, then declared as
/// a domain over NUMERIC: the state an older version leaves behind.
fn legacy_store(values: &[&str]) -> (Midge, IndexMeta) {
    let store = Midge::new_in_memory("postgres").expect("memory store");
    store.ensure_families_ready().expect("bootstrap");
    store.create_namespace("postgres.public").expect("schema");
    let schema = Schema {
        fields: vec![FieldSchema {
            name: "value".to_owned(),
            data_type: DataType::Text,
            nullable: true,
        }],
    };
    store.create_collection(TABLE, schema).expect("table");
    let mut constraint = FieldConstraint::<()>::new("value");
    constraint.unique = true;
    constraint.unique_name = Some("amounts_value_key".to_owned());
    store
        .save_constraints(TABLE, &[constraint])
        .expect("unique constraint");
    store
        .put_index(&IndexMeta {
            definition_semantics_version: 0,
            collection: TABLE.to_owned(),
            name: "amounts_value".to_owned(),
            field: "value".to_owned(),
            fields: vec!["value".to_owned()],
            expressions: Vec::new(),
            include_fields: Vec::new(),
            predicate: None,
            kind: IndexKind::Scalar,
            unique: true,
            options: std::collections::BTreeMap::new(),
        })
        .expect("index");
    for (position, value) in values.iter().enumerate() {
        store
            .put_document(
                TABLE,
                Some(format!("row-{position}")),
                serde_json::json!({"value": value}),
            )
            .expect("legacy row");
    }
    let domain = DomainType {
        oid: 200_101,
        array_oid: 200_102,
        qualified_name: DOMAIN.to_owned(),
        name: "amount".to_owned(),
        revision: 1,
        base: numeric(),
        not_null: false,
        default: None,
        checks: Vec::new(),
    };
    store
        .alter_collection_column_type(TABLE, "value", DataType::Domain(domain.into()), &[])
        .expect("declare the domain");
    let row_schema = store.row_schema(TABLE).expect("row schema");
    for (position, value) in values.iter().enumerate() {
        let row = crate::row_blob::encode_row(&row_schema, &serde_json::json!({"value": value}))
            .expect("encode the domain row");
        store
            .raw_put(
                StorageFamily::Data,
                &Midge::row_key(row_schema.relation_id, &format!("row-{position}")),
                &row,
            )
            .expect("store the domain row");
    }
    let metadata: DomainTypeMeta = serde_json::from_value(serde_json::json!({
        "format_version": crate::catalog::DOMAIN_TYPE_FORMAT_VERSION,
        "database": "postgres",
        "name": DOMAIN,
        "object_id": 200_101,
        "array_object_id": 200_102,
        "owner_oid": 10,
        "revision": 1,
        "base": numeric(),
        "not_null": false,
        "default": null,
        "checks": [],
    }))
    .expect("domain metadata");
    store
        .raw_put(
            StorageFamily::Data,
            &key_encoding::domain_type_key(DOMAIN),
            &serde_json::to_vec(&metadata).expect("encode domain"),
        )
        .expect("legacy domain record");
    let index = store
        .get_index(TABLE, "amounts_value")
        .expect("read index")
        .expect("index");
    (store, index)
}

fn seek(store: &Midge, index: &IndexMeta, value: &str) -> Vec<String> {
    let key = numeric_index_carrier(&serde_json::json!(value)).expect("numeric key");
    let request = TestRequest::with_budget(1 << 20);
    let (hits, _memory) = store
        .scan_scalar_index_controlled(
            index,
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
fn should_rekey_legacy_domain_columns_by_value() {
    // Arrange
    let (store, index) = legacy_store(&["1.0", "10"]);
    let before = seek(&store, &index, "1");

    // Act
    store.upgrade_domain_index_keys().expect("upgrade");

    // Assert
    assert_eq!(before, Vec::<String>::new());
    assert_eq!(seek(&store, &index, "1"), ["row-0"]);
    assert_eq!(seek(&store, &index, "10.00"), ["row-1"]);
    assert!(matches!(
        store.put_document(TABLE, None, serde_json::json!({"value": "1.00"})),
        Err(CassieError::UniqueViolation { .. })
    ));
    assert!(store.has_domain_index_key_layout().expect("layout"));
}

#[test]
fn should_free_a_rekeyed_value_when_its_row_is_deleted() {
    // Arrange
    let (store, index) = legacy_store(&["1.0"]);
    store.upgrade_domain_index_keys().expect("upgrade");

    // Act
    store.delete_document(TABLE, "row-0").expect("delete");
    let reused = store.put_document(
        TABLE,
        Some("row-9".to_owned()),
        serde_json::json!({"value": "1"}),
    );

    // Assert
    assert!(reused.is_ok());
    assert_eq!(seek(&store, &index, "1"), ["row-9"]);
}

#[test]
fn should_refuse_the_upgrade_when_a_unique_column_repeats_a_number() {
    // Arrange
    let (store, _) = legacy_store(&["1", "1.0"]);
    let before = store
        .raw_scan_prefix(StorageFamily::Data, &[])
        .expect("keys");

    // Act
    let result = store.upgrade_domain_index_keys();

    // Assert
    let message = result.expect_err("duplicate numbers").to_string();
    assert!(message.contains(TABLE), "{message}");
    assert!(message.contains("amounts_value_key"), "{message}");
    assert!(!store.has_domain_index_key_layout().expect("layout"));
    assert_eq!(
        store
            .raw_scan_prefix(StorageFamily::Data, &[])
            .expect("keys"),
        before
    );
}
