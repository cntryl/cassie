use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_catalog::catalog::Catalog;
use cassie_core::types::DataType;
use cassie_runtime::controls::{QueryCancellationHandle, QueryExecutionControls};
use cassie_runtime::CassieError;

use super::{
    case, controls, database, limits, measure_observed, register_table, scalar_index, seed_catalog,
    Observation, DATABASE, FIRST_TABLE,
};

const OTHER_TABLE: &str = "db_01.schema_00.item_0001";
const NEW_OWNER_TABLE: &str = "db_00.schema_00.pending_table";
const NEW_OTHER_TABLE: &str = "db_01.schema_00.outside_table";
const DIFFERENT_OWNER_TABLE: &str = "db_00.schema_01.published_table";

pub(super) fn measure(runner: &mut CassieStressRunner) {
    capture(runner);
    scoped(runner);
    delta(runner);
    compare(runner);
    rebase(runner);
    schema_clone(runner);
}

#[derive(Clone, Copy)]
enum CaptureMode {
    Success,
    Budget,
    Canceled,
}

fn capture(runner: &mut CassieStressRunner) {
    for (scale, tables, fields, databases, mode) in [
        ("32-narrow", 32, 4, 2, CaptureMode::Success),
        ("256-wide", 256, 16, 16, CaptureMode::Success),
        ("32-budget", 32, 4, 2, CaptureMode::Budget),
        ("32-canceled", 32, 4, 2, CaptureMode::Canceled),
    ] {
        let case = case(
            "catalog_snapshot_capture",
            scale,
            tables,
            OperationUnit::Request,
        )
        .parameter("databases", databases.to_string())
        .parameter("fields", fields.to_string());
        if !runner.is_enabled(&case) {
            continue;
        }
        let started = Instant::now();
        let catalog = seed_catalog(tables, fields, databases);
        let required = should_hold_snapshot_charge_until_owner_drop(&catalog, tables, fields);
        let controls = match mode {
            CaptureMode::Success => controls(usize::MAX),
            CaptureMode::Budget => controls(required - 1),
            CaptureMode::Canceled => {
                let cancellation = QueryCancellationHandle::new();
                cancellation.cancel();
                QueryExecutionControls::with_cancellation(
                    limits(usize::MAX),
                    Instant::now(),
                    cancellation,
                )
            }
        };
        let expected_count = if matches!(mode, CaptureMode::Success) {
            tables
        } else {
            0
        };
        assert_eq!(observed_capture(&catalog, &controls, mode), expected_count);
        measure_observed(runner, case, started, 8, || {
            let result = observed_capture(black_box(&catalog), &controls, mode);
            Observation::counts(1, result).peak(controls.peak_query_memory_bytes())
        });
    }
}

fn observed_capture(
    catalog: &Catalog,
    controls: &QueryExecutionControls,
    mode: CaptureMode,
) -> usize {
    let result = catalog.snapshot_with_controls(controls);
    let count = match mode {
        CaptureMode::Success => {
            let owner = result.expect("admitted snapshot");
            black_box(&owner);
            owner.catalog().registered_collection_count()
        }
        CaptureMode::Budget => {
            assert!(matches!(
                black_box(result),
                Err(CassieError::ResourceLimit(_))
            ));
            0
        }
        CaptureMode::Canceled => {
            assert!(matches!(black_box(result), Err(CassieError::QueryCanceled)));
            0
        }
    };
    assert_eq!(controls.current_query_memory_bytes(), 0);
    count
}

fn should_hold_snapshot_charge_until_owner_drop(
    catalog: &Catalog,
    tables: usize,
    fields: usize,
) -> usize {
    // Arrange
    let controls = controls(usize::MAX);
    // Act
    let owner = catalog.snapshot_with_controls(&controls).expect("snapshot");
    let charge = owner.accounted_bytes();
    let snapshot = owner.catalog();
    // Assert
    assert_eq!(snapshot.version(), catalog.version());
    assert_eq!(snapshot.registered_collection_count(), tables);
    assert_eq!(
        snapshot
            .get_schema(FIRST_TABLE)
            .expect("captured schema")
            .fields
            .len(),
        fields
    );
    assert!(charge > 0);
    assert_eq!(controls.current_query_memory_bytes(), charge);
    drop(owner);
    assert_eq!(controls.current_query_memory_bytes(), 0);
    charge
}

