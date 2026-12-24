use std::collections::HashMap;
use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_catalog::catalog::function_resolution::functions_for_scope;
use cassie_catalog::catalog::{Catalog, FunctionArgMeta, FunctionMeta, Volatility};
use cassie_catalog::object_identity::ObjectScope;
use cassie_catalog::LookupScope;
use cassie_core::types::{DataType, ObjectIdKind, ObjectIdentifierError};

use super::{case, count, database, measure_observed, register_table, Observation, DATABASE};

const FIRST_USER_OID: u32 = 16_384;
const PG_CLASS_OID: u32 = 1_259;

type RoutineExpectation = (
    ObjectIdKind,
    &'static str,
    Result<Option<u32>, &'static str>,
);

pub(super) fn measure(runner: &mut CassieStressRunner) {
    relations(runner);
    routines(runner);
}

fn scope<'a>(catalog: &'a Catalog, path: &'a [String]) -> ObjectScope<'a> {
    ObjectScope::new(
        catalog,
        LookupScope {
            database: DATABASE,
            search_path: path,
            enforce_database_scope: true,
        },
    )
}

fn user_oid(id: u32) -> u32 {
    FIRST_USER_OID + id
}

fn relation_catalog(tables: usize, databases: usize) -> Catalog {
    let catalog = Catalog::new();
    for index in 0..databases {
        catalog.register_database_metadata(database(index));
    }
    for (index, (schema, name)) in [
        ("early", "item"),
        ("late", "item"),
        ("late", "late_item"),
        ("early", "pg_class"),
        ("early", "Quoted Item"),
    ]
    .into_iter()
    .enumerate()
    {
        let qualified = if index == 4 {
            format!("{DATABASE}.{schema}.\"{name}\"")
        } else {
            format!("{DATABASE}.{schema}.{name}")
        };
        register_table(&catalog, &qualified, count(index) + 1, 2);
    }
    for index in 5..tables {
        let database = index % databases;
        register_table(
            &catalog,
            &format!("db_{database:02}.noise.filler_{index:04}"),
            count(index) + 1,
            2,
        );
    }
    catalog
}

fn relations(runner: &mut CassieStressRunner) {
    for (scale, tables, databases, gaps, explicit) in [
        ("32-implicit", 32, 2, 0, false),
        ("512-long-path", 512, 16, 8, false),
        ("512-explicit", 512, 16, 8, true),
    ] {
        let case = case(
            "catalog_relation_identity_batch",
            scale,
            tables,
            OperationUnit::Lookup,
        )
        .parameter("databases", databases.to_string())
        .parameter("explicit_catalog", explicit.to_string())
        .parameter(
            "path_entries",
            (gaps + 2 + usize::from(explicit)).to_string(),
        );
        if !runner.is_enabled(&case) {
            continue;
        }
        let started = Instant::now();
        let catalog = relation_catalog(tables, databases);
        let mut path = vec!["early".to_owned()];
        if explicit {
            path.push("PG_Catalog".to_owned());
        }
        path.extend((0..gaps).map(|index| format!("gap_{index:02}")));
        path.push("late".to_owned());
        let scope = scope(&catalog, &path);
        let inputs = [
            ("item", Some(user_oid(1))),
            ("late.item", Some(user_oid(2))),
            ("late_item", Some(user_oid(3))),
            (
                "pg_class",
                Some(if explicit { user_oid(4) } else { PG_CLASS_OID }),
            ),
            ("pg_catalog.pg_class", Some(PG_CLASS_OID)),
            ("\"Quoted Item\"", Some(user_oid(5))),
            ("unknown", None),
        ];
        should_resolve_relation_batch_in_path_order(&scope, &inputs);
        measure_observed(runner, case, started, 8, || {
            let mut found = 0;
            for &(name, _) in &inputs {
                let oid = scope
                    .resolve(ObjectIdKind::RegClass, black_box(name))
                    .expect("relation name");
                found += usize::from(black_box(oid).is_some());
            }
            Observation::counts(inputs.len(), found)
        });
    }

    for (scale, tables, databases) in [("32-labels", 32, 2), ("512-labels", 512, 16)] {
        let case = case(
            "catalog_relation_label_batch",
            scale,
            tables,
            OperationUnit::Lookup,
        )
        .parameter("databases", databases.to_string());
        if !runner.is_enabled(&case) {
            continue;
        }
        let started = Instant::now();
        let catalog = relation_catalog(tables, databases);
        let path = ["early", "late"].map(str::to_owned);
        let scope = scope(&catalog, &path);
        let expected = [
            (user_oid(1), "item"),
            (user_oid(2), "late.item"),
            (user_oid(4), "early.pg_class"),
            (user_oid(5), "\"Quoted Item\""),
            (PG_CLASS_OID, "pg_class"),
        ];
        should_label_shadowed_relations_with_their_schema(&scope, &expected);
        measure_observed(runner, case, started, 8, || {
            for &(oid, _) in &expected {
                black_box(scope.label(ObjectIdKind::RegClass, black_box(oid)));
            }
            Observation::counts(expected.len(), expected.len())
        });
    }
}

fn should_resolve_relation_batch_in_path_order(
    scope: &ObjectScope<'_>,
    expected: &[(&str, Option<u32>)],
) {
    // Arrange
    let relations = expected.iter().map(|&(name, _)| name);
    // Act
    let actual = relations.map(|name| {
        scope
            .resolve(ObjectIdKind::RegClass, name)
            .expect("relation name")
    });
    // Assert
    assert!(actual.eq(expected.iter().map(|&(_, oid)| oid)));
}

