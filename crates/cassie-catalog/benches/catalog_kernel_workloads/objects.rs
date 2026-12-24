use std::time::Instant;

use cassie_bench_support::stress::CassieStressRunner;
use cassie_catalog::builtin_identity::builtin_identities;
use cassie_catalog::catalog::{Catalog, FunctionArgMeta, FunctionMeta, Volatility};
use cassie_catalog::object_identity::ObjectScope;
use cassie_catalog::LookupScope;
use cassie_core::catalog::CollectionMeta;
use cassie_core::types::{DataType, ObjectIdKind, ObjectIdentifierError};

use super::{lookup, measure_observed, optional_oid, text_evidence, VARIANTS};

type Resolution = Result<Option<u32>, ObjectIdentifierError>;

const DATABASE: &str = "bench";
const USER_OID_OFFSET: u32 = 16_384;
const FIRST_RELATION_ID: u32 = 100;
const LATE_RELATION_ID: u32 = 200;
const SHADOW_RELATION_ID: u32 = 300;
const ROUTINE_ID: u32 = 400;

#[derive(Clone, Copy)]
enum Fixture {
    Relations,
    ForbiddenSchema,
    Routines,
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    relation_resolution(runner);
    relation_labels(runner);
    routines(runner);
}

fn relation_resolution(runner: &mut CassieStressRunner) {
    for workload in [
        "catalog_relation_first_hit",
        "catalog_relation_late_hit",
        "catalog_relation_miss",
        "catalog_relation_qualified",
        "catalog_relation_forbidden",
    ] {
        let fixture = if workload == "catalog_relation_forbidden" {
            Fixture::ForbiddenSchema
        } else {
            Fixture::Relations
        };
        measure_scoped(
            runner,
            workload,
            fixture,
            |i| {
                let first = USER_OID_OFFSET + FIRST_RELATION_ID + i;
                let late = USER_OID_OFFSET + LATE_RELATION_ID + i;
                match workload {
                    "catalog_relation_first_hit" => (format!("item_{i}"), Ok(Some(first))),
                    "catalog_relation_late_hit" => (format!("report_{i}"), Ok(Some(late))),
                    "catalog_relation_miss" => (format!("absent_{i}"), Ok(None)),
                    "catalog_relation_qualified" => {
                        (format!("bench.archive.report_{i}"), Ok(Some(late)))
                    }
                    _ => (
                        format!("archive.report_{i}"),
                        Err(ObjectIdentifierError::PermissionDenied {
                            schema: "archive".to_owned(),
                        }),
                    ),
                }
            },
            |scope, (name, _)| scope.resolve(ObjectIdKind::RegClass, name),
            |(_, expected), actual| assert_eq!(&actual, expected),
            resolution_evidence,
        );
    }
}

fn relation_labels(runner: &mut CassieStressRunner) {
    for (workload, relation, schema) in [
        ("catalog_relation_label_visible", FIRST_RELATION_ID, ""),
        (
            "catalog_relation_label_shadowed",
            SHADOW_RELATION_ID,
            "archive.",
        ),
    ] {
        measure_scoped(
            runner,
            workload,
            Fixture::Relations,
            |i| (USER_OID_OFFSET + relation + i, format!("{schema}item_{i}")),
            |scope, (oid, _)| scope.label(ObjectIdKind::RegClass, *oid),
            |(_, expected), actual| assert_eq!(&actual, expected),
            |actual| text_evidence(&actual),
        );
    }
}

fn routines(runner: &mut CassieStressRunner) {
    for (workload, kind) in [
        ("catalog_routine_signature_hit", ObjectIdKind::RegProcedure),
        ("catalog_routine_signature_miss", ObjectIdKind::RegProcedure),
        ("catalog_routine_ambiguous", ObjectIdKind::RegProc),
    ] {
        measure_scoped(
            runner,
            workload,
            Fixture::Routines,
            |i| match workload {
                "catalog_routine_signature_hit" => (
                    format!("rate_{i}(integer)"),
                    Ok(Some(USER_OID_OFFSET + ROUTINE_ID + i)),
                ),
                "catalog_routine_signature_miss" => (format!("rate_{i}(text)"), Ok(None)),
                _ => {
                    let name = format!("rate_{i}");
                    let error = ObjectIdentifierError::Ambiguous {
                        kind: ObjectIdKind::RegProc,
                        name: name.clone(),
                    };
                    (name, Err(error))
                }
            },
            |scope, (name, _)| scope.resolve(kind, name),
            |(_, expected), actual| assert_eq!(&actual, expected),
            resolution_evidence,
        );
    }
    measure_scoped(
        runner,
        "catalog_routine_signature_label",
        Fixture::Routines,
        |i| {
            (
                USER_OID_OFFSET + ROUTINE_ID + i,
                format!("rate_{i}(integer)"),
            )
        },
        |scope, (oid, _)| scope.label(ObjectIdKind::RegProcedure, *oid),
        |(_, expected), actual| assert_eq!(&actual, expected),
        |actual| text_evidence(&actual),
    );
}

