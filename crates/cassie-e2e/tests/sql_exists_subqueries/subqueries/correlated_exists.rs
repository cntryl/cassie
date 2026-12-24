use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

fn orders_fixture(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE users (uid INT, uname TEXT)",
            "CREATE TABLE orders (oid INT, uid INT)",
            "INSERT INTO users (uid, uname) VALUES (1, 'a')",
            "INSERT INTO users (uid, uname) VALUES (2, 'b')",
            "INSERT INTO users (uid, uname) VALUES (3, 'c')",
            "INSERT INTO orders (oid, uid) VALUES (10, 1)",
            "INSERT INTO orders (oid, uid) VALUES (11, 3)",
        ],
    )
}

fn ints(rows: Vec<Vec<Value>>) -> Vec<i64> {
    rows.into_iter()
        .map(|row| match row.first() {
            Some(Value::Int64(value)) => *value,
            other => panic!("expected an integer cell, got {other:?}"),
        })
        .collect()
}

#[test]
fn should_evaluate_correlated_exists_per_outer_row() {
    // Arrange
    let fixture = orders_fixture("correlated_exists");

    // Act
    let exists = ints(fixture.rows(
        "SELECT uid FROM users WHERE EXISTS \
             (SELECT 1 FROM orders WHERE orders.uid = users.uid) ORDER BY uid",
    ));
    let not_exists = ints(fixture.rows(
        "SELECT uid FROM users WHERE NOT EXISTS \
             (SELECT 1 FROM orders WHERE orders.uid = users.uid) ORDER BY uid",
    ));
    let unqualified_outer = ints(fixture.rows(
        "SELECT uid FROM users WHERE EXISTS \
             (SELECT 1 FROM orders WHERE orders.uid = users.uid AND uname = 'c') ORDER BY uid",
    ));
    let conjunct = ints(fixture.rows(
        "SELECT uid FROM users WHERE uid > 1 AND EXISTS \
             (SELECT 1 FROM orders WHERE orders.uid = users.uid) ORDER BY uid",
    ));

    let inner_scope_first = ints(fixture.rows(
        "SELECT uid FROM users WHERE EXISTS \
             (SELECT 1 FROM orders WHERE users.uid = 1 AND uid = 3) ORDER BY uid",
    ));

    // Assert
    assert_eq!(exists, vec![1, 3]);
    assert_eq!(not_exists, vec![2]);
    assert_eq!(unqualified_outer, vec![3]);
    assert_eq!(conjunct, vec![3]);
    assert_eq!(inner_scope_first, vec![1]);
}

#[test]
fn should_reject_ambiguous_outer_references_before_evaluating_correlated_rows() {
    // Arrange
    let fixture = sql_fixture(
        "ambiguous-outer-scope",
        &[
            "CREATE TABLE l (a INT)",
            "CREATE TABLE r (a INT)",
            "CREATE TABLE local_t (a INT)",
            "INSERT INTO local_t VALUES (1)",
        ],
    );
    let ambiguous = [
        "SELECT l.a FROM l JOIN r ON l.a = r.a WHERE EXISTS (SELECT 1 WHERE a = 1)",
        "SELECT (SELECT a) FROM l JOIN r ON l.a = r.a",
        "SELECT l.a FROM l JOIN r ON l.a = r.a WHERE 1 = ANY (SELECT a)",
    ];

    // Act
    let empty = ambiguous.map(|sql| fixture.error(sql).sql_state().to_owned());
    fixture
        .execute("INSERT INTO l VALUES (1)")
        .expect("left input");
    fixture
        .execute("INSERT INTO r VALUES (1)")
        .expect("right input");
    let populated = ambiguous.map(|sql| fixture.error(sql).sql_state().to_owned());
    let qualified =
        fixture.rows("SELECT l.a FROM l JOIN r ON l.a = r.a WHERE EXISTS (SELECT 1 WHERE l.a = 1)");
    let local = fixture.rows(
        "SELECT l.a FROM l JOIN r ON l.a = r.a WHERE EXISTS (SELECT 1 FROM local_t WHERE a = 1)",
    );

    // Assert
    assert_eq!(empty, ["42702", "42702", "42702"]);
    assert_eq!(populated, empty);
    assert_eq!(qualified, vec![vec![Value::Int64(1)]]);
    assert_eq!(local, qualified);
}

