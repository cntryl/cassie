use super::*;
use crate::executor::batch::BatchRow;

#[test]
fn should_filter_integer_gte_parameter_rows() {
    // Arrange
    let rows = (0..32)
        .map(|score| BatchRow::new(vec![("score".into(), Value::Int64(i64::from(score)))]))
        .collect();
    let expression = Expr::Binary {
        left: Box::new(Expr::Column("score".to_string())),
        op: BinaryOp::Gte,
        right: Box::new(Expr::Param(0)),
    };

    // Act
    let filtered = filter_rows(
        rows,
        &expression,
        &[Value::Int64(16)],
        None,
        &HashMap::new(),
        None,
    )
    .expect("integer parameter predicate");

    // Assert
    assert_eq!(filtered.len(), 16);
    assert!(filtered
        .iter()
        .all(|row| { matches!(row.get("score"), Some(Value::Int64(score)) if *score >= 16) }));
}

#[test]
fn should_reject_non_boolean_values_at_runtime_predicate_sinks() {
    // Arrange
    let row = BatchRow::new(Vec::new());
    let functions = HashMap::new();
    let values = [
        Value::Int64(1),
        Value::Float64(0.5),
        Value::String("no".to_string()),
        Value::Json(serde_json::json!(true)),
    ];

    for value in values {
        let params = [value];
        let expressions = [
            Expr::Param(0),
            Expr::Binary {
                left: Box::new(Expr::Param(0)),
                op: BinaryOp::And,
                right: Box::new(Expr::BoolLiteral(false)),
            },
            Expr::Binary {
                left: Box::new(Expr::BoolLiteral(true)),
                op: BinaryOp::Or,
                right: Box::new(Expr::Param(0)),
            },
            Expr::Not {
                expr: Box::new(Expr::Param(0)),
            },
        ];

        // Act
        let results = expressions.map(|expression| {
            filter_rows(
                vec![row.clone()],
                &expression,
                &params,
                None,
                &functions,
                None,
            )
        });

        // Assert
        for result in results {
            assert!(
                matches!(result, Err(QueryError::General(_))),
                "runtime Boolean type gate: {params:?}: {result:?}"
            );
        }
    }
    for (value, accepted) in [
        (Value::Bool(true), true),
        (Value::Bool(false), false),
        (Value::Null, false),
    ] {
        assert_eq!(
            !filter_rows(
                vec![row.clone()],
                &Expr::Param(0),
                &[value],
                None,
                &functions,
                None
            )
            .expect("Boolean or SQL NULL")
            .is_empty(),
            accepted
        );
    }
}

#[test]
fn should_score_term_stats_same_as_text_scoring() {
    // Arrange
    let row = BatchRow::new(vec![(
        "body".into(),
        Value::String("alpha beta alpha".to_string()),
    )]);
    let text_fields = vec!["body".to_string()];
    let search_context = SearchContext::from_rows(
        std::iter::once(&row),
        &text_fields,
        &HashMap::new(),
        &HashMap::new(),
        &HashMap::new(),
        &HashMap::new(),
    );
    let term_stats = SearchTermStats::from_text(Some("alpha beta alpha"));
    let query_terms = prepare_query_terms("alpha beta");

    // Act
    let direct_score = search_context
        .match_and_score_text(Some("body"), "alpha beta alpha", "alpha beta")
        .1;
    let stats_score = search_context.score_term_stats(Some("body"), &term_stats, &query_terms);

    // Assert
    assert!((direct_score - stats_score).abs() < f64::EPSILON);
}

#[test]
fn should_build_search_context_from_term_stats_with_same_statistics_as_rows() {
    // Arrange
    let rows = [
        BatchRow::new(vec![(
            "body".into(),
            Value::String("alpha beta".to_string()),
        )]),
        BatchRow::new(vec![("body".into(), Value::String(String::new()))]),
        BatchRow::new(vec![("body".into(), Value::Null)]),
    ];
    let text_fields = vec!["body".to_string()];
    let row_context = SearchContext::from_rows(
        rows.iter(),
        &text_fields,
        &HashMap::new(),
        &HashMap::new(),
        &HashMap::new(),
        &HashMap::new(),
    );
    let term_stats = [
        SearchTermStats::from_text(Some("alpha beta")),
        SearchTermStats::from_text(Some("")),
        SearchTermStats::from_text(None),
    ];

    // Act
    let stats_context = SearchContext::from_term_stats(
        "body",
        term_stats.iter(),
        &HashMap::new(),
        &HashMap::new(),
        &HashMap::new(),
        &HashMap::new(),
    );

    // Assert
    assert_eq!(row_context.total_documents, stats_context.total_documents);
    assert_eq!(row_context.doc_frequency, stats_context.doc_frequency);
    assert_eq!(row_context.avg_doc_length, stats_context.avg_doc_length);
}

