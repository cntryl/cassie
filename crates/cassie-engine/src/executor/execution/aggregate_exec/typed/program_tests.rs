//! Scalar aggregate arguments and outputs over heap and joined input.
use super::{try_execute, Cassie, CassieSession, QueryError, Value};
use crate::executor::typed_batch::input_work;
use cassie_runtime::CassieError;
use std::collections::HashMap;
use std::time::Instant;

const JOIN: &str = " FROM amounts AS a JOIN dimensions AS d ON d.id = a.link";
const TABLE: &str = " FROM amounts";

fn fixture() -> (Cassie, CassieSession) {
    let mut config = crate::config::CassieRuntimeConfig::default();
    config.limits.parallel_aggregation_workers = 1;
    config.limits.execution_result_cache_enabled =
        crate::config::ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE amounts (link INTEGER, n INTEGER, m INTEGER, picked BOOLEAN, wide BIGINT)",
        "CREATE TABLE dimensions (id INTEGER PRIMARY KEY)",
        "INSERT INTO dimensions VALUES (1), (2)",
        "INSERT INTO amounts VALUES (1, 10, 3, TRUE, 30), (2, 8, 9, FALSE, 2), \
         (1, NULL, 2, NULL, NULL)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("fixture");
    }
    (cassie, session)
}

fn table(
    cassie: &Cassie,
    session: &CassieSession,
    sql: &str,
) -> Result<Option<Vec<Value>>, QueryError> {
    let controls = cassie.runtime.query_controls(Instant::now());
    let statement = crate::sql::parse_statement(sql).expect("statement");
    let plan =
        super::super::super::build_logical_plan_in_session(cassie, Some(session), &statement)
            .expect("plan");
    let result = try_execute(
        cassie,
        Some(session),
        &plan,
        &[],
        &HashMap::new(),
        &controls,
    )
    .map(|output| {
        output.map(|rows| {
            assert_eq!(rows.len(), 1);
            rows[0]
                .entries()
                .iter()
                .map(|(_, value)| value.clone())
                .collect()
        })
    });
    // The statement's folded predicates can still own their constants after
    // the query's rows and operator state have dropped.
    let memory = controls.request_memory().clone();
    drop(controls.with_typed_predicate_state(Option::take));
    assert_eq!(controls.current_query_memory_bytes(), 0);
    drop(controls);
    assert_eq!(memory.current_bytes(), 0);
    result
}

fn compare(
    cassie: &Cassie,
    session: &CassieSession,
    projection: &str,
    filter: &str,
    expected: &[Value],
) {
    let flat = format!("SELECT {projection}{TABLE}{filter}");
    let joined = format!("SELECT {projection}{JOIN}{filter}");
    let direct = table(cassie, session, &flat).expect("table execution");
    let (rows, joins) = super::star_tests::answer(cassie, session, &joined);
    assert_eq!(rows, [expected.to_vec()]);
    assert_eq!(joins, 0);
    assert_eq!(direct.as_deref(), Some(expected));
}

/// Refs #1864
#[test]
fn should_fold_the_same_wrapped_sum_over_both_sources() {
    // Arrange
    let (cassie, session) = fixture();
    let projection = "SUM(n) AS direct, COALESCE(SUM(n), 0) AS wrapped, COUNT(*) AS rows_seen";

    // Act
    compare(
        &cassie,
        &session,
        projection,
        "",
        &[Value::Int64(18), Value::Int64(18), Value::Int64(3)],
    );
    compare(
        &cassie,
        &session,
        projection,
        " WHERE n IS NULL",
        &[Value::Null, Value::Int64(0), Value::Int64(1)],
    );
    compare(
        &cassie,
        &session,
        projection,
        " WHERE n < 0",
        &[Value::Null, Value::Int64(0), Value::Int64(0)],
    );

    // Assert
    let result = cassie
        .execute_sql(&session, &format!("SELECT {projection}{TABLE}"), vec![])
        .unwrap();
    assert_eq!(
        result
            .columns()
            .iter()
            .map(|column| column.type_oid)
            .collect::<Vec<_>>(),
        [20, 20, 20]
    );
}

/// Refs #1864
#[test]
fn should_fold_integer_differences_at_the_bound_width_on_both_sources() {
    // Arrange
    let (cassie, session) = fixture();
    for (difference, total) in [("n - m", 6), ("wide - m", 20)] {
        let projection = format!("SUM({difference}), COUNT(n), COUNT(*)");
        let expected = [Value::Int64(total), Value::Int64(2), Value::Int64(3)];
        input_work::take();

        // Act
        let flat = table(&cassie, &session, &format!("SELECT {projection}{TABLE}")).unwrap();
        let flat_work = input_work::take();
        let (joined, joins) =
            super::star_tests::answer(&cassie, &session, &format!("SELECT {projection}{JOIN}"));
        let joined_work = input_work::take();

        // Assert
        assert_eq!(joined, [expected.to_vec()]);
        assert_eq!(joins, 0);
        assert_eq!(flat.as_deref(), Some(expected.as_slice()));
        assert!(flat_work.arithmetic > 0 || flat_work.chunks > 0);
        assert!(joined_work.arithmetic > 0 || joined_work.chunks > 0);
    }
}