fn should_label_shadowed_relations_with_their_schema(
    scope: &ObjectScope<'_>,
    expected: &[(u32, &str)],
) {
    // Arrange
    let oids = expected.iter().map(|&(oid, _)| oid);
    // Act
    let actual = oids.map(|oid| scope.label(ObjectIdKind::RegClass, oid));
    // Assert
    assert!(actual.eq(expected.iter().map(|&(_, label)| label)));
}

fn function(name: String, object_id: u64, data_type: DataType) -> FunctionMeta {
    FunctionMeta {
        definition_semantics_version: 0,
        name,
        args: vec![FunctionArgMeta {
            name: "value".to_owned(),
            data_type,
        }],
        return_type: DataType::Int,
        volatility: Volatility::Immutable,
        body: "1".to_owned(),
        object_id,
    }
}

fn functions(rows: usize, databases: usize) -> Vec<FunctionMeta> {
    let mut functions = vec![
        function(format!("{DATABASE}.early.measure"), 1, DataType::Int),
        function(format!("{DATABASE}.late.measure"), 2, DataType::Int),
        function(format!("{DATABASE}.late.convert"), 3, DataType::Text),
        function(format!("{DATABASE}.early.convert"), 4, DataType::Int),
        function("db_01.early.foreign_function".to_owned(), 5, DataType::Int),
    ];
    functions.extend((5..rows).map(|index| {
        let database = index % databases;
        function(
            format!("db_{database:02}.hidden.filler_{index:04}"),
            count(index) + 1,
            DataType::Int,
        )
    }));
    functions
}

fn routines(runner: &mut CassieStressRunner) {
    for (identity_scale, alias_scale, rows, databases) in [
        ("16-routines-2-databases", "16-aliases-2-databases", 16, 2),
        (
            "128-routines-16-databases",
            "128-aliases-16-databases",
            128,
            16,
        ),
    ] {
        let identity = case(
            "catalog_routine_identity_batch",
            identity_scale,
            rows,
            OperationUnit::Lookup,
        )
        .parameter("databases", databases.to_string());
        let aliases = case(
            "catalog_function_scope_aliases",
            alias_scale,
            rows,
            OperationUnit::Batch,
        )
        .parameter("databases", databases.to_string());
        let path = ["early", "absent", "late"].map(str::to_owned);
        if runner.is_enabled(&identity) {
            let started = Instant::now();
            let catalog = Catalog::new();
            for index in 0..databases {
                catalog.register_database_metadata(database(index));
            }
            for routine in functions(rows, databases) {
                catalog.register_function(routine);
            }
            let scope = scope(&catalog, &path);
            let inputs = [
                (ObjectIdKind::RegProc, "measure", Ok(Some(user_oid(1)))),
                (
                    ObjectIdKind::RegProcedure,
                    "late.measure(integer)",
                    Ok(Some(user_oid(2))),
                ),
                (
                    ObjectIdKind::RegProcedure,
                    "convert(text)",
                    Ok(Some(user_oid(3))),
                ),
                (
                    ObjectIdKind::RegProcedure,
                    "convert(int4)",
                    Ok(Some(user_oid(4))),
                ),
                (ObjectIdKind::RegProc, "convert", Err("42725")),
                (
                    ObjectIdKind::RegProcedure,
                    "foreign_function(integer)",
                    Ok(None),
                ),
            ];
            should_resolve_routine_signatures_and_report_ambiguity(&scope, &inputs);
            measure_observed(runner, identity, started, 8, || {
                let mut found = 0;
                for &(kind, name, _) in &inputs {
                    found += usize::from(
                        black_box(scope.resolve(kind, black_box(name)))
                            .is_ok_and(|oid| oid.is_some()),
                    );
                }
                Observation::counts(inputs.len(), found)
            });
        }
        if runner.is_enabled(&aliases) {
            let started = Instant::now();
            let routines = functions(rows, databases);
            should_build_only_owner_aliases_in_search_path_order(&routines, &path, databases);
            measure_observed(runner, aliases, started, 16, || {
                let visible = functions_for_scope(black_box(&routines), DATABASE, &path, true);
                Observation::counts(1, black_box(visible).len())
            });
        }
    }
}

fn should_resolve_routine_signatures_and_report_ambiguity(
    scope: &ObjectScope<'_>,
    inputs: &[RoutineExpectation],
) {
    // Arrange
    let arguments = inputs.iter().map(|&(kind, name, _)| (kind, name));
    // Act
    let actual = arguments.map(|(kind, name)| {
        scope
            .resolve(kind, name)
            .map_err(|error: ObjectIdentifierError| error.sqlstate())
    });
    // Assert
    assert!(actual.eq(inputs.iter().map(|&(_, _, expected)| expected)));
}

fn should_build_only_owner_aliases_in_search_path_order(
    routines: &[FunctionMeta],
    path: &[String],
    databases: usize,
) {
    // Arrange
    let mut expected = HashMap::new();
    for (schema, name, id) in [
        ("early", "measure", 1),
        ("late", "measure", 2),
        ("late", "convert", 3),
        ("early", "convert", 4),
    ] {
        expected.insert(format!("{DATABASE}.{schema}.{name}"), id);
        expected.insert(format!("{schema}.{name}"), id);
    }
    expected.extend([("measure".to_owned(), 1), ("convert".to_owned(), 4)]);
    for index in (5..routines.len()).filter(|i| i % databases == 0) {
        let id = count(index) + 1;
        expected.insert(format!("{DATABASE}.hidden.filler_{index:04}"), id);
        expected.insert(format!("hidden.filler_{index:04}"), id);
    }
    // Act
    let actual = functions_for_scope(routines, DATABASE, path, true)
        .into_iter()
        .map(|(name, function)| (name, function.object_id))
        .collect::<HashMap<_, _>>();
    // Assert
    assert_eq!(actual, expected);
}