#[test]
fn should_share_analyzer_normalization_across_search_context_sources() {
    // Arrange
    for case_folding in [true, false] {
        let analyzer = AnalyzerConfig {
            case_folding,
            ..AnalyzerConfig::default()
        };
        let field_analyzer = HashMap::from([("body".to_string(), analyzer.clone())]);
        let row = BatchRow::new(vec![(
            "body".into(),
            Value::String("Rust compiler".to_string()),
        )]);
        let text_fields = vec!["body".to_string()];
        let row_context = SearchContext::from_rows(
            std::iter::once(&row),
            &text_fields,
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
            &field_analyzer,
        );
        let source_stats =
            SearchTermStats::from_text_with_analyzer(Some("Rust compiler"), &analyzer);
        let persisted_frequency = source_stats
            .term_counts()
            .keys()
            .map(|term| (term.clone(), 1))
            .collect::<std::collections::BTreeMap<_, _>>();
        let numeric_options = HashMap::new();
        let persisted_context = SearchContext::from_persisted_field_statistics(
            "body",
            &PersistedFieldStatistics {
                total_documents: 1,
                average_document_length: 2.0,
                document_frequency: &persisted_frequency,
                field_boost: &numeric_options,
                field_k1: &numeric_options,
                field_b: &numeric_options,
                field_analyzer: &field_analyzer,
            },
        );
        let query = if case_folding { "rust" } else { "Rust" };
        let query_terms = prepare_query_terms_with_analyzer(query, &analyzer);

        // Act
        let row_score = row_context.score_term_stats(Some("body"), &source_stats, &query_terms);
        let persisted_score =
            persisted_context.score_term_stats(Some("body"), &source_stats, &query_terms);

        // Assert
        assert!(row_score > 0.0);
        assert!((row_score - persisted_score).abs() < f64::EPSILON);
    }
}

#[test]
fn should_score_single_field_term_stats_same_as_generic_context_with_custom_options() {
    // Arrange
    let documents = [
        SearchTermStats::from_text(Some("alpha beta alpha")),
        SearchTermStats::from_text(Some("alpha gamma")),
        SearchTermStats::from_text(Some("beta gamma")),
    ];
    let query_terms = prepare_query_terms("alpha beta");
    let source_stats = SearchTermStats::from_text(Some("alpha beta alpha"));
    let mut field_boost = HashMap::new();
    field_boost.insert("body".to_string(), 2.5);
    let mut field_k1 = HashMap::new();
    field_k1.insert("body".to_string(), 1.7);
    let mut field_b = HashMap::new();
    field_b.insert("body".to_string(), 0.3);
    let generic_context = SearchContext::from_term_stats(
        "body",
        documents.iter(),
        &field_boost,
        &field_k1,
        &field_b,
        &HashMap::new(),
    );
    let single_field_context = SingleFieldSearchContext::from_term_stats(
        "body",
        documents.iter(),
        &field_boost,
        &field_k1,
        &field_b,
    );

    // Act
    let generic_score = generic_context.score_term_stats(Some("body"), &source_stats, &query_terms);
    let single_field_score = single_field_context.score_term_stats(&source_stats, &query_terms);

    // Assert
    assert!((generic_score - single_field_score).abs() < f64::EPSILON);
}

#[test]
fn should_score_single_field_term_stats_as_zero_for_empty_or_missing_text() {
    // Arrange
    let documents = [
        SearchTermStats::from_text(Some("alpha beta")),
        SearchTermStats::from_text(Some("gamma")),
    ];
    let query_terms = prepare_query_terms("alpha");
    let context = SingleFieldSearchContext::from_term_stats(
        "body",
        documents.iter(),
        &HashMap::new(),
        &HashMap::new(),
        &HashMap::new(),
    );
    let empty_stats = SearchTermStats::from_text(Some(""));
    let missing_stats = SearchTermStats::from_text(None);

    // Act
    let empty_score = context.score_term_stats(&empty_stats, &query_terms);
    let missing_score = context.score_term_stats(&missing_stats, &query_terms);

    // Assert
    assert!(empty_score.abs() < f64::EPSILON);
    assert!(missing_score.abs() < f64::EPSILON);
}