/// Refs #1864
#[test]
fn should_skip_overflow_outside_a_selected_case_branch() {
    // Arrange
    let (cassie, session) = fixture();
    cassie
        .execute_sql(
            &session,
            "INSERT INTO amounts VALUES (1, 2147483647, -1, FALSE, 0)",
            vec![],
        )
        .unwrap();
    let projection = "COALESCE(SUM(CASE WHEN picked THEN n - m ELSE 0 END), 0), \
                      SUM(n - m) FILTER (WHERE picked), COUNT(*)";

    // Act
    let flat = table(&cassie, &session, &format!("SELECT {projection}{TABLE}")).unwrap();
    let (joined, joins) =
        super::star_tests::answer(&cassie, &session, &format!("SELECT {projection}{JOIN}"));

    // Assert
    let expected = [Value::Int64(7), Value::Int64(7), Value::Int64(4)];
    assert_eq!(joined, [expected.to_vec()]);
    assert_eq!(joins, 0);
    assert_eq!(flat.as_deref(), Some(expected.as_slice()));
}

fn assert_integer_range_error(error: &CassieError) {
    let descriptor = error.descriptor();
    assert_eq!(
        (descriptor.sql_state, descriptor.message.as_str()),
        ("22003", "integer out of range")
    );
}

/// Refs #1864
#[test]
fn should_preserve_the_first_selected_integer_overflow() {
    // Arrange
    let (cassie, session) = fixture();
    cassie
        .execute_sql(
            &session,
            "INSERT INTO amounts VALUES (1, 2147483647, -1, TRUE, 0)",
            vec![],
        )
        .unwrap();
    let sql = "SELECT SUM(n - m) FROM amounts";

    // Act
    let error = table(&cassie, &session, sql);
    let joined = cassie.execute_sql(&session, &format!("SELECT SUM(n - m){JOIN}"), vec![]);

    // Assert
    assert_integer_range_error(&CassieError::from(error.expect_err("checked subtraction")));
    assert_integer_range_error(&joined.expect_err("checked subtraction"));
}

/// Refs #1864
#[test]
fn should_keep_duplicate_aliases_independent_given_distinct_filters() {
    // Arrange
    let (cassie, session) = fixture();
    let projection = "SUM(n) AS subtotal, \
        COALESCE(SUM(n) FILTER (WHERE picked), 0) AS subtotal, \
        COALESCE(SUM(n) FILTER (WHERE NOT picked), 0) AS subtotal";
    let expected = [Value::Int64(18), Value::Int64(10), Value::Int64(8)];

    // Act
    let result = table(&cassie, &session, &format!("SELECT {projection}{TABLE}")).unwrap();
    let (joined, joins) =
        super::star_tests::answer(&cassie, &session, &format!("SELECT {projection}{JOIN}"));

    // Assert
    assert_eq!(joined, [expected.to_vec()]);
    assert_eq!(joins, 0);
    assert_eq!(result.as_deref(), Some(expected.as_slice()));
}

/// Refs #1864
#[test]
fn should_preserve_a_wrapped_sum_beyond_the_bigint_range() {
    // Arrange
    let (cassie, session) = fixture();
    let sql = "INSERT INTO amounts VALUES (1, 1, 0, TRUE, 9223372036854775807), \
       (2, 2, 0, TRUE, 9223372036854775807)";
    cassie.execute_sql(&session, sql, vec![]).unwrap();
    let projection = "SELECT COALESCE(SUM(wide), 0)";
    let flat = format!("{projection}{TABLE}");
    let total = i128::from(i64::MAX) * 2 + 32;

    // Act
    let direct = table(&cassie, &session, &flat).unwrap();
    let joined = super::star_tests::answer(&cassie, &session, &format!("{projection}{JOIN}"));
    let result = cassie.execute_sql(&session, &flat, vec![]).unwrap();

    // Assert
    let expected = Value::Typed(crate::types::typed::TypedValue::Numeric(
        crate::types::extended::numeric::Numeric::from_i128(total),
    ));
    assert_eq!(direct, Some(vec![expected]));
    assert_eq!(joined, (vec![vec![Value::String(total.to_string())]], 0));
    assert_eq!(result.rows(), joined.0);
    assert_eq!(result.columns()[0].type_oid, 1700);
}

