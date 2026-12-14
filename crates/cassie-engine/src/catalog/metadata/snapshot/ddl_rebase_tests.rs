//! Rebase of disjoint table and index publication over a newer catalog.
use std::time::Instant;

use super::Catalog;
use crate::catalog::{canonical_relation_name, DatabaseMeta, IndexKind, IndexMeta};
use crate::config::CassieRuntimeLimits;
use crate::runtime::QueryExecutionControls;
use crate::types::DataType;

fn controls() -> QueryExecutionControls {
    QueryExecutionControls::from_limits(&CassieRuntimeLimits::default(), Instant::now())
}

fn owner() -> DatabaseMeta {
    DatabaseMeta {
        name: "example".to_owned(),
        description: None,
        physical_family: "example-family".to_owned(),
    }
}

/// Adds `schema.a` and an index on it whose OID is `oid`.
fn add_table_and_index(catalog: &Catalog, schema: &str, oid: u32) {
    let table = canonical_relation_name("example", schema, "a");
    catalog.register_collection(&table, vec![("v".to_owned(), DataType::Text)]);
    let mut index = IndexMeta {
        definition_semantics_version: 0,
        collection: table,
        name: "a_v_idx".to_owned(),
        field: "v".to_owned(),
        fields: vec!["v".to_owned()],
        expressions: Vec::new(),
        include_fields: Vec::new(),
        predicate: None,
        kind: IndexKind::Scalar,
        unique: false,
        options: std::collections::BTreeMap::new(),
    };
    index.set_catalog_oid_if_missing(oid);
    catalog.register_index(index);
}

/// Whether a block staging `staged_oid` in one schema rebases over a
/// concurrent commit of `published_oid` in another.
fn rebases(staged_oid: u32, published_oid: u32) -> bool {
    let live = Catalog::new();
    let owner = owner();
    live.databases
        .write()
        .insert(owner.name.clone(), owner.clone());
    let base = live.detached_transaction_snapshot();
    let staged = base.detached_transaction_snapshot();
    add_table_and_index(&staged, "projector_left", staged_oid);
    add_table_and_index(&live, "projector_right", published_oid);
    live.can_rebase_table_publication(&base, &staged, &owner, &[], &controls())
        .expect("compare publications")
}

#[test]
fn should_rebase_a_disjoint_block_that_adds_an_indexed_table() {
    // Arrange
    let (staged_oid, published_oid) = (0x4000_0101, 0x4000_0202);

    // Act
    let rebased = rebases(staged_oid, published_oid);

    // Assert
    assert!(rebased);
}

#[test]
fn should_retry_a_block_whose_new_index_oid_was_published_meanwhile() {
    // Arrange
    let oid = 0x4000_0303;

    // Act
    let rebased = rebases(oid, oid);

    // Assert
    assert!(!rebased);
}