#[test]
fn should_return_unknown_for_incompatible_scalar_comparisons() {
    // Arrange
    let pairs = [
        (ScalarValue::Int(1), ScalarValue::Str("1".to_string())),
        (ScalarValue::Float(1.0), ScalarValue::Str("1".to_string())),
        (
            ScalarValue::Bool(true),
            ScalarValue::Str("true".to_string()),
        ),
    ];

    // Act
    let results = pairs.map(|(left, right)| {
        (
            eq_value(&left, &right, None),
            ordered_cmp(&left, &right, None, std::cmp::Ordering::is_lt),
        )
    });

    // Assert
    assert_eq!(results, [(None, None), (None, None), (None, None)]);
}

#[test]
fn should_preserve_boolean_numeric_equality_coercions() {
    // Arrange
    let comparisons = [
        (ScalarValue::Bool(true), ScalarValue::Int(1)),
        (ScalarValue::Bool(false), ScalarValue::Int(0)),
        (ScalarValue::Int(2), ScalarValue::Bool(true)),
        (ScalarValue::Int(0), ScalarValue::Bool(true)),
        (ScalarValue::Bool(true), ScalarValue::Float(0.5)),
        (ScalarValue::Float(0.0), ScalarValue::Bool(false)),
    ];

    // Act
    let results = comparisons.map(|(left, right)| eq_value(&left, &right, None));

    // Assert
    assert_eq!(
        results,
        [
            Some(true),
            Some(true),
            Some(true),
            Some(false),
            Some(true),
            Some(true),
        ]
    );
}

#[test]
fn should_compare_json_numbers_by_numeric_value() {
    // Arrange
    let left = ScalarValue::Json("{\"k\":[1,9007199254740993]}".to_string());
    let equivalent = ScalarValue::Str("{\"k\":[1.0,9007199254740993]}".to_string());
    let rounded = ScalarValue::Str("{\"k\":[1.0,9007199254740992.0]}".to_string());

    // Act
    let equality = eq_value(&left, &equivalent, None);
    let rounded_equality = eq_value(&left, &rounded, None);

    // Assert
    assert_eq!(equality, Some(true));
    assert_eq!(rounded_equality, Some(false));
}

#[test]
fn should_preserve_direct_parameter_value_carriers() {
    // Arrange
    let row = BatchRow::new(Vec::new());
    let functions = HashMap::new();
    let values = [
        Value::Null,
        Value::Bool(false),
        Value::Int64(9_007_199_254_740_993),
        Value::Float64(3.5),
        Value::String("null".to_string()),
        Value::Vector(crate::types::Vector::new(vec![1.5, -2.0])),
        Value::Json(serde_json::json!([[null]])),
        Value::Json(serde_json::json!(null)),
        Value::Json(serde_json::json!("null")),
        Value::Json(serde_json::json!(18_446_744_073_709_551_615_u64)),
    ];

    for value in values {
        let params = [value.clone()];

        // Act
        let result =
            evaluate_expr_value(&row, &Expr::Param(0), &params, None, &functions, None, None);

        // Assert
        assert_eq!(result.expect("direct parameter value"), value);
    }
}

#[test]
fn should_preserve_parameter_null_classes_through_coalesce() {
    // Arrange
    let row = BatchRow::new(Vec::new());
    let functions = HashMap::new();
    let expression = Expr::Function(Box::new(FunctionCall {
        name: "coalesce".to_string(),
        args: vec![Expr::Param(0), Expr::Param(1)],
        ..Default::default()
    }));
    let cases = [
        (
            [Value::Null, Value::Json(serde_json::json!([[null]]))],
            Value::Json(serde_json::json!([[null]])),
        ),
        (
            [
                Value::Json(serde_json::json!(null)),
                Value::String("fallback".to_string()),
            ],
            Value::Json(serde_json::json!(null)),
        ),
        (
            [
                Value::String("null".to_string()),
                Value::Json(serde_json::json!([[null]])),
            ],
            Value::String("null".to_string()),
        ),
    ];

    for (params, expected) in cases {
        // Act
        let result = evaluate_expr_value(&row, &expression, &params, None, &functions, None, None);

        // Assert
        assert_eq!(result.expect("selected COALESCE value"), expected);
    }
}