fn measure_scoped<V, O>(
    runner: &mut CassieStressRunner,
    workload: &str,
    fixture: Fixture,
    variant: impl Fn(u32) -> V,
    action: impl Fn(&ObjectScope<'_>, &V) -> O,
    check: impl Fn(&V, O),
    observe: impl Fn(O) -> u64,
) {
    let case = lookup(workload).parameter("search_path_entries", "4");
    if !runner.is_enabled(&case) {
        return;
    }

    let started = Instant::now();
    let catalog = object_catalog(fixture);
    let search_path = ["app", "missing", "pg_catalog", "archive"].map(str::to_owned);
    let scope = LookupScope {
        database: DATABASE,
        search_path: &search_path,
        enforce_database_scope: true,
    };
    let mut scope = ObjectScope::new(&catalog, scope);
    if matches!(fixture, Fixture::ForbiddenSchema) {
        scope = scope.with_unusable_schemas(["archive".to_owned()].into());
    }
    let variants =
        std::array::from_fn(|i| variant(u32::try_from(i).expect("variant index fits u32")));
    for input in &variants {
        check(input, action(&scope, input));
    }
    measure_observed(
        runner,
        case,
        16,
        started,
        &scope,
        &variants,
        |scope, input| observe(action(scope, input)),
    );
}

fn object_catalog(fixture: Fixture) -> Catalog {
    let catalog = Catalog::new();
    catalog.register_database(DATABASE, None);
    let _ = builtin_identities();
    for i in 0..u32::try_from(VARIANTS).expect("variant count fits u32") {
        if matches!(fixture, Fixture::Routines) {
            register_routine(&catalog, "app", i, DataType::Int, ROUTINE_ID + i);
            register_routine(
                &catalog,
                "archive",
                i,
                DataType::BigInt,
                ROUTINE_ID + 100 + i,
            );
        } else {
            register_relation(&catalog, "app", &format!("item_{i}"), FIRST_RELATION_ID + i);
            register_relation(
                &catalog,
                "archive",
                &format!("report_{i}"),
                LATE_RELATION_ID + i,
            );
            register_relation(
                &catalog,
                "archive",
                &format!("item_{i}"),
                SHADOW_RELATION_ID + i,
            );
        }
    }
    catalog
}

fn register_relation(catalog: &Catalog, schema: &str, name: &str, id: u32) {
    let mut relation = CollectionMeta::new(format!("{DATABASE}.{schema}.{name}"), None);
    relation.storage_id = u64::from(id);
    catalog.register_collection_meta_with_constraints(relation, Vec::new(), Vec::new());
}

fn register_routine(catalog: &Catalog, schema: &str, variant: u32, data_type: DataType, id: u32) {
    catalog.register_function(FunctionMeta {
        definition_semantics_version: 0,
        name: format!("{DATABASE}.{schema}.rate_{variant}"),
        args: vec![FunctionArgMeta {
            name: "x".to_owned(),
            data_type,
        }],
        return_type: DataType::Int,
        volatility: Volatility::Immutable,
        body: "1".to_owned(),
        object_id: u64::from(id),
    });
}

fn resolution_evidence(result: Resolution) -> u64 {
    match result {
        Ok(oid) => optional_oid(oid),
        Err(ObjectIdentifierError::Ambiguous { name, .. }) => text_evidence(&name),
        Err(ObjectIdentifierError::PermissionDenied { schema }) => text_evidence(&schema),
        Err(error) => panic!("unexpected resolution error: {error}"),
    }
}
