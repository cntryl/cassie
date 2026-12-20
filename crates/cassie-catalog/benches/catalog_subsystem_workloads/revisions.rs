use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_catalog::catalog::{Catalog, FieldConstraint};

use super::{
    case, measure_observed, scalar_index, seed_catalog, table_name, Observation, FIRST_TABLE,
};

pub(super) fn measure(runner: &mut CassieStressRunner) {
    const TABLES: usize = 16;
    for (scale, revise) in [("16-warm", false), ("16-revision", true)] {
        let case = case(
            "catalog_derived_metadata_batch",
            scale,
            TABLES,
            OperationUnit::Batch,
        );
        if !runner.is_enabled(&case) {
            continue;
        }
        let started = Instant::now();
        let catalog = seed_catalog(TABLES, 4, 2);
        let tables = (0..TABLES)
            .map(|index| table_name(index, 2))
            .collect::<Vec<_>>();
        for (index, table) in tables.iter().enumerate() {
            let oid = 0x4000_1000 + u32::try_from(index).expect("bounded fixture index");
            catalog.register_index(scalar_index(table, "field_index", "field_000", oid));
            publish_not_null(&catalog, table, "field_000");
        }
        should_reuse_derived_metadata_until_binding_revision_changes(&catalog, &tables);
        let mut revised_field = false;
        measure_observed(runner, case, started, 16, || {
            if revise {
                revised_field = !revised_field;
                let field = if revised_field {
                    "field_001"
                } else {
                    "field_000"
                };
                publish_not_null(&catalog, FIRST_TABLE, field);
            }
            let mut derived = 0;
            for table in &tables {
                let indexes = catalog.list_query_indexes_with(black_box(table), |_, _| Ok(false));
                let required = catalog.not_null_fields(table);
                derived += black_box(indexes).len() + black_box(required).len();
            }
            Observation::counts(1, derived)
        });
    }
}

fn publish_not_null(catalog: &Catalog, table: &str, field: &str) {
    let mut constraint = FieldConstraint::new(field);
    constraint.not_null = true;
    catalog.register_constraints(table, vec![constraint]);
}

fn should_reuse_derived_metadata_until_binding_revision_changes(
    catalog: &Catalog,
    tables: &[String],
) {
    // Arrange
    for (index, table) in tables.iter().enumerate() {
        let expected = 0x4000_1000 + u32::try_from(index).expect("bounded fixture index");
        let indexes = catalog.list_query_indexes_with(table, |_, _| Ok(false));
        assert_eq!(indexes.len(), 1);
        assert_eq!(indexes[0].catalog_oid(), Some(expected));
        assert!(catalog
            .not_null_fields(table)
            .iter()
            .map(String::as_str)
            .eq(["field_000"]));
    }
    let first_indexes = catalog.list_query_indexes_with(FIRST_TABLE, |_, _| Ok(false));
    let first_required = catalog.not_null_fields(FIRST_TABLE);
    let prior_revision = catalog.binding_revision();
    // Act
    let warm_indexes = catalog.list_query_indexes_with(FIRST_TABLE, |_, _| Ok(false));
    let warm_required = catalog.not_null_fields(FIRST_TABLE);
    publish_not_null(catalog, FIRST_TABLE, "field_001");
    let updated = catalog.not_null_fields(FIRST_TABLE);
    // Assert
    assert!(Arc::ptr_eq(&first_indexes, &warm_indexes));
    assert!(Arc::ptr_eq(&first_required, &warm_required));
    assert!(catalog.binding_revision() > prior_revision);
    assert!(updated.iter().map(String::as_str).eq(["field_001"]));
    assert!(first_required.iter().map(String::as_str).eq(["field_000"]));
    publish_not_null(catalog, FIRST_TABLE, "field_000");
    for table in tables {
        let _ = catalog.not_null_fields(table);
        let _ = catalog.list_query_indexes_with(table, |_, _| Ok(false));
    }
}