fn scoped(runner: &mut CassieStressRunner) {
    for (scale, tables, databases) in [("32-owner-scope", 32, 2), ("256-owner-scope", 256, 16)] {
        let case = case(
            "catalog_snapshot_database_scope",
            scale,
            tables,
            OperationUnit::Batch,
        )
        .parameter("databases", databases.to_string());
        if !runner.is_enabled(&case) {
            continue;
        }
        let started = Instant::now();
        let source = seed_catalog(tables, 4, databases);
        let owner = database(0);
        // Arrange
        let expected = tables / databases;
        // Act
        let base = source.detached_database_transaction_base(&owner);
        // Assert
        assert_eq!(base.registered_collection_count(), expected);
        assert_eq!(base.list_databases().len(), databases);
        assert!(base.get_schema(FIRST_TABLE).is_some());
        assert!(base.get_schema(OTHER_TABLE).is_none());
        drop(base);
        measure_observed(runner, case, started, 16, || {
            let snapshot = source.detached_database_transaction_base(black_box(&owner));
            black_box(&snapshot);
            Observation::counts(1, snapshot.registered_collection_count())
        });
    }
}

fn delta(runner: &mut CassieStressRunner) {
    for (scale, tables, databases) in [("32-own-delta", 32, 2), ("256-own-delta", 256, 16)] {
        let case = case(
            "catalog_snapshot_delta",
            scale,
            tables,
            OperationUnit::Batch,
        )
        .parameter("databases", databases.to_string());
        if !runner.is_enabled(&case) {
            continue;
        }
        let started = Instant::now();
        let initial = seed_catalog(tables, 4, databases);
        let base = initial.detached_transaction_snapshot();
        register_table(&base, NEW_OTHER_TABLE, 10_000, 4);
        let overlay = base.detached_transaction_snapshot();
        register_table(&overlay, NEW_OWNER_TABLE, 10_001, 4);
        overlay
            .unregister_collection(FIRST_TABLE)
            .expect("remove one staged table");
        overlay.add_collection_field(OTHER_TABLE, "new_payload".to_owned(), DataType::Text);
        should_retain_only_transaction_changes(&initial, &base, &overlay, tables);
        let controls = controls(usize::MAX);
        measure_observed(runner, case, started, 8, || {
            let owner = initial
                .snapshot_with_delta(black_box(&base), black_box(&overlay), &controls)
                .expect("catalog delta");
            black_box(&owner);
            let records = owner.catalog().registered_collection_count();
            drop(owner);
            assert_eq!(controls.current_query_memory_bytes(), 0);
            Observation::counts(1, records).peak(controls.peak_query_memory_bytes())
        });
    }
}

