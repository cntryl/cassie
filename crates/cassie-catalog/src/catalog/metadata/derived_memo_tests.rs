//! Derived catalog metadata stays in step with each catalog's own maps.
use super::derived_metadata_derivations as derivations;
use crate::catalog::{
    Catalog, FieldConstraint, IndexKind, IndexMeta, MaterializedProjectionSpec,
    MaterializedProjectionState, ProjectionFreshness, ProjectionMeta,
};
use cassie_core::types::{DataType, Schema};
use std::cell::Cell;

thread_local! {
    static INDEX_VISITS: Cell<usize> = const { Cell::new(0) };
    static PROJECTION_VISITS: Cell<usize> = const { Cell::new(0) };
}

pub(super) fn record_index_visit() {
    INDEX_VISITS.set(INDEX_VISITS.get() + 1);
}

pub(super) fn record_projection_visits(count: usize) {
    PROJECTION_VISITS.set(PROJECTION_VISITS.get() + count);
}

const TABLE: &str = "items";

fn catalog() -> Catalog {
    let catalog = Catalog::new();
    catalog.register_collection(
        TABLE,
        vec![
            ("id".to_owned(), DataType::BigInt),
            ("owner".to_owned(), DataType::BigInt),
        ],
    );
    catalog.register_index(index("items_id_idx", "id"));
    catalog
}

fn index(name: &str, field: &str) -> IndexMeta {
    IndexMeta {
        definition_semantics_version: 0,
        collection: TABLE.to_owned(),
        name: name.to_owned(),
        field: field.to_owned(),
        fields: vec![field.to_owned()],
        expressions: Vec::new(),
        include_fields: Vec::new(),
        predicate: None,
        kind: IndexKind::Scalar,
        unique: false,
        options: std::collections::BTreeMap::new(),
    }
}

fn names(catalog: &Catalog) -> Vec<String> {
    catalog
        .list_query_indexes_with(TABLE, |_, _| Ok(false))
        .iter()
        .map(|index| index.name.clone())
        .collect()
}

fn projection(name: &str, source: &str) -> ProjectionMeta {
    ProjectionMeta::materialized(MaterializedProjectionSpec {
        name: name.to_owned(),
        query: format!("SELECT id FROM {source}"),
        source_collections: vec![source.to_owned()],
        output_schema: Schema { fields: Vec::new() },
        options: std::collections::BTreeMap::new(),
        schema_epoch: 1,
        definition_fingerprint: 1,
        created_ms: 0,
    })
}

fn dependents(catalog: &Catalog, source: &str) -> Vec<String> {
    catalog.materialized_projection_names_using(|definition| {
        definition
            .source_collections
            .iter()
            .any(|name| name == source)
    })
}

/// Refs #2068. Only one relation qualifies, regardless of catalog size.
#[test]
fn should_skip_unrelated_catalog_entries_on_repeated_writes() {
    // Arrange
    let catalog = catalog();
    for table in ["a", "b", "c"] {
        catalog.register_collection(table, Vec::new());
        catalog.register_index(IndexMeta {
            collection: table.to_owned(),
            ..index("other_id_idx", "id")
        });
    }
    let read = || {
        let indexes = catalog.list_indexes(TABLE);
        let projections = dependents(&catalog, TABLE);
        let owner = catalog.materialized_projection_for_output(TABLE);
        (indexes, projections, owner.is_some())
    };
    let initial = read();
    let before = (INDEX_VISITS.get(), PROJECTION_VISITS.get());

    // Act
    let mut metadata = catalog.get_projection_metadata(TABLE).unwrap();
    metadata.offset += 1;
    catalog.refresh_collection_projection_metadata(metadata);
    let repeated = read();
    let visits = (
        INDEX_VISITS.get() - before.0,
        PROJECTION_VISITS.get() - before.1,
    );

    // Assert
    assert_eq!(initial, repeated);
    assert_eq!(repeated.0.len(), 1);
    assert_eq!(repeated.1, Vec::<String>::new());
    assert!(!repeated.2);
    assert_eq!(visits, (0, 0));
}

/// Refs #2068.
#[test]
fn should_isolate_projection_routes_when_a_detached_catalog_is_edited_during_rename() {
    // Arrange
    let source = catalog();
    source.register_projection_metadata(projection("z", TABLE));
    source.register_projection_metadata(projection("A", TABLE));
    let old = source.get_materialized_projection("z").unwrap();
    let output = old.versions[0].output_collection.clone();
    let original = dependents(&source, TABLE);
    let detached = source.detached_transaction_snapshot();
    let _ = dependents(&detached, TABLE);

    // Act
    detached.unregister_projection_metadata("A");
    source.rename_materialized_view_metadata("z", projection("new_name", "elsewhere"));
    let published = dependents(&source, TABLE);
    let staged = dependents(&detached, TABLE);
    let stale_output = source.materialized_projection_for_output(&output);
    let kept_output = detached.materialized_projection_for_output(&output);

    // Assert
    assert_eq!(original, ["A", "z"]);
    assert_eq!(published, ["A"]);
    assert_eq!(staged, ["z"]);
    assert!(stale_output.is_none());
    assert_eq!(kept_output.unwrap().collection, "z");
    assert_eq!(dependents(&source, "elsewhere"), ["new_name"]);
}