#[test]
fn should_preserve_direct_column_value_carriers() {
    // Arrange
    let functions = HashMap::new();
    let values = [
        Value::Null,
        Value::Bool(false),
        Value::Int64(9_007_199_254_740_993),
        Value::Float64(3.5),
        Value::String("null".to_string()),
        Value::Vector(crate::types::Vector::new(vec![f32::MAX, f32::MIN])),
        Value::Json(serde_json::json!([[null]])),
        Value::Json(serde_json::json!(null)),
        Value::Json(serde_json::json!("null")),
        Value::Json(serde_json::json!(u64::MAX)),
    ];
    for value in values {
        let row = BatchRow::new(vec![("v".into(), value.clone())]);

        // Act
        let result = evaluate_expr_value(
            &row,
            &Expr::Column("v".to_string()),
            &[],
            None,
            &functions,
            None,
            None,
        );

        // Assert
        assert_eq!(result.expect("direct column value"), value);
    }
}

#[test]
fn should_preserve_column_document_classes_through_coalesce() {
    // Arrange
    let functions = HashMap::new();
    let expression = Expr::Function(Box::new(FunctionCall {
        name: "coalesce".to_string(),
        args: vec![Expr::Column("doc".to_string()), Expr::Null],
        ..Default::default()
    }));
    let values = [
        Value::Null,
        Value::Json(serde_json::json!(null)),
        Value::Json(serde_json::json!("null")),
        Value::Json(serde_json::json!([[null]])),
        Value::Json(serde_json::json!(u64::MAX)),
    ];
    for value in values {
        let row = BatchRow::new(vec![("doc".into(), value.clone())]);

        // Act
        let result = evaluate_expr_value(&row, &expression, &[], None, &functions, None, None);

        // Assert
        assert_eq!(result.expect("COALESCE document value"), value);
    }
}

#[test]
fn should_preserve_canonical_local_argument_precedence_at_value_boundaries() {
    // Arrange
    let functions = HashMap::new();
    let vector = Value::Vector(crate::types::Vector::new(vec![f32::MAX, f32::MIN]));
    let row = BatchRow::new(vec![
        ("Gate".into(), Value::Bool(false)),
        ("v".into(), Value::Null),
    ]);
    let key = crate::sql::ColumnIdentifierPath::parse("\"Gate\"")
        .expect("quoted local argument")
        .lookup_key();
    let local = HashMap::from([(key, Value::Bool(true)), ("v".to_string(), vector.clone())]);

    // Act
    let value = evaluate_expr_value(
        &row,
        &Expr::Column("v".to_string()),
        &[],
        None,
        &functions,
        None,
        Some(&local),
    );
    let boolean = evaluate_expr_value(
        &row,
        &Expr::Column("\"Gate\"".to_string()),
        &[],
        None,
        &functions,
        None,
        Some(&local),
    );
    let scalar = eval_scalar(
        &row,
        &Expr::Column("\"Gate\"".to_string()),
        &[],
        None,
        &functions,
        Some(&local),
        None,
    );

    // Assert
    assert_eq!(value.expect("typed local argument"), vector);
    assert_eq!(boolean.expect("Boolean local argument"), Value::Bool(true));
    assert!(matches!(
        scalar.expect("scalar local argument"),
        ScalarValue::Bool(true)
    ));
}

#[test]
fn should_preserve_sql_null_in_generic_arithmetic() {
    // Arrange
    let left = ScalarValue::Null;
    let right = ScalarValue::Int(1);

    // Act
    let result = super::binary::binary_scalar(&left, &BinaryOp::Add, &right, None)
        .expect("NULL arithmetic result");

    // Assert
    assert!(matches!(result, ScalarValue::Null));
}

#[test]
fn should_keep_mixed_numeric_generic_arithmetic() {
    // Arrange
    let left = ScalarValue::Int(2);
    let right = ScalarValue::Float(0.5);

    // Act
    let result = super::binary::binary_scalar(&left, &BinaryOp::Add, &right, None)
        .expect("mixed numeric arithmetic result");

    // Assert
    assert!(matches!(result, ScalarValue::Float(value) if value.to_bits() == 2.5_f64.to_bits()));
}