fn should_retain_only_transaction_changes(
    initial: &Catalog,
    base: &Catalog,
    overlay: &Catalog,
    tables: usize,
) {
    // Arrange
    let controls = controls(usize::MAX);
    // Act
    let owner = initial
        .snapshot_with_delta(base, overlay, &controls)
        .expect("catalog delta");
    let actual = owner.catalog();
    // Assert
    assert_eq!(actual.registered_collection_count(), tables);
    assert!(!actual.exists(FIRST_TABLE));
    assert!(!actual.exists(NEW_OTHER_TABLE));
    assert!(actual.exists(NEW_OWNER_TABLE));
    assert_eq!(
        actual.field_type(OTHER_TABLE, "new_payload"),
        Some(DataType::Text)
    );
    assert_eq!(
        controls.current_query_memory_bytes(),
        owner.accounted_bytes()
    );
    drop(owner);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

fn compare(runner: &mut CassieStressRunner) {
    for (scale, name, equal) in [
        ("256-other-db", OTHER_TABLE, true),
        ("256-owner-change", FIRST_TABLE, false),
    ] {
        let case = case(
            "catalog_snapshot_compare",
            scale,
            256,
            OperationUnit::Comparison,
        );
        if !runner.is_enabled(&case) {
            continue;
        }
        let started = Instant::now();
        let live = seed_catalog(256, 4, 16);
        let base = live.detached_database_transaction_base(&database(0));
        live.add_collection_field(name, "new_payload".to_owned(), DataType::Text);
        let controls = controls(usize::MAX);
        // Arrange
        let expected = equal;
        // Act
        let match_shared = live
            .matches_database_transaction_metadata(&base, DATABASE, true, &controls)
            .expect("compare metadata");
        // Assert
        assert_eq!(match_shared, expected);
        measure_observed(runner, case, started, 16, || {
            let equal = live
                .matches_database_transaction_metadata(black_box(&base), DATABASE, true, &controls)
                .expect("compare metadata");
            Observation::counts(1, usize::from(black_box(equal)))
        });
    }
}

fn rebase(runner: &mut CassieStressRunner) {
    const PENDING_OID: u32 = 0x4000_0101;
    for (scale, published_oid) in [
        ("32-disjoint", 0x4000_0202),
        ("32-duplicate-oid", PENDING_OID),
    ] {
        let case = case(
            "catalog_snapshot_rebase",
            scale,
            32,
            OperationUnit::Comparison,
        );
        if !runner.is_enabled(&case) {
            continue;
        }
        let started = Instant::now();
        let live = seed_catalog(32, 4, 2);
        let owner = database(0);
        let base = live.detached_database_transaction_base(&owner);
        let staged = live.detached_transaction_snapshot_at(base.version());
        register_table(&staged, NEW_OWNER_TABLE, 10_001, 4);
        staged.register_index(scalar_index(
            NEW_OWNER_TABLE,
            "pending_idx",
            "field_000",
            PENDING_OID,
        ));
        register_table(&live, DIFFERENT_OWNER_TABLE, 10_002, 4);
        live.register_index(scalar_index(
            DIFFERENT_OWNER_TABLE,
            "published_idx",
            "field_000",
            published_oid,
        ));
        let controls = controls(usize::MAX);
        // Arrange
        let expected = published_oid != PENDING_OID;
        // Act
        let verdict = live
            .can_rebase_table_publication(&base, &staged, &owner, &[], &controls)
            .expect("rebase verdict");
        // Assert
        assert_eq!(verdict, expected);
        assert_eq!(controls.current_query_memory_bytes(), 0);
        measure_observed(runner, case, started, 16, || {
            let verdict = live
                .can_rebase_table_publication(black_box(&base), &staged, &owner, &[], &controls)
                .expect("rebase verdict");
            assert_eq!(controls.current_query_memory_bytes(), 0);
            Observation::counts(1, usize::from(black_box(verdict)))
                .peak(controls.peak_query_memory_bytes())
        });
    }
}

fn schema_clone(runner: &mut CassieStressRunner) {
    for (scale, fields) in [("8-fields", 8), ("128-fields", 128)] {
        let case = case(
            "catalog_schema_clone",
            scale,
            fields,
            OperationUnit::Operation,
        );
        if !runner.is_enabled(&case) {
            continue;
        }
        let started = Instant::now();
        let catalog = seed_catalog(2, fields, 2);
        let controls = controls(usize::MAX);
        should_clone_every_schema_field_with_one_lease(&catalog, &controls, fields);
        measure_observed(runner, case, started, 32, || {
            let (schema, lease) = catalog
                .clone_schema_with_controls(black_box(FIRST_TABLE), &controls)
                .expect("clone");
            let cardinality = black_box(schema.expect("table schema")).fields.len();
            drop(lease);
            assert_eq!(controls.current_query_memory_bytes(), 0);
            Observation::counts(1, cardinality).peak(controls.peak_query_memory_bytes())
        });
    }
}

fn should_clone_every_schema_field_with_one_lease(
    catalog: &Catalog,
    controls: &QueryExecutionControls,
    fields: usize,
) {
    // Arrange
    let names = (0..fields).map(|index| format!("field_{index:03}"));
    // Act
    let (schema, lease) = catalog
        .clone_schema_with_controls(FIRST_TABLE, controls)
        .expect("clone");
    let schema = schema.expect("schema");
    let lease = lease.expect("charged schema");
    // Assert
    assert_eq!(schema.collection, FIRST_TABLE);
    assert_eq!(schema.fields.len(), fields);
    assert!(schema
        .fields
        .iter()
        .zip(names)
        .all(|(field, name)| field.name == name));
    assert_eq!(controls.current_query_memory_bytes(), lease.bytes());
    drop(schema);
    drop(lease);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}