/// Refs #1864
#[test]
fn should_decline_unproved_wrapped_inputs_before_the_table_scan() {
    // Arrange
    let (cassie, session) = fixture();
    let sql = "SELECT COALESCE(SUM(n + 1), 0) FROM amounts";

    // Act
    let result = table(&cassie, &session, sql).expect("decline");
    let rows = cassie
        .execute_sql(&session, sql, vec![])
        .expect("ordinary SQL");

    // Assert
    assert!(result.is_none());
    assert_eq!(rows.rows(), &[vec![Value::Int64(20)]]);
}

/// Refs #1864
#[test]
fn should_fold_qualified_conditional_differences_given_date_text_guards() {
    // Arrange
    let (cassie, session) = fixture();
    for sql in [
        "CREATE TABLE projected (link INTEGER, debit INTEGER, credit INTEGER, booked DATE, kind TEXT, cash BOOLEAN)",
        "INSERT INTO projected VALUES (1, 80, 30, DATE '2025-06-01', 'asset', TRUE), \
         (2, 0, 70, DATE '2025-08-01', 'income', TRUE), \
         (2, 20, 0, DATE '2025-09-01', 'expense', TRUE), \
         (1, 2147483647, -1, DATE '2025-10-01', 'asset', TRUE), \
         (1, 15, 1, DATE '2025-08-01', NULL, FALSE)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).unwrap();
    }
    let projection = "SELECT COALESCE(SUM(CASE WHEN p.booked < DATE '2025-07-01' \
           THEN p.debit - p.credit ELSE 0 END), 0) AS opening, \
        COALESCE(SUM(CASE WHEN p.booked >= DATE '2025-07-01' AND p.kind = 'income' \
           THEN p.debit - p.credit ELSE 0 END), 0) AS income, \
        COALESCE(SUM(CASE WHEN p.kind IN ('income', 'expense') \
           THEN p.credit - p.debit ELSE 0 END), 0) AS net, \
        COALESCE(SUM(p.debit - p.credit), 0) AS closing FROM projected p";
    let filter = " WHERE p.booked < DATE '2025-10-01' AND p.cash";
    let expected = [
        Value::Int64(50),
        Value::Int64(-70),
        Value::Int64(50),
        Value::Int64(0),
    ];

    // Act
    let flat = table(&cassie, &session, &format!("{projection}{filter}")).unwrap();
    let joined = super::star_tests::answer(
        &cassie,
        &session,
        &format!("{projection} JOIN dimensions d ON d.id = p.link{filter}"),
    );

    // Assert
    assert_eq!(joined, (vec![expected.to_vec()], 0));
    assert_eq!(flat.as_deref(), Some(expected.as_slice()));
}

/// Refs #1864
#[test]
fn should_preserve_aggregate_error_priority_when_checked_widths_differ() {
    // Arrange
    let (cassie, session) = fixture();
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE ordered_amounts (id INTEGER PRIMARY KEY, n INTEGER, m INTEGER, wide BIGINT)",
            vec![],
        )
        .unwrap();
    let sql = "SELECT SUM(n - m), SUM(wide - m) FROM ordered_amounts";
    for count in [257, 2] {
        cassie
            .execute_sql(&session, "DELETE FROM ordered_amounts", vec![])
            .unwrap();
        let rows = (0..count)
            .map(|index| {
                let id = 1000 + index;
                if index == 0 {
                    format!("({id}, 1, 1, -9223372036854775808)")
                } else if index + 1 == count {
                    format!("({id}, 2147483647, -1, 0)")
                } else {
                    format!("({id}, 0, 0, 0)")
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        cassie
            .execute_sql(
                &session,
                &format!("INSERT INTO ordered_amounts VALUES {rows}"),
                vec![],
            )
            .unwrap();

        // Act
        let typed = table(&cassie, &session, sql);
        let error = cassie
            .execute_sql(&session, sql, vec![])
            .expect_err("ordinary error");

        // Assert
        assert_integer_range_error(&error);
        assert!(matches!(typed, Ok(None)), "{count} rows: {typed:?}");
    }
}

/// Refs #1864
#[test]
fn should_decline_a_wrapped_sum_with_unproved_sibling_output() {
    // Arrange
    let (cassie, session) = fixture();
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE label_totals (n INTEGER, name TEXT)",
            vec![],
        )
        .unwrap();
    cassie
        .execute_sql(
            &session,
            "INSERT INTO label_totals VALUES (5, 'a'), (2, 'b')",
            vec![],
        )
        .unwrap();
    let sql = "SELECT COALESCE(SUM(n), 0), MIN(name) FROM label_totals";

    // Act
    let typed = table(&cassie, &session, sql).expect("controlled decline");
    let result = cassie
        .execute_sql(&session, sql, vec![])
        .expect("ordinary SQL");

    // Assert
    assert!(typed.is_none());
    assert_eq!(
        result.rows(),
        &[vec![Value::Int64(7), Value::String("a".into())]]
    );
}