#[test]
fn should_reject_text_in_generic_arithmetic_with_42883() {
    // Arrange
    let left = ScalarValue::Str("not numeric".to_string());
    let right = ScalarValue::Int(1);

    // Act
    let result = super::binary::binary_scalar(&left, &BinaryOp::Add, &right, None);

    // Assert
    assert!(matches!(
        result,
        Err(QueryError::Cassie(error)) if error.sql_state() == "42883"
    ));
}

#[test]
fn should_reject_text_division_before_zero_check() {
    // Arrange
    let left = ScalarValue::Str("not numeric".to_string());
    let right = ScalarValue::Int(0);

    // Act
    let result = super::binary::binary_scalar(&left, &BinaryOp::Div, &right, None);

    // Assert
    assert!(matches!(
        result,
        Err(QueryError::Cassie(error)) if error.sql_state() == "42883"
    ));
}

#[test]
fn should_reject_boolean_division_before_zero_check() {
    // Arrange
    let left = ScalarValue::Bool(false);
    let right = ScalarValue::Int(0);

    // Act
    let result = super::binary::binary_scalar(&left, &BinaryOp::Div, &right, None);

    // Assert
    assert!(matches!(
        result,
        Err(QueryError::Cassie(error)) if error.sql_state() == "42883"
    ));
}

fn logical_chain(terms: usize, operator: &str, predicate: &str, last: &str) -> String {
    let mut parts = vec![predicate; terms - 1];
    parts.push(last);
    if terms == 200 {
        format!(
            "({}){operator}({})",
            parts[..100].join(operator),
            parts[100..].join(operator)
        )
    } else {
        parts.join(operator)
    }
}

/// Refs #2055.
#[test]
fn should_bound_filter_visits_given_long_predicates_when_scanning_rows() {
    // Arrange
    let functions = HashMap::new();
    let row = BatchRow::new(vec![("id".into(), Value::Int64(1))]);
    let mut observations = Vec::new();
    for terms in [4, 16, 200] {
        let members = (2..=terms)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let late_in = format!("id IN ({members}, 1)");
        for (operator, predicate, last) in [
            (" AND ", "id = 1", "id = 1"),
            (" OR ", "id = 0", "id = 1"),
            (" AND ", "id = 1", late_in.as_str()),
        ] {
            let sql = logical_chain(terms, operator, predicate, last);
            let expression = crate::sql::parser::parse_expression(&sql).expect("predicate");
            let controls = cassie_runtime::controls::QueryExecutionControls::from_limits(
                &crate::config::CassieRuntimeLimits::default(),
                std::time::Instant::now(),
            );
            let session = CassieSession::new("tester".into(), None)
                .with_statement_text(&sql, &controls)
                .expect("statement");
            let filter = ControlledFilter::new(
                &expression,
                &[],
                None,
                &functions,
                Some(&session),
                &controls,
            );
            constants::take_constant_visits();
            CassieSession::take_scratch_visits();

            // Act
            for lane in 0..2 {
                let matched = filter.matches_at(&row, lane).expect("filter");
                observations.push((
                    terms,
                    operator,
                    last.to_owned(),
                    lane,
                    matched,
                    constants::take_constant_visits(),
                    CassieSession::take_scratch_visits(),
                ));
            }
            drop(filter);
            drop(session);
            assert_eq!(controls.current_query_memory_bytes(), 0);
        }
    }

    // Assert
    for (terms, operator, last, lane, matched, constants, scratch) in observations {
        let shape = if last.starts_with("id IN") {
            "AND with IN"
        } else {
            operator.trim()
        };
        println!(
            "{terms} terms {shape}, row {lane}: {constants} constant visits, {scratch} scratch visits"
        );
        assert!(matched);
        if lane == 1 {
            assert_eq!(
                constants, 0,
                "repeated constant walk for {terms} terms{operator}{last}"
            );
        }
        // Each comparison has three nodes. The last IN adds up to one
        // extra member per term. Scratch counts also include reservations
        // on each operand, the constant leaves and the row pass.
        assert!(constants <= 5 * terms && scratch <= 16 * terms,
            "{terms} terms{operator}{last}, row {lane}: {constants} constant visits, {scratch} scratch visits");
    }
}