#[test]
fn should_allow_ancestor_fields_in_non_lateral_derived_queries() {
    // Arrange
    let fixture = sql_fixture(
        "non-lateral-ancestor-scope",
        &[
            "CREATE TABLE outer_values (a INT)",
            "INSERT INTO outer_values VALUES (1), (2)",
        ],
    );

    // Act
    let derived = fixture.rows(
        "SELECT l.a FROM outer_values AS l WHERE EXISTS (\
            SELECT 1 FROM (SELECT 1 AS n WHERE l.a = 1) AS q\
         ) ORDER BY l.a",
    );
    let lateral = fixture.rows(
        "SELECT l.a FROM outer_values AS l CROSS JOIN LATERAL (SELECT l.a AS n) AS q ORDER BY l.a",
    );
    let sibling =
        fixture.execute("SELECT l.a FROM outer_values AS l CROSS JOIN (SELECT l.a AS n) AS q");

    // Assert
    assert_eq!(derived, vec![vec![Value::Int64(1)]]);
    assert_eq!(lateral, vec![vec![Value::Int64(1)], vec![Value::Int64(2)]]);
    assert!(sibling.is_err(), "same-level sibling reads require LATERAL");
}

#[test]
fn should_offer_ancestor_fields_to_join_predicates() {
    // Arrange
    let fixture = sql_fixture("correlated-join-on-ancestor", &[]);

    // Act
    let inner = fixture.rows(
        "SELECT o.a FROM (VALUES (1), (2)) AS o(a) WHERE EXISTS (\
           SELECT 1 FROM (VALUES (1)) AS p(x) JOIN (VALUES (1)) AS q(y) \
             ON p.x = q.y AND q.y = a\
         ) ORDER BY o.a",
    );
    let where_control = fixture.rows(
        "SELECT o.a FROM (VALUES (1), (2)) AS o(a) WHERE EXISTS (\
           SELECT 1 FROM (VALUES (1)) AS p(x) JOIN (VALUES (1)) AS q(y) \
             ON p.x = q.y WHERE q.y = a\
         ) ORDER BY o.a",
    );
    let left = fixture.rows(
        "SELECT o.a FROM (VALUES (1), (2)) AS o(a) WHERE EXISTS (\
           SELECT 1 FROM (VALUES (1)) AS p(x) LEFT JOIN (VALUES (1)) AS q(y)\
             ON p.x = q.y AND q.y = o.a WHERE q.y IS NULL\
         ) ORDER BY o.a",
    );

    let joined_outer = fixture.rows(
        "SELECT o.a FROM (VALUES (1), (2)) AS o(a) CROSS JOIN (VALUES (9)) AS z(b) WHERE EXISTS (\
           SELECT 1 FROM (VALUES (1)) AS p(x) JOIN (VALUES (1)) AS q(y) \
             ON p.x = q.y AND q.y = a AND b = 9\
         ) ORDER BY o.a",
    );
    let ambiguous_outer = fixture.error(
        "SELECT o.a FROM (VALUES (1), (2)) AS o(a) CROSS JOIN (VALUES (9)) AS z(a) WHERE EXISTS (\
           SELECT 1 FROM (VALUES (1)) AS p(x) JOIN (VALUES (1)) AS q(y) \
             ON p.x = q.y AND q.y = a\
         )",
    );
    let local = fixture.rows(
        "SELECT o.a FROM (VALUES (1), (2)) AS o(a) CROSS JOIN (VALUES (9)) AS z(a) WHERE EXISTS (\
           SELECT 1 FROM (VALUES (1)) AS p(x) JOIN (VALUES (1)) AS q(a) \
             ON p.x = q.a AND p.x = a\
         ) ORDER BY o.a",
    );

    let nearest = fixture.rows(
        "SELECT o.a FROM (VALUES (1), (2)) AS o(a) CROSS JOIN (VALUES (9)) AS z(a) WHERE EXISTS (\
           SELECT 1 FROM (VALUES (1)) AS m(a) WHERE EXISTS (\
             SELECT 1 FROM (VALUES (1)) AS p(x) JOIN (VALUES (1)) AS q(y) \
               ON p.x = q.y AND q.y = a\
           )\
         ) ORDER BY o.a",
    );

    // Assert
    assert_eq!(inner, vec![vec![Value::Int64(1)]]);
    assert_eq!(where_control, inner);
    assert_eq!(left, vec![vec![Value::Int64(2)]]);
    assert_eq!(joined_outer, inner);
    assert_eq!(ambiguous_outer.sql_state(), "42702");
    assert_eq!(local, vec![vec![Value::Int64(1)], vec![Value::Int64(2)]]);
    assert_eq!(nearest, local);
}

