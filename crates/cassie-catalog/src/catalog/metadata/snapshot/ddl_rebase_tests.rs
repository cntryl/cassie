//! Rebase of disjoint table and index publication over a newer catalog.
use std::time::Instant;

use super::Catalog;
use crate::catalog::{canonical_relation_name, DatabaseMeta, IndexKind, IndexMeta};
use cassie_core::types::DataType;
use cassie_runtime::controls::ExecutionSettings;
use cassie_runtime::controls::QueryExecutionControls;

fn controls() -> QueryExecutionControls {
    QueryExecutionControls::from_limits(ExecutionSettings::default(), Instant::now())
}

fn owner() -> DatabaseMeta {
    DatabaseMeta {
        name: "example".to_owned(),
        description: None,
        physical_family: "example-family".to_owned(),
    }
}

fn add_table_and_index(catalog: &Catalog, schema: &str, table: &str, index: &str, oid: u32) {
    let table = canonical_relation_name("example", schema, table);
    add_indexed_relation(catalog, table, index, oid);
}

fn add_indexed_relation(catalog: &Catalog, table: String, index: &str, oid: u32) {
    catalog.register_collection(&table, vec![("v".to_owned(), DataType::Text)]);
    let mut index = IndexMeta {
        definition_semantics_version: 0,
        collection: table,
        name: index.to_owned(),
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
    live.state
        .database_map()
        .write()
        .insert(owner.name.clone(), owner.clone());
    let base = live.detached_transaction_snapshot();
    let staged = base.detached_transaction_snapshot();
    add_table_and_index(&staged, "projector_left", "a", "a_v_idx", staged_oid);
    add_table_and_index(&live, "projector_right", "a", "a_v_idx", published_oid);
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

fn shared_catalog() -> Catalog {
    let live = Catalog::new();
    let owner = owner();
    live.state
        .database_map()
        .write()
        .insert(owner.name.clone(), owner.clone());
    live.register_namespace("example.shared", None);
    live.register_collection(
        "example.shared.existing",
        vec![("v".to_owned(), DataType::Text)],
    );
    live
}

fn shared_rebase(pending: (&str, &str, u32), published: &[(&str, &str, u32)], gate: &str) -> bool {
    let live = shared_catalog();
    let owner = owner();
    // READ COMMITTED has a database-scoped base and a full overlay. The
    // unchanged sibling index must not count as a newly staged map key.
    add_indexed_relation(&live, "other.shared.a".to_owned(), "a_v", 0x4000_0404);
    let base = live.detached_database_transaction_base(&owner);
    let staged = live.detached_transaction_snapshot_at(base.version());
    add_table_and_index(&staged, "shared", pending.0, pending.1, pending.2);
    for &(table, index, oid) in published {
        add_table_and_index(&live, "shared", table, index, oid);
    }
    let collection = canonical_relation_name("example", "shared", gate);
    live.can_rebase_table_publication(&base, &staged, &owner, &[collection], &controls())
        .expect("compare shared publications")
}

#[test]
fn should_rebase_over_multiple_fresh_tables_in_a_shared_schema() {
    // Arrange
    let published = [
        ("first", "first_pkey", 0x4000_0101),
        ("second", "example.shared.second_v", 0x4000_0202),
    ];
    let pending = ("third", "example.shared.third_v", 0x4000_0303);

    // Act
    let rebased = shared_rebase(pending, &published, "third");

    // Assert
    assert!(rebased);
}

#[test]
fn should_reject_unsafe_shared_table_publications() {
    // Arrange
    let pending = ("a", "example.shared.a_v", 0x4000_0101);
    let published = ("b", "b_v", 0x4000_0202);
    let cases = [
        (pending, published, "b"),
        (pending, ("b", "b_v", pending.2), "a"),
        (pending, ("b", "example.shared.\"A_V\"", published.2), "a"),
        (("a", "b:c", pending.2), ("a:b", "c", published.2), "a"),
    ];

    // Act
    let decisions = cases.map(|(staged, live, gate)| shared_rebase(staged, &[live], gate));

    // Assert
    assert_eq!(decisions, [false; 4]);
}

#[test]
fn should_retain_only_live_maintenance_for_unchanged_row_targets() {
    // Arrange
    let name = "example.shared.existing";
    let live = shared_catalog();
    let base = live.detached_transaction_snapshot();
    let staged = base.detached_transaction_snapshot();
    add_table_and_index(&staged, "shared", "a", "a_v", 0x4000_0101);
    add_table_and_index(&live, "shared", "b", "b_v", 0x4000_0202);
    let mut metadata = live.get_projection_metadata(name).expect("projection");
    metadata.lag = 1;
    live.refresh_collection_projection_metadata(metadata.clone());
    live.adjust_row_cardinality(name, 1);
    let changed = live.detached_transaction_snapshot();
    metadata.schema_version += 1;
    changed.refresh_collection_projection_metadata(metadata);
    let can_publish = |catalog: &Catalog| {
        catalog
            .can_rebase_table_publication(&base, &staged, &owner(), &[name.to_owned()], &controls())
            .expect("check the existing row target")
    };

    // Act
    let allowed = can_publish(&live);
    let composed = live
        .snapshot_with_delta(&base, &staged, &controls())
        .expect("compose catalog");
    let changed_version = can_publish(&changed);
    staged.adjust_row_cardinality(name, 2);
    let staged_stats = can_publish(&live);

    // Assert
    assert!(allowed);
    assert_eq!(
        composed
            .catalog()
            .get_projection_metadata(name)
            .expect("projection")
            .lag,
        1
    );
    assert_eq!(
        composed
            .catalog()
            .get_cardinality_stats(name)
            .expect("cardinality")
            .row_count,
        1
    );
    assert!(!changed_version);
    assert!(!staged_stats);
}

/// Refs #2585.
#[test]
fn should_rebase_temporary_tables_over_any_change_of_another_session() {
    // Arrange
    let owner = owner();
    let changes: [fn(&Catalog); 3] = [
        |catalog| add_table_and_index(catalog, "pg_temp_1", "t", "t_i", 0x4000_0303),
        |catalog| {
            add_table_and_index(catalog, "pg_temp_1", "t", "t_i", 0x4000_0303);
            add_table_and_index(catalog, "public", "more", "more_i", 0x4000_0404);
        },
        // The index takes the OID that the other session published.
        |catalog| add_table_and_index(catalog, "pg_temp_1", "t", "t_i", 0x4000_0202),
    ];

    // Act
    let rebased = changes.map(|change| {
        let live = Catalog::new();
        live.state
            .database_map()
            .write()
            .insert(owner.name.clone(), owner.clone());
        add_table_and_index(&live, "public", "kept", "kept_i", 0x4000_0101);
        let base = live.detached_transaction_snapshot();
        let staged = base.detached_transaction_snapshot();
        change(&staged);
        add_table_and_index(&live, "public", "other", "other_i", 0x4000_0202);
        live.can_rebase_temporary_tables(&base, &staged, &owner, &controls())
            .expect("compare publications")
    });

    // Assert
    assert_eq!(rebased, [true, false, false]);
}