/// Refs #2055.
#[test]
fn should_preserve_predicate_order_given_competing_errors_when_evaluating_filters() {
    // Arrange
    let row = BatchRow::new(vec![("id".into(), Value::Int64(1))]);
    let functions = HashMap::new();
    let evaluate = |sql: &str| {
        let expression = crate::sql::parser::parse_expression(sql).expect("predicate");
        eval_scalar(&row, &expression, &[], None, &functions, None, None)
    };

    // Act
    let pruned = evaluate("(1 / (id - 1) > 0 AND id = 1) AND FALSE");
    let dead = evaluate("TRUE OR (id = 1 AND 1 / 0 > 0)");
    let first = evaluate("id = 1 AND (1 / 0 > 0 OR (9223372036854775807 + 1) > 0)");
    let reversed = evaluate("id = 1 AND ((9223372036854775807 + 1) > 0 OR 1 / 0 > 0)");

    // Assert
    assert!(matches!(pruned, Ok(ScalarValue::Bool(false))));
    assert!(matches!(dead, Ok(ScalarValue::Bool(true))));
    assert!(first
        .expect_err("division")
        .to_string()
        .contains("division by zero"));
    assert!(reversed
        .expect_err("overflow")
        .to_string()
        .contains("out of range"));
}

/// Refs #2055.
#[test]
fn should_recheck_row_types_given_direct_boolean_operands_when_scanning_rows() {
    // Arrange
    let expression =
        crate::sql::parser::parse_expression("flag AND (id = 1 OR TRUE)").expect("predicate");
    let functions = HashMap::new();
    let controls = cassie_runtime::controls::QueryExecutionControls::from_limits(
        &crate::config::CassieRuntimeLimits::default(),
        std::time::Instant::now(),
    );
    let filter = ControlledFilter::new(&expression, &[], None, &functions, None, &controls);
    let first = BatchRow::new(vec![("flag".into(), Value::Bool(true))]);
    let second = BatchRow::new(vec![("flag".into(), Value::Int64(1))]);

    // Act
    let valid = filter.matches(&first);
    let invalid = filter.matches(&second);

    // Assert
    assert!(valid.expect("boolean"));
    assert!(invalid.is_err());
}

/// Refs #2055.
#[test]
fn should_isolate_filter_decisions_given_mixed_predicates_when_bindings_change() {
    // Arrange
    let expression =
        crate::sql::parser::parse_expression("(id = 0 OR id = $1) AND (id IN (0, $1) OR FALSE)")
            .expect("mixed predicate");
    let functions = HashMap::new();
    let row = BatchRow::new(vec![("id".into(), Value::Int64(1))]);
    let controls = cassie_runtime::controls::QueryExecutionControls::from_limits(
        &crate::config::CassieRuntimeLimits::default(),
        std::time::Instant::now(),
    );

    // Act
    let mut results = Vec::new();
    for bound in [1, 2] {
        let params = [Value::Int64(bound)];
        let filter = ControlledFilter::new(&expression, &params, None, &functions, None, &controls);
        let first = filter.matches(&row).expect("initial match");
        constants::take_constant_visits();
        let repeated = filter.matches_at(&row, 1).expect("repeated match");
        results.push((first, repeated, constants::take_constant_visits()));
    }

    // Assert
    assert_eq!(results, [(true, true, 0), (false, false, 0)]);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

/// Refs #2055.
#[test]
fn should_release_logical_scratch_given_insufficient_budget_when_scanning_rows() {
    // Arrange
    let expression = crate::sql::parser::parse_expression("id = 1 AND (id = 1 OR id = 2)")
        .expect("mixed predicate");
    let functions = HashMap::new();
    let row = BatchRow::new(vec![("id".into(), Value::Int64(1))]);
    let controls = cassie_runtime::controls::QueryExecutionControls::from_limits(
        &crate::config::CassieRuntimeLimits {
            query_memory_budget_bytes: 1,
            ..crate::config::CassieRuntimeLimits::default()
        },
        std::time::Instant::now(),
    );
    let filter = ControlledFilter::new(&expression, &[], None, &functions, None, &controls);

    // Act
    let result = filter
        .matches(&row)
        .map_err(cassie_runtime::CassieError::from);

    // Assert
    assert!(matches!(
        result,
        Err(cassie_runtime::CassieError::ResourceLimit(_))
    ));
    assert_eq!(controls.current_query_memory_bytes(), 0);
}