#[test]
fn should_resolve_a_deep_derived_reference_from_its_nearest_scope() {
    // Arrange
    let fixture = sql_fixture("nearest-derived-ancestor-scope", &[]);

    // Act
    let nearest = fixture.rows(
        "SELECT l.a FROM (VALUES (1), (2)) AS l(a) WHERE EXISTS (\
           SELECT 1 FROM (VALUES (2)) AS l(a) WHERE EXISTS (\
             SELECT 1 FROM (SELECT 1 AS n WHERE l.a = 2) AS q\
           )\
         ) ORDER BY l.a",
    );
    let hidden = fixture.execute(
        "SELECT l.a FROM (VALUES (1), (2)) AS l(a) WHERE EXISTS (\
           SELECT 1 FROM (VALUES (2)) AS l(b) WHERE EXISTS (\
             SELECT 1 FROM (SELECT l.a AS n) AS q\
           )\
         )",
    );

    // Assert
    assert_eq!(nearest, vec![vec![Value::Int64(1)], vec![Value::Int64(2)]]);
    assert!(hidden.is_err());
}

#[test]
fn should_report_the_cause_of_a_correlated_subquery_error() {
    // Arrange
    let fixture = sql_fixture(
        "correlated-subquery-error-cause",
        &[
            "CREATE TABLE o (id INT)",
            "CREATE TABLE i (id INT, v INT)",
            "INSERT INTO o (id) VALUES (1)",
            "INSERT INTO i (id, v) VALUES (1, 5)",
        ],
    );
    let unknown_function = "SELECT (SELECT nofun(i.v) FROM i WHERE i.id = o.id) FROM o";
    let unknown_operator = "SELECT (SELECT i.v + 'x'::text FROM i WHERE i.id = o.id) FROM o";

    // Act
    let function_error = fixture.error(unknown_function);
    let operator_error = fixture.error(unknown_operator);
    let function_message = function_error.to_string();
    let operator_message = operator_error.to_string();

    // Assert
    assert_eq!(function_error.sql_state(), "42883");
    assert_eq!(operator_error.sql_state(), "42883");
    assert!(
        function_message.contains("nofun"),
        "message should name the function: {function_message}"
    );
    assert!(
        operator_message.contains('+'),
        "message should name the operator: {operator_message}"
    );
    for message in [&function_message, &operator_message] {
        assert!(
            !message.contains("__cassie_relation_alias_"),
            "message must not expose an internal alias: {message}"
        );
    }
}

#[test]
fn should_reject_shadowed_ancestor_columns_in_join_predicates() {
    // Arrange
    let fixture = sql_fixture("correlated-join-on-shadowed-alias", &[]);
    let shadowed = "SELECT o.a FROM (VALUES (1), (2)) AS o(a) WHERE EXISTS (\
                       SELECT 1 FROM (VALUES (1)) AS o(x) JOIN (VALUES (1)) AS q(y)\
                         ON o.x = q.y AND o.a = q.y\
                    ) ORDER BY o.a";
    let shadowed_derived = "SELECT o.a FROM (SELECT 1 AS a) AS o WHERE EXISTS (\
                               SELECT 1 FROM (SELECT 1 AS x) AS o JOIN (SELECT 1 AS y) AS q \
                                 ON o.x = q.y AND o.a = q.y\
                            )";
    let visible = "SELECT o.a FROM (VALUES (1), (2)) AS o(a) WHERE EXISTS (\
                      SELECT 1 FROM (VALUES (1)) AS p(x) JOIN (VALUES (1)) AS q(y)\
                        ON p.x = q.y AND o.a = q.y\
                   ) ORDER BY o.a";

    // Act
    let rejected = [shadowed, shadowed_derived].map(|sql| fixture.error(sql));
    let rows = fixture.rows(visible);

    // Assert
    assert_eq!(
        rejected.each_ref().map(cassie::CassieError::sql_state),
        ["42703", "42703"]
    );
    assert_eq!(rows, vec![vec![Value::Int64(1)]]);
}