/// Refs #2068.
#[test]
fn should_read_the_live_materialized_record_after_a_maintenance_only_publication() {
    // Arrange
    let catalog = catalog();
    let mut stale = projection("report", TABLE);
    stale.freshness = ProjectionFreshness::Stale;
    stale.materialized.as_mut().unwrap().state = MaterializedProjectionState::Stale;
    let output = stale.versions[0].output_collection.clone();
    catalog.register_projection_metadata(stale.clone());
    let revision = catalog.binding_revision();
    let _ = catalog.materialized_projection_for_output(&output);
    let mut updated = stale.clone();
    updated.lag += 1;
    let controls = cassie_runtime::controls::QueryExecutionControls::from_limits(
        cassie_runtime::controls::ExecutionSettings::default(),
        std::time::Instant::now(),
    );

    // Act
    catalog.publish_materialized_projection_stale_mark("report", stale.clone(), updated, &controls);
    let current = catalog.materialized_projection_for_output(&output).unwrap();
    let after_maintenance = catalog.binding_revision();
    catalog.register_projection_metadata(projection("report", "another_source"));
    catalog.publish_materialized_projection_stale_mark("report", stale.clone(), stale, &controls);
    let replacement = catalog.materialized_projection_for_output(&output).unwrap();

    // Assert
    assert_eq!(after_maintenance, revision);
    assert_eq!(current.lag, 1);
    assert_eq!(
        replacement.materialized.unwrap().source_collections,
        ["another_source"]
    );
    assert_eq!(dependents(&catalog, TABLE), Vec::<String>::new());
    assert_eq!(dependents(&catalog, "another_source"), ["report"]);
}

/// Refs #2068.
#[test]
fn should_keep_older_index_definitions_in_the_raw_list_only() {
    // Arrange
    let catalog = catalog();
    let mut stale = index("legacy", "owner");
    stale.predicate =
        Some(serde_json::to_string(&cassie_sql::ast::Expr::<()>::BoolLiteral(true)).unwrap());
    catalog.register_index(stale);

    // Act
    let query = names(&catalog);
    let raw = catalog.list_indexes(TABLE);
    let snapshot = catalog.detached_transaction_snapshot();
    catalog.rename_collection(TABLE, "renamed").unwrap();
    let renamed = catalog.list_indexes("renamed");
    let old = snapshot.list_indexes(TABLE);

    // Assert
    assert_eq!(query, ["items_id_idx"]);
    assert_eq!(raw.len(), 2);
    assert!(raw[1].is_outdated());
    assert_eq!(catalog.list_indexes(TABLE), Vec::<IndexMeta>::new());
    assert_eq!(renamed.len(), 2);
    assert_eq!(old, raw);
}

/// Refs #2068.
#[test]
fn should_resolve_raw_index_membership_given_qualified_aliases() {
    // Arrange
    let catalog = catalog();
    let mut other = index("other_idx", "id");
    other.collection = "postgres.other.items".into();
    catalog.register_index(other);
    let mut quoted = index("quoted_idx", "id");
    quoted.collection = "postgres.public.\"a.b\"".into();
    catalog.register_index(quoted);
    let _ = catalog.list_indexes(TABLE);
    let _ = names(&catalog);

    // Act
    let exact = catalog.list_indexes("postgres.other.items");
    let alias = catalog.list_indexes("items");
    let quoted = catalog.list_indexes("\"a.b\"");
    catalog.register_index(index("new_idx", "owner"));
    catalog.unregister_index(TABLE, "items_id_idx");
    let updated = catalog.list_indexes(TABLE);

    // Assert
    assert_eq!(exact[0].name, "other_idx");
    assert_eq!(alias.len(), 2);
    assert_eq!(quoted[0].name, "quoted_idx");
    assert_eq!(
        updated
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        ["new_idx", "other_idx"]
    );
}

#[test]
fn should_derive_query_indexes_once_per_binding_revision() {
    // Arrange
    let catalog = catalog();
    let before = derivations();

    // Act
    let first = catalog.list_query_indexes_with(TABLE, |_, _| Ok(false));
    let second = catalog.list_query_indexes_with(TABLE, |_, _| Ok(false));

    // Assert
    assert_eq!(derivations() - before, 1);
    assert!(std::sync::Arc::ptr_eq(&first, &second));
    assert_eq!(names(&catalog), ["items_id_idx"]);
}

#[test]
fn should_rederive_query_indexes_after_an_index_is_registered() {
    // Arrange
    let catalog = catalog();
    let initial = names(&catalog);

    // Act
    catalog.register_index(index("items_owner_idx", "owner"));
    let registered = names(&catalog);
    catalog.unregister_index(TABLE, "items_id_idx");
    let unregistered = names(&catalog);

    // Assert
    assert_eq!(initial, ["items_id_idx"]);
    assert_eq!(registered, ["items_id_idx", "items_owner_idx"]);
    assert_eq!(unregistered, ["items_owner_idx"]);
}

#[test]
fn should_keep_a_detached_snapshots_indexes_apart_from_its_source() {
    // Arrange
    let source = catalog();
    let _ = names(&source);
    let snapshot = source.detached_transaction_snapshot();
    let _ = names(&snapshot);

    // Act
    snapshot.register_index(index("snapshot_owner_idx", "owner"));
    source.register_index(index("source_owner_idx", "owner"));

    // Assert
    assert_eq!(names(&snapshot), ["items_id_idx", "snapshot_owner_idx"]);
    assert_eq!(names(&source), ["items_id_idx", "source_owner_idx"]);
}

#[test]
fn should_rederive_not_null_fields_after_constraints_change() {
    // Arrange
    let catalog = catalog();
    let initial = catalog.not_null_fields(TABLE);
    let mut owner = FieldConstraint::new("owner");
    owner.not_null = true;

    // Act
    catalog.register_constraints(TABLE, vec![owner]);
    let constrained = catalog.not_null_fields(TABLE);
    let repeated = catalog.not_null_fields(TABLE);

    // Assert
    assert!(initial.is_empty(), "{initial:?}");
    assert_eq!(constrained.iter().collect::<Vec<_>>(), ["owner"]);
    assert!(std::sync::Arc::ptr_eq(&constrained, &repeated));
}
