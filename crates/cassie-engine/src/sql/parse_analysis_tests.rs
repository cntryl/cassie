//! Resource and raw-tree ownership at semantic Parse analysis.
use super::parse_analysis::validate;
use crate::catalog::Catalog;
use crate::config::CassieRuntimeLimits;
use crate::sql::parse_statement;
use cassie_binder::BindingContext;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use std::time::Instant;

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
fn should_reject_analysis_copy_given_small_budget_when_literal_payload_is_large() {
    // Arrange
    let parsed =
        parse_statement(&format!("SELECT '{}'::TEXT", "x".repeat(131_072))).expect("parse");
    let controls = controls(1024);
    // Act
    let result = validate(
        &parsed,
        &[],
        &Catalog::new(),
        &BindingContext::default(),
        &controls,
    );
    // Assert
    assert!(matches!(result, Err(CassieError::ResourceLimit(_))));
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_release_analysis_copy_given_valid_query_when_binding_succeeds() {
    // Arrange
    let parsed = parse_statement("SELECT v.n FROM (VALUES (7::INT)) v(n)").expect("parse");
    let before = serde_json::to_value(&parsed).expect("raw tree");
    let controls = controls(1_048_576);
    // Act
    let result = validate(
        &parsed,
        &[],
        &Catalog::new(),
        &BindingContext::default(),
        &controls,
    );
    // Assert
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(serde_json::to_value(&parsed).expect("raw tree"), before);
    assert!(controls.peak_query_memory_bytes() > 0);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_release_analysis_copy_given_invalid_input_when_binding_fails() {
    // Arrange
    let parsed =
        parse_statement("SELECT CASE WHEN FALSE THEN 'bad'::INT ELSE 0 END").expect("parse");
    let controls = controls(1_048_576);
    // Act
    let result = validate(
        &parsed,
        &[],
        &Catalog::new(),
        &BindingContext::default(),
        &controls,
    );
    // Assert
    assert!(matches!(result, Err(CassieError::Execution(_))));
    assert!(controls.peak_query_memory_bytes() > 0);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_cancel_analysis_given_canceled_request_when_no_copy_has_been_allocated() {
    // Arrange
    let parsed = parse_statement("SELECT 7").expect("parse");
    let cancellation = QueryCancellationHandle::new();
    cancellation.cancel();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancellation,
    );
    // Act
    let result = validate(
        &parsed,
        &[],
        &Catalog::new(),
        &BindingContext::default(),
        &controls,
    );
    // Assert
    assert!(matches!(result, Err(CassieError::QueryCanceled)));
    assert_eq!(controls.peak_query_memory_bytes(), 0);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_expire_analysis_given_elapsed_deadline_when_no_copy_has_been_allocated() {
    // Arrange
    let parsed = parse_statement("SELECT 7").expect("parse");
    let mut controls = controls(1_048_576);
    controls.deadline = Some(Instant::now());
    // Act
    let result = validate(
        &parsed,
        &[],
        &Catalog::new(),
        &BindingContext::default(),
        &controls,
    );
    // Assert
    assert!(matches!(result, Err(CassieError::DeadlineExceeded)));
    assert_eq!(controls.peak_query_memory_bytes(), 0);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_reject_analysis_given_excessive_nesting_when_borrowed_preflight_visits_children() {
    // Arrange
    let mut parsed = parse_statement("SELECT 7").expect("parse");
    for _ in 0..130 {
        parsed = crate::sql::ast::ParsedStatement {
            raw_sql: String::new(),
            statement: crate::sql::ast::QueryStatement::Explain(
                crate::sql::ast::ExplainStatement {
                    analyze: false,
                    statement: Box::new(parsed),
                },
            ),
        };
    }
    let controls = controls(1_048_576);
    // Act
    let result = validate(
        &parsed,
        &[],
        &Catalog::new(),
        &BindingContext::default(),
        &controls,
    );
    // Assert
    assert!(matches!(result, Err(CassieError::ResourceLimit(_))));
    assert_eq!(controls.peak_query_memory_bytes(), 0);
}

#[test]
fn should_reject_nested_clone_payloads_given_short_raw_sql_when_preflight_measures_owned_nodes() {
    // Arrange
    let payload = "x".repeat(131_072);
    let queries = [
        format!("SELECT lower('{payload}')"),
        format!("SELECT ROW('{payload}', 1) = ROW('x', 1)"),
        format!("SELECT CASE WHEN TRUE THEN '{payload}' ELSE '' END"),
        "SELECT 1 AS output".to_owned(),
        "SELECT 1 FROM relation".to_owned(),
        format!("SELECT row_number() OVER (ORDER BY '{payload}')"),
        "SELECT 1 FROM (VALUES (1)) v(output)".to_owned(),
    ];
    // Act
    let outcomes = queries
        .iter()
        .enumerate()
        .map(|(index, sql)| {
            let mut parsed = parse_statement(sql).expect("parse payload fixture");
            // Retain large programmatic names instead of SQL's normalized 63-byte names.
            let crate::sql::ast::QueryStatement::Select(select) = &mut parsed.statement else {
                panic!("SELECT fixture");
            };
            match index {
                3 => {
                    let crate::sql::ast::SelectItem::Expr { alias, .. } = &mut select.projection[0]
                    else {
                        panic!("expression fixture");
                    };
                    *alias = Some(payload.clone());
                }
                4 => {
                    select.source = crate::sql::ast::QuerySource::Collection(
                        crate::sql::ast::IdentifierPath::from_field_name(payload.clone()),
                    );
                }
                6 => {
                    let crate::sql::ast::QuerySource::Aliased { column_aliases, .. } =
                        &mut select.source
                    else {
                        panic!("aliased VALUES fixture");
                    };
                    column_aliases[0].clone_from(&payload);
                }
                _ => {}
            }
            parsed.raw_sql.clear();
            let controls = controls(16_384);
            let result = validate(
                &parsed,
                &[],
                &Catalog::new(),
                &BindingContext::default(),
                &controls,
            );
            (
                result,
                controls.peak_query_memory_bytes(),
                controls.current_query_memory_bytes(),
            )
        })
        .collect::<Vec<_>>();
    // Assert
    for (result, peak, current) in outcomes {
        assert!(
            matches!(result, Err(CassieError::ResourceLimit(_))),
            "{result:?}"
        );
        assert_eq!(peak, 0);
        assert_eq!(current, 0);
    }
}

#[test]
fn should_admit_normalized_sql_alias_given_short_raw_sql_when_owned_tree_fits_budget() {
    // Arrange
    let mut parsed = parse_statement(&format!("SELECT 1 AS \"{}\"", "x".repeat(131_072)))
        .expect("long SQL alias");
    parsed.raw_sql.clear();
    let controls = controls(16_384);
    // Act
    let result = validate(
        &parsed,
        &[],
        &Catalog::new(),
        &BindingContext::default(),
        &controls,
    );
    // Assert
    assert!(result.is_ok(), "{result:?}");
    let crate::sql::ast::QueryStatement::Select(select) = &parsed.statement else {
        panic!("SELECT fixture");
    };
    let crate::sql::ast::SelectItem::Expr {
        alias: Some(alias), ..
    } = &select.projection[0]
    else {
        panic!("aliased expression fixture");
    };
    assert_eq!(alias, &"x".repeat(63));
    assert!(controls.peak_query_memory_bytes() > 0);
    assert!(controls.peak_query_memory_bytes() <= 16_384);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}
