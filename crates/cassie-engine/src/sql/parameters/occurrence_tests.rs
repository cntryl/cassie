//! Qualification of the new occurrence and phase owners on real shared controls.

use std::mem::size_of;
use std::time::Instant;

use crate::catalog::Catalog;
use crate::config::CassieRuntimeLimits;
use crate::sql::parse_statement;
use cassie_runtime::controls::QueryExecutionControls;

use super::{checked_parse_parameter_types, ParameterAdmissionError};

fn controls(budget: usize) -> QueryExecutionControls {
    QueryExecutionControls::from_limits(
        &CassieRuntimeLimits {
            query_memory_budget_bytes: budget,
            query_timeout_ms: 0,
            ..CassieRuntimeLimits::default()
        },
        Instant::now(),
    )
}

#[test]
fn should_admit_embedded_integer_carriers_given_bounded_values_when_wire_int8_is_still_rejected() {
    // Arrange
    let statement = parse_statement("SELECT split_part($1,$2,$3)").expect("split_part");
    let catalog = Catalog::new();
    let controls = controls(1_048_576);
    let values = [
        crate::types::Value::String("a,b".into()),
        crate::types::Value::String(",".into()),
        crate::types::Value::Int64(2),
    ];

    // Act
    let embedded = super::checked_parameter_types_in_scope(
        &statement,
        super::PrivateParameterTypeInput::Embedded {
            effective: &[25, 25, 20],
            values: &values,
        },
        &catalog,
        &controls,
        None,
    );
    let wire = checked_parse_parameter_types(&statement, &[25, 25, 20], &catalog, &controls);

    // Assert
    let embedded = embedded.expect("existing untyped embedded integer carrier remains usable");
    assert_eq!(embedded.types(), [25, 25, 20]);
    let Err(ParameterAdmissionError::Semantic(diagnostic)) = wire else {
        panic!("wire int8 cannot bind an int4-only overload");
    };
    assert_eq!(diagnostic.code(), "42883");
    drop(embedded);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_infer_boolean_aggregate_parameters_given_unknown_wire_oids_when_inputs_are_resolved() {
    // Arrange
    let catalog = Catalog::new();
    let statements = [
        "SELECT BOOL_AND($1)",
        "SELECT BOOL_OR($1)",
        "SELECT EVERY($1)",
        "SELECT COALESCE(pg_catalog.bool_and($1), FALSE)",
    ];

    // Act
    for sql in statements {
        let statement = parse_statement(sql).expect("Boolean aggregate syntax");
        let controls = controls(1_024 * 1_024);
        let admitted = checked_parse_parameter_types(&statement, &[0], &catalog, &controls)
            .expect("fixed Boolean input signature");

        // Assert
        assert_eq!(admitted.types(), [16], "{sql}");
        drop(admitted);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

#[test]
fn should_reject_boolean_aggregate_overloads_given_known_non_boolean_oids_when_parse_is_admitted() {
    // Arrange
    let catalog = Catalog::new();
    let statements = [
        ("SELECT BOOL_AND(1)", vec![]),
        ("SELECT BOOL_OR($1)", vec![23]),
        ("SELECT EVERY(CAST(NULL AS TEXT))", vec![]),
        ("SELECT BOOL_AND()", vec![]),
        ("SELECT BOOL_OR(*)", vec![]),
        ("SELECT EVERY(TRUE, FALSE)", vec![]),
    ];

    // Act
    for (sql, supplied) in statements {
        let statement = parse_statement(sql).expect("call syntax precedes overload resolution");
        let controls = controls(1_024 * 1_024);
        let result = checked_parse_parameter_types(&statement, &supplied, &catalog, &controls);

        // Assert
        let Err(ParameterAdmissionError::Semantic(diagnostic)) = result else {
            panic!("undefined aggregate overload must fail during Parse: {sql}");
        };
        assert_eq!(diagnostic.code(), "42883", "{sql}");
        let message = diagnostic.message();
        assert!(message.capacity() >= message.len());
        assert!(diagnostic.message_capacity() >= message.len());
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

#[test]
fn should_reject_non_boolean_filters_given_typed_nulls_and_parameters_when_parse_is_admitted() {
    // Arrange
    let catalog = Catalog::new();
    let cases = [
        ("SELECT COUNT(*) FILTER (WHERE CAST(NULL AS INT))", vec![]),
        (
            "SELECT BOOL_AND(TRUE) FILTER (WHERE CAST(NULL AS TEXT))",
            vec![],
        ),
        ("SELECT SUM(1) FILTER (WHERE CAST(NULL AS FLOAT8))", vec![]),
        ("SELECT COUNT(*) FILTER (WHERE $1)", vec![23]),
    ];

    // Act
    for (sql, supplied) in cases {
        let statement = parse_statement(sql).expect("valid FILTER grammar");
        let controls = controls(1_024 * 1_024);
        let result = checked_parse_parameter_types(&statement, &supplied, &catalog, &controls);

        // Assert
        let Err(ParameterAdmissionError::Semantic(diagnostic)) = result else {
            panic!("non-Boolean FILTER must fail during Parse: {sql}");
        };
        assert_eq!(diagnostic.code(), "42804", "{sql}");
        assert!(diagnostic.message().contains("FILTER"), "{sql}");
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

#[test]
fn should_preserve_boolean_filters_given_nulls_and_unknown_parameters_when_parse_is_admitted() {
    // Arrange
    let catalog = Catalog::new();
    let cases = [
        ("SELECT COUNT(*) FILTER (WHERE NULL)", vec![], vec![]),
        (
            "SELECT COUNT(*) FILTER (WHERE CAST(NULL AS BOOLEAN))",
            vec![],
            vec![],
        ),
        ("SELECT BOOL_AND(TRUE) FILTER (WHERE TRUE)", vec![], vec![]),
        ("SELECT COUNT(*) FILTER (WHERE $1)", vec![0], vec![16]),
    ];

    // Act
    for (sql, supplied, expected) in cases {
        let statement = parse_statement(sql).expect("valid FILTER grammar");
        let controls = controls(1_024 * 1_024);
        let admitted = checked_parse_parameter_types(&statement, &supplied, &catalog, &controls)
            .expect("Boolean or untyped NULL FILTER is valid");

        // Assert
        assert_eq!(admitted.types(), expected, "{sql}");
        drop(admitted);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}

#[test]
fn should_bound_repeated_parameter_occurrences_on_shared_controls() {
    // Arrange
    let wide = parse_statement(&format!(
        "SELECT {}",
        std::iter::repeat_n("$1", 512)
            .collect::<Vec<_>>()
            .join(", ")
    ))
    .expect("512 admitted projection columns");
    let narrow = parse_statement("SELECT $1").expect("one occurrence");
    let catalog = Catalog::new();
    let narrow_controls = controls(1_024 * 1_024);
    let narrow_result = checked_parse_parameter_types(&narrow, &[23], &catalog, &narrow_controls)
        .expect("narrow control");
    let narrow_oids = narrow_result.types().to_vec();
    let narrow_peak = narrow_controls.peak_query_memory_bytes();
    let narrow_retained = narrow_controls.current_query_memory_bytes();
    drop(narrow_result);
    let narrow_released = narrow_controls.current_query_memory_bytes();
    let wide_controls = controls(1_024 * 1_024);
    let limited = controls(narrow_peak);
    // Act
    let wide_result = checked_parse_parameter_types(&wide, &[23], &catalog, &wide_controls)
        .expect("wide control");
    let wide_oids = wide_result.types().to_vec();
    let wide_peak = wide_controls.peak_query_memory_bytes();
    let wide_retained = wide_controls.current_query_memory_bytes();
    drop(wide_result);
    let wide_released = wide_controls.current_query_memory_bytes();
    let denied = checked_parse_parameter_types(&wide, &[23], &catalog, &limited);
    let denied_peak = limited.peak_query_memory_bytes();
    let denied_released = limited.current_query_memory_bytes();
    let reuse = limited
        .reserve_query_memory(narrow_peak)
        .expect("reuse whole denied budget");
    drop(reuse);
    let again = checked_parse_parameter_types(&wide, &[23], &catalog, &wide_controls)
        .expect("denial does not poison shared state");
    let again_oids = again.types().to_vec();
    drop(again);
    // Assert
    assert_eq!(narrow_oids, [23]);
    assert_eq!(wide_oids, [23]);
    assert_eq!(again_oids, [23]);
    assert_eq!(narrow_retained, size_of::<i32>());
    assert_eq!(wide_retained, size_of::<i32>());
    assert!(wide_peak > narrow_peak);
    assert!(matches!(denied, Err(ParameterAdmissionError::Memory(_))));
    assert!(denied_peak <= narrow_peak);
    assert_eq!((narrow_released, wide_released, denied_released), (0, 0, 0));
    assert_eq!(limited.current_query_memory_bytes(), 0);
    assert_eq!(wide_controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_copy_invalid_boolean_literal_only_under_query_memory_admission() {
    // Arrange
    let catalog = Catalog::new();
    let valid = parse_statement("SELECT $1 = 'true'").expect("valid Boolean comparison");
    let baseline_controls = controls(1_024 * 1_024);
    let valid_result = checked_parse_parameter_types(&valid, &[16], &catalog, &baseline_controls)
        .expect("valid Boolean input");
    let baseline_peak = baseline_controls.peak_query_memory_bytes();
    drop(valid_result);
    assert_eq!(baseline_controls.current_query_memory_bytes(), 0);

    let input = "x".repeat(8 * 1_024);
    let sql = format!("SELECT $1 = '{input}'");
    let invalid = parse_statement(&sql).expect("invalid Boolean comparison syntax");
    let generous = controls(1_024 * 1_024);
    let constrained = controls(baseline_peak + 512);
    // Act
    let result = checked_parse_parameter_types(&invalid, &[16], &catalog, &generous);
    let peak = generous.peak_query_memory_bytes();
    let constrained_result = checked_parse_parameter_types(&invalid, &[16], &catalog, &constrained);
    let constrained_peak = constrained.peak_query_memory_bytes();
    // Assert
    assert!(matches!(
        &result,
        Err(ParameterAdmissionError::InvalidBooleanLiteral { input: actual, .. })
            if actual == &input
    ));
    assert!(peak > baseline_peak);
    assert!(generous.current_query_memory_bytes() >= input.len());
    drop(result);
    assert!(matches!(
        &constrained_result,
        Err(ParameterAdmissionError::Memory(_))
    ));
    assert!(constrained_peak <= baseline_peak + 512);
    assert_eq!(generous.current_query_memory_bytes(), 0);
    drop(constrained_result);
    assert_eq!(constrained.current_query_memory_bytes(), 0);
}

#[test]
fn should_bound_diagnostic_formatting_by_source_derived_capacities() {
    // Arrange
    use super::diagnostics::{BooleanConstruct, ParameterSemanticDiagnostic};
    let diagnostics = [
        ParameterSemanticDiagnostic::Inconsistent {
            slot: 268_435_454,
            previous: 16,
            requested: 25,
        },
        ParameterSemanticDiagnostic::Indeterminate { slot: 268_435_454 },
        ParameterSemanticDiagnostic::Indeterminate { slot: usize::MAX },
        ParameterSemanticDiagnostic::BooleanOperand {
            construct: BooleanConstruct::Where,
            actual: 1043,
        },
        ParameterSemanticDiagnostic::ValuesWidth,
        ParameterSemanticDiagnostic::ValuesTypes {
            left: 23,
            right: 25,
        },
        ParameterSemanticDiagnostic::DistinctAggregateOrder,
        ParameterSemanticDiagnostic::MissingEquality { actual: 114 },
        ParameterSemanticDiagnostic::UndefinedFunction {
            function: "bool_and",
            argument_count: 1,
            actual: Some(100_002),
        },
        ParameterSemanticDiagnostic::UndefinedFunction {
            function: "bool_and",
            argument_count: 1,
            actual: Some(132_767),
        },
    ];
    // Act
    let formatted = diagnostics.map(|diagnostic| {
        let mut message = String::with_capacity(diagnostic.message_capacity());
        diagnostic
            .write_message(&mut message)
            .expect("bounded message formatting");
        let mut detail = diagnostic.detail_capacity().map(String::with_capacity);
        if let Some(detail) = &mut detail {
            diagnostic
                .write_detail(detail)
                .expect("bounded detail formatting");
        }
        (diagnostic, message, detail)
    });
    // Assert
    for (diagnostic, message, detail) in formatted {
        assert!(message.len() <= diagnostic.message_capacity());
        assert_eq!(message, diagnostic.message());
        assert_eq!(detail, diagnostic.detail());
        if let Some(detail) = detail {
            assert_eq!(
                detail.len(),
                diagnostic.detail_capacity().expect("detail bound")
            );
        }
    }
}

#[test]
fn should_preserve_legacy_conflicts_for_operator_inferred_slots() {
    // Arrange
    let statements = [
        "SELECT 1 WHERE ($1 AND TRUE) AND ($1 = 1)",
        "SELECT 1 WHERE ($1 = 1) AND ($1 AND TRUE)",
    ];
    let catalog = Catalog::new();
    let controls = controls(1_024 * 1_024);

    // Act
    let outcomes = statements.map(|sql| {
        let parsed = parse_statement(sql).expect("existing mixed-context syntax");
        [0, 705].map(|oid| {
            let result = checked_parse_parameter_types(&parsed, &[oid], &catalog, &controls);
            let released = controls.current_query_memory_bytes();
            (result, released)
        })
    });

    // Assert
    for outcomes in outcomes {
        for (result, released) in outcomes {
            let error = result.expect_err("retain the legacy mixed-context conflict");
            assert!(matches!(
                error,
                ParameterAdmissionError::LegacyConflict(ref message)
                    if message == "parameter $1 has incompatible boolean and numeric contexts"
            ));
            assert_eq!(released, 0);
        }
    }
    assert!(controls.peak_query_memory_bytes() > 0);
}

#[test]
fn should_preserve_operator_inferred_metadata_before_target_finalization() {
    // Arrange
    let statements = [
        "SELECT $1, $1 = 1",
        "SELECT $1, $1 + 1",
        "SELECT $1 IS NULL, $1 + 1",
    ];
    let catalog = Catalog::new();
    let controls = controls(1_024 * 1_024);

    // Act
    let outcomes = statements.map(|sql| {
        let parsed = parse_statement(sql).expect("existing operator syntax");
        let admitted = checked_parse_parameter_types(&parsed, &[0], &catalog, &controls)
            .expect("retain contextual operator inference");
        let oids = admitted.types().to_vec();
        let retained = controls.current_query_memory_bytes();
        drop(admitted);
        (oids, retained, controls.current_query_memory_bytes())
    });

    // Assert
    for (oids, retained, released) in outcomes {
        assert_eq!(oids, [23]);
        assert_eq!(retained, size_of::<i32>());
        assert_eq!(released, 0);
    }
}

#[test]
fn should_preserve_selected_diagnostics_on_independent_parameter_slots() {
    // Arrange
    let cases = [
        (
            "SELECT 1 WHERE ($1 = 1) AND ($1 AND TRUE)",
            vec![23],
            "42804",
        ),
        ("SELECT 1 WHERE ($1 = 1) AND $2", vec![0, 25], "42804"),
        ("SELECT 1 WHERE $2 AND ($1 = 1)", vec![0, 25], "42804"),
        (
            "SELECT 1 FROM (SELECT 1 AS id) AS l JOIN (SELECT 1 AS id) AS r ON $1 = 1 WHERE $2",
            vec![0, 25],
            "42804",
        ),
        (
            "SELECT 1 FROM (SELECT 1 AS id HAVING $1 = 1) AS source WHERE $2",
            vec![0, 25],
            "42804",
        ),
        ("SELECT $1 = 1, $2, CAST($2 AS INT)", vec![0, 0], "42P08"),
    ];
    let catalog = Catalog::new();
    let controls = controls(1_024 * 1_024);

    // Act
    let outcomes = cases.map(|(sql, provided, expected)| {
        let parsed = parse_statement(sql).expect("selected sibling syntax");
        let result = checked_parse_parameter_types(&parsed, &provided, &catalog, &controls);
        (result, expected, controls.current_query_memory_bytes())
    });

    // Assert
    for (result, expected, released) in outcomes {
        let error = result.expect_err("selected diagnostics remain local to their slot");
        let ParameterAdmissionError::Semantic(diagnostic) = error else {
            panic!("selected semantic diagnostic required: {error:?}");
        };
        assert_eq!(diagnostic.code(), expected);
        assert_eq!(released, 0);
    }
}

#[test]
fn should_preserve_legacy_arithmetic_predicate_admission() {
    // Arrange
    let statement = parse_statement("SELECT 1 AS value WHERE $1 + 1")
        .expect("existing arithmetic predicate syntax");
    let catalog = Catalog::new();
    let controls = controls(1_024 * 1_024);

    // Act
    let outcomes = [0, 23].map(|provided| {
        let result = checked_parse_parameter_types(&statement, &[provided], &catalog, &controls)
            .map(|admitted| {
                let oids = admitted.types().to_vec();
                let retained = controls.current_query_memory_bytes();
                drop(admitted);
                (oids, retained)
            });
        (provided, result, controls.current_query_memory_bytes())
    });

    // Assert
    for (provided, outcome, released) in outcomes {
        let (oids, retained) = outcome.unwrap_or_else(|error| {
            panic!("OID {provided}: preserve legacy Parse admission before Describe: {error:?}")
        });
        assert_eq!(oids, [23]);
        assert_eq!(retained, size_of::<i32>());
        assert_eq!(released, 0);
    }
}

#[test]
fn should_preserve_standard_array_case_parameter_identities() {
    // Arrange
    let statement =
        parse_statement("SELECT CASE WHEN TRUE THEN $1 ELSE CAST(NULL AS INT[]) END AS value")
            .expect("existing CASE array syntax");
    let catalog = Catalog::new();
    let controls = controls(1_024 * 1_024);

    // Act
    let checked = [0, 705].map(|provided| {
        let result = checked_parse_parameter_types(&statement, &[provided], &catalog, &controls)
            .map(|admitted| {
                let oids = admitted.types().to_vec();
                let retained = controls.current_query_memory_bytes();
                drop(admitted);
                (oids, retained)
            });
        (provided, result, controls.current_query_memory_bytes())
    });
    let public = [vec![], vec![705], vec![0]]
        .map(|provided| super::parameter_type_oids_with_catalog(&statement, &provided, &catalog));

    // Assert
    for (provided, outcome, released) in checked {
        let (oids, retained) = outcome.unwrap_or_else(|error| {
            panic!("OID {provided}: preserve legacy CASE parameter identity: {error:?}")
        });
        assert_eq!(oids, [1_007]);
        assert_eq!(retained, size_of::<i32>());
        assert_eq!(released, 0);
    }
    assert_eq!(public, [vec![1_007], vec![1_007], vec![0]]);
}

fn source_local_column_cases() -> [(&'static str, Vec<i32>, Vec<i32>); 15] {
    [
        ("SELECT COALESCE(postgres.public.fold_scope_bool.flag, $1) FROM postgres.public.fold_scope_bool", vec![705], vec![16]),
        ("SELECT COALESCE(public.fold_scope_bool.flag, $1) FROM postgres.public.fold_scope_bool", vec![705], vec![16]),
        ("SELECT COALESCE(fold_scope_bool.flag, $1) FROM postgres.public.fold_scope_bool", vec![705], vec![16]),
        ("SELECT COALESCE(postgres.public.fold_scope_int.flag, $1) FROM postgres.public.fold_scope_int", vec![705], vec![23]),
        ("SELECT COALESCE(public.fold_scope_int.flag, $1) FROM postgres.public.fold_scope_int", vec![705], vec![23]),
        ("SELECT COALESCE(fold_scope_int.flag, $1) FROM postgres.public.fold_scope_int", vec![705], vec![23]),
        ("SELECT COALESCE(o.flag, $1) FROM postgres.public.fold_scope_bool AS o JOIN postgres.public.fold_scope_int AS i ON TRUE", vec![705], vec![16]),
        ("SELECT COALESCE(i.flag, $1) FROM postgres.public.fold_scope_bool AS o JOIN postgres.public.fold_scope_int AS i ON TRUE", vec![705], vec![23]),
        ("SELECT CASE postgres.public.fold_scope_bool.flag WHEN $1 THEN 1 ELSE 0 END FROM postgres.public.fold_scope_bool", vec![705], vec![16]),
        ("SELECT CASE postgres.public.fold_scope_int.flag WHEN $1 THEN 1 ELSE 0 END FROM postgres.public.fold_scope_int", vec![705], vec![23]),
        ("SELECT COALESCE(\"d\".flag, $1) FROM (SELECT TRUE AS flag) AS \"d\"", vec![705], vec![16]),
        ("SELECT COALESCE(\"D\".flag, $1) FROM (SELECT TRUE AS flag) AS \"D\"", vec![705], vec![16]),
        ("SELECT COALESCE(\"d.d\".flag, $1) FROM (SELECT TRUE AS flag) AS \"d.d\"", vec![705], vec![16]),
        ("SELECT 1 FROM postgres.public.fold_scope_bool JOIN postgres.public.fold_scope_int ON TRUE WHERE fold_scope_bool.flag", vec![], vec![]),
        ("SELECT 1 FROM postgres.public.fold_scope_bool WHERE EXISTS (SELECT 1 FROM postgres.public.fold_scope_int WHERE postgres.public.fold_scope_bool.flag AND TRUE)", vec![], vec![]),
    ]
}

#[test]
fn should_preserve_source_local_column_types_during_parameter_admission() {
    // Arrange
    let catalog = Catalog::new();
    for (name, data_type) in [
        (
            "postgres.public.fold_scope_bool",
            crate::types::DataType::Boolean,
        ),
        (
            "postgres.public.fold_scope_int",
            crate::types::DataType::Int,
        ),
    ] {
        catalog.register_collection(name, vec![("flag".to_string(), data_type)]);
    }
    let controls = controls(1_024 * 1_024);

    // Act
    let outcomes = source_local_column_cases().map(|(sql, provided, expected)| {
        let statement = parse_statement(sql).expect("existing scoped column syntax");
        let outcome = checked_parse_parameter_types(&statement, &provided, &catalog, &controls)
            .map(|admitted| {
                let oids = admitted.types().to_vec();
                drop(admitted);
                oids
            });
        (
            sql,
            outcome,
            expected,
            controls.current_query_memory_bytes(),
        )
    });
    let own_integer = parse_statement(
        "SELECT 1 FROM postgres.public.fold_scope_int WHERE public.fold_scope_int.flag",
    )
    .expect("own qualified integer syntax");
    let rejected = checked_parse_parameter_types(&own_integer, &[], &catalog, &controls);
    let rejected_current = controls.current_query_memory_bytes();

    // Assert
    for (sql, outcome, expected, released) in outcomes {
        assert_eq!(
            outcome.unwrap_or_else(|error| panic!("{sql}: {error:?}")),
            expected
        );
        assert_eq!(released, 0, "{sql}");
    }
    assert!(
        matches!(rejected, Err(ParameterAdmissionError::Semantic(ref diagnostic)) if diagnostic.code() == "42804")
    );
    assert_eq!(rejected_current, 0);
    assert!(controls.peak_query_memory_bytes() > 0);
}

#[test]
fn should_copy_scalar_literal_error_given_budget_when_type_function_is_admitted() {
    // Arrange
    let catalog = Catalog::new();
    let valid = parse_statement("SELECT int4('7')").expect("valid type function");
    let baseline = controls(1_048_576);
    let admitted =
        checked_parse_parameter_types(&valid, &[], &catalog, &baseline).expect("valid input");
    let baseline_peak = baseline.peak_query_memory_bytes();
    drop(admitted);
    let input = "x".repeat(8_192);
    let invalid =
        parse_statement(&format!("SELECT int4('{input}')")).expect("invalid input syntax tree");
    let generous = controls(1_048_576);
    let constrained = controls(baseline_peak + 512);
    // Act
    let result = checked_parse_parameter_types(&invalid, &[], &catalog, &generous);
    let denied = checked_parse_parameter_types(&invalid, &[], &catalog, &constrained);
    // Assert
    assert!(
        matches!(&result, Err(ParameterAdmissionError::InvalidScalarLiteral { input: actual, .. }) if actual == &input)
    );
    assert!(generous.current_query_memory_bytes() >= input.len());
    assert!(matches!(denied, Err(ParameterAdmissionError::Memory(_))));
    assert!(constrained.peak_query_memory_bytes() <= baseline_peak + 512);
    assert_eq!(constrained.current_query_memory_bytes(), 0);
    drop(result);
    assert_eq!(generous.current_query_memory_bytes(), 0);
    assert_eq!(baseline.current_query_memory_bytes(), 0);
}

#[test]
fn should_require_binding_before_publishing_types_given_a_rejected_cast_argument() {
    // Arrange
    let catalog = Catalog::new();
    let parsed = parse_statement("SELECT encode('bad'::INT,1), $1::BOOLEAN").expect("parse");
    let controls = controls(1_048_576);
    // Act
    let prefix = checked_parse_parameter_types(&parsed, &[0, 20], &catalog, &controls)
        .expect("binding boundary");
    let publication = prefix.final_check();
    // Assert
    assert!(prefix.requires_binding());
    assert!(publication.is_err());
    drop(prefix);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_infer_bare_virtual_catalog_columns_without_an_owned_source_map() {
    // Arrange
    let catalog = Catalog::new();
    let statements = [
        "SELECT table_name FROM information_schema.tables WHERE table_name = $1",
        "SELECT table_name FROM information_schema.tables WHERE tables.table_name = $1",
    ]
    .map(|sql| parse_statement(sql).expect("virtual source SQL"));
    let generous = controls(1_048_576);
    let cancellation = cassie_runtime::controls::QueryCancellationHandle::new();
    let canceled_controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancellation.clone(),
    );
    let borrowed = crate::catalog::virtual_views::borrowed_information_schema_tables(
        " INFORMATION_SCHEMA.TABLES ",
    )
    .expect("borrow the supported virtual schema");
    let owned = crate::catalog::virtual_views::schema("information_schema.tables")
        .expect("materialize the supported virtual schema");

    // Act
    let mut observations = Vec::new();
    let mut bare_peak = 0;
    for (index, statement) in statements.iter().enumerate() {
        let crate::sql::QueryStatement::Select(select) = &statement.statement else {
            panic!("SELECT statement");
        };
        let fields = crate::sql::source_field_type_map_with_parameters(
            &select.source,
            &select.ctes,
            &catalog,
            &[0],
        );
        let admitted = checked_parse_parameter_types(statement, &[0], &catalog, &generous)
            .expect("infer virtual field type");
        let oids = admitted.types().to_vec();
        drop(admitted);
        if index == 0 {
            bare_peak = generous.peak_query_memory_bytes();
        }
        observations.push((fields.is_empty(), oids));
    }
    let constrained = controls(bare_peak.checked_sub(1).expect("nonzero inference peak"));
    let denied = checked_parse_parameter_types(&statements[0], &[0], &catalog, &constrained);
    cancellation.cancel();
    let canceled =
        checked_parse_parameter_types(&statements[0], &[0], &catalog, &canceled_controls);

    // Assert
    assert_eq!(borrowed.len(), owned.len());
    for ((borrowed_name, borrowed_type), (owned_name, owned_type)) in borrowed.iter().zip(&owned) {
        assert_eq!(*borrowed_name, owned_name.as_str());
        assert_eq!(borrowed_type, owned_type);
    }
    assert!(borrowed.iter().all(|(name, _)| *name != "no_such_column"));
    assert!(
        crate::catalog::virtual_views::borrowed_information_schema_tables(
            "information_schema.no_such_view"
        )
        .is_none()
    );
    for (map_is_empty, oids) in observations {
        assert!(map_is_empty, "bare virtual metadata must stay borrowed");
        assert_eq!(oids, [25]);
    }
    assert_eq!(generous.current_query_memory_bytes(), 0);
    assert!(matches!(denied, Err(ParameterAdmissionError::Memory(_))));
    assert_eq!(constrained.current_query_memory_bytes(), 0);
    assert!(matches!(canceled, Err(ParameterAdmissionError::Canceled)));
    assert_eq!(canceled_controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_type_parameters_compared_with_enum_columns_by_the_enum_oid() {
    // Arrange
    let catalog = Catalog::new();
    let enum_type = crate::catalog::EnumTypeMeta {
        format_version: crate::catalog::ENUM_TYPE_FORMAT_VERSION,
        database: "postgres".to_owned(),
        name: "postgres.public.state_code".to_owned(),
        object_id: 1,
        array_object_id: 2,
        owner_oid: 10,
        revision: 1,
        members: vec![crate::types::EnumMember {
            member_id: 3,
            label: "open".to_owned(),
            sort_order: 1.0,
            uncommitted: false,
        }],
    };
    let descriptor = enum_type.descriptor();
    let (type_oid, array_oid) = (enum_type.type_oid(), enum_type.array_oid());
    catalog.register_enum_type(enum_type);
    catalog.register_collection(
        "postgres.public.fold_scope_enum",
        vec![
            (
                "st".to_string(),
                crate::types::DataType::Enum(descriptor.clone()),
            ),
            (
                "history".to_string(),
                crate::types::DataType::Array(Box::new(crate::types::DataType::Enum(descriptor))),
            ),
        ],
    );
    let controls = controls(1_024 * 1_024);
    let admitted = |sql: &str| {
        let statement = parse_statement(sql).expect("enum comparison SQL");
        checked_parse_parameter_types(&statement, &[], &catalog, &controls)
            .map(|admitted| admitted.types().to_vec())
            .map_err(|_| "parameter admission rejected the comparison")
    };

    // Act
    let scalar = admitted("SELECT 1 FROM fold_scope_enum WHERE st = $1");
    let array = admitted("SELECT 1 FROM fold_scope_enum WHERE history = $1");

    // Assert
    assert_eq!(scalar, Ok(vec![i32::try_from(type_oid).expect("oid")]));
    assert_eq!(array, Ok(vec![i32::try_from(array_oid).expect("oid")]));
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

fn admitted_types(sql: &str) -> Result<Vec<i32>, &'static str> {
    let catalog = Catalog::new();
    let controls = controls(1_024 * 1_024);
    let statement = parse_statement(sql).expect("catalog introspection SQL");
    checked_parse_parameter_types(&statement, &[], &catalog, &controls)
        .map(|admitted| admitted.types().to_vec())
        .map_err(|_| "parameter admission rejected the catalog query")
}

#[test]
fn should_type_parameters_compared_with_pg_catalog_view_columns() {
    // Arrange
    let cases = [
        ("SELECT typname FROM pg_catalog.pg_type WHERE oid = $1", 26),
        ("SELECT relname FROM pg_catalog.pg_class WHERE oid = $1", 26),
        (
            "SELECT enumlabel FROM pg_catalog.pg_enum WHERE enumtypid = $1 ORDER BY enumsortorder",
            26,
        ),
        (
            "SELECT oid FROM pg_catalog.pg_enum WHERE enumlabel = $1",
            25,
        ),
        ("SELECT typname FROM pg_type WHERE oid = $1", 26),
    ];

    // Act
    let outcomes = cases.map(|(sql, _)| admitted_types(sql));

    // Assert
    for ((sql, expected), outcome) in cases.iter().zip(outcomes) {
        assert_eq!(outcome, Ok(vec![*expected]), "{sql}");
    }
}

#[test]
fn should_type_tokio_postgres_type_introspection_parameters() {
    // Arrange
    let typeinfo = "SELECT t.typname, t.typtype, t.typelem, r.rngsubtype, t.typbasetype, \
                    n.nspname, t.typrelid FROM pg_catalog.pg_type t \
                    LEFT OUTER JOIN pg_catalog.pg_range r ON r.rngtypid = t.oid \
                    INNER JOIN pg_catalog.pg_namespace n ON t.typnamespace = n.oid \
                    WHERE t.oid = $1";
    let typeinfo_fallback = "SELECT t.typname, t.typtype, t.typelem, NULL::OID, t.typbasetype, \
                             n.nspname, t.typrelid FROM pg_catalog.pg_type t \
                             INNER JOIN pg_catalog.pg_namespace n ON t.typnamespace = n.oid \
                             WHERE t.oid = $1";
    let composite = "SELECT attname, atttypid FROM pg_catalog.pg_attribute \
                     WHERE attrelid = $1 AND NOT attisdropped AND attnum > 0 ORDER BY attnum";

    // Act
    let outcomes = [typeinfo, typeinfo_fallback, composite].map(admitted_types);

    // Assert
    assert_eq!(outcomes[0], Ok(vec![26]));
    assert_eq!(outcomes[1], Ok(vec![26]));
    assert_eq!(outcomes[2], Ok(vec![26]));
}
