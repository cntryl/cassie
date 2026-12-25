//! A RIGHT or FULL JOIN LATERAL may not read the left side, as in PostgreSQL.
use super::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn fixture(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE rl (id INT, n INT)",
            "INSERT INTO rl VALUES (1, 2)",
        ],
    )
}

#[test]
fn should_resolve_a_quoted_mixed_case_table_in_a_lateral_subquery() {
    // Arrange
    let fixture = sql_fixture(
        "issue-2201-lateral-quoted-table",
        &[
            r#"CREATE TABLE "TW" (k INT PRIMARY KEY, v INT)"#,
            "CREATE TABLE s (k INT, w INT)",
            r#"INSERT INTO "TW" VALUES (1, 100)"#,
            "INSERT INTO s VALUES (7, 70)",
        ],
    );

    // Act
    let independent = fixture.rows(
        r#"SELECT * FROM s CROSS JOIN LATERAL
           (SELECT "TW".v FROM "TW" WHERE "TW".k = 1) l"#,
    );
    let correlated = fixture.rows(
        r#"SELECT s.k, s.w, l.v FROM s CROSS JOIN LATERAL
           (SELECT "TW".v, s.w AS outer_w FROM "TW" WHERE "TW".k = 1) l"#,
    );

    // Assert
    assert_eq!(
        independent,
        vec![vec![Value::Int64(7), Value::Int64(70), Value::Int64(100)]]
    );
    assert_eq!(
        correlated,
        vec![vec![Value::Int64(7), Value::Int64(70), Value::Int64(100)]]
    );
}

#[test]
fn should_reject_right_join_lateral_function_that_reads_the_left_side() {
    // Arrange
    let fixture = fixture("lateral-right-function");

    // Act
    let error = fixture.error(
        "SELECT rl.id, g.v FROM rl RIGHT JOIN LATERAL generate_series(1, rl.n) AS g(v) ON true",
    );

    // Assert
    assert_eq!(error.sql_state(), "42P01");
}

#[test]
fn should_reject_full_join_lateral_function_that_reads_the_left_side() {
    // Arrange
    let fixture = fixture("lateral-full-function");

    // Act
    let error = fixture.error(
        "SELECT rl.id, g.v FROM rl FULL JOIN LATERAL generate_series(1, rl.n) AS g(v) ON true",
    );

    // Assert
    assert_eq!(error.sql_state(), "42P01");
}

#[test]
fn should_reject_right_join_lateral_subquery_that_reads_the_left_side() {
    // Arrange
    let fixture = fixture("lateral-right-subquery");

    // Act
    let error = fixture
        .error("SELECT rl.id, d.x FROM rl RIGHT JOIN LATERAL (SELECT rl.n AS x) AS d ON true");

    // Assert
    assert_eq!(error.sql_state(), "42P01");
}

#[test]
fn should_accept_right_join_lateral_function_that_ignores_the_left_side() {
    // Arrange
    let fixture = fixture("lateral-right-independent");

    // Act
    let rows = fixture
        .rows("SELECT rl.id, g.v FROM rl RIGHT JOIN LATERAL generate_series(1, 2) AS g(v) ON true");

    // Assert
    assert_eq!(
        rows,
        vec![
            vec![Value::Int64(1), Value::Int64(1)],
            vec![Value::Int64(1), Value::Int64(2)],
        ]
    );
}

#[test]
fn should_accept_left_join_lateral_function_that_reads_the_left_side() {
    // Arrange
    let fixture = fixture("lateral-left-reads");

    // Act
    let rows = fixture.rows(
        "SELECT rl.id, g.v FROM rl LEFT JOIN LATERAL generate_series(1, rl.n) AS g(v) ON true",
    );

    // Assert
    assert_eq!(
        rows,
        vec![
            vec![Value::Int64(1), Value::Int64(1)],
            vec![Value::Int64(1), Value::Int64(2)],
        ]
    );
}

#[test]
fn should_preserve_nested_type_metadata_after_join_reordering() {
    // Arrange
    let fixture = sql_fixture(
        "ordered-joins-mixed-fields",
        &[
            "CREATE TABLE mixed_join (id INT PRIMARY KEY, j JSONB, a INT[])",
            "INSERT INTO mixed_join VALUES (2, '{\"x\":2}', ARRAY[9]), (1, '{}', ARRAY[4])",
        ],
    );

    // Act
    let ordinary = fixture.rows(
        "SELECT h.id, u.x FROM mixed_join AS h LEFT JOIN (SELECT 4 AS x) AS u \
         ON TRUE ORDER BY h.id",
    );
    let lateral = fixture.rows(
        "SELECT h.id, u.x FROM mixed_join AS h LEFT JOIN LATERAL unnest(h.a) AS u(x) \
         ON TRUE ORDER BY h.id",
    );

    // Assert
    assert_eq!(
        ordinary,
        vec![
            vec![Value::Int64(1), Value::Int64(4)],
            vec![Value::Int64(2), Value::Int64(4)],
        ]
    );
    assert_eq!(
        lateral,
        vec![
            vec![Value::Int64(1), Value::Int64(4)],
            vec![Value::Int64(2), Value::Int64(9)],
        ]
    );
}

#[test]
fn should_run_a_lateral_subquery_only_for_rows_that_pass_the_filter() {
    // Arrange
    let fixture = sql_fixture(
        "lateral-subquery-filter",
        &[
            "CREATE TABLE riders (id BIGINT PRIMARY KEY, home BIGINT)",
            "CREATE TABLE trips (id BIGINT PRIMARY KEY, rider BIGINT, fare BIGINT)",
            "INSERT INTO riders SELECT i, i % 5 FROM generate_series(1, 40) AS g(i)",
            "INSERT INTO trips SELECT i, i % 20 + 1, i FROM generate_series(1, 200) AS g(i)",
        ],
    );
    let read = |join: &str| {
        let sql = format!(
            "SELECT r.id, l.top FROM riders r {join} JOIN LATERAL \
             (SELECT max(t.fare) AS top FROM trips t WHERE t.rider = r.id) l ON true \
             WHERE r.id IN (7, 30) ORDER BY r.id"
        );
        let before = fixture.cassie.midge.query_scan_entries_for_diagnostics();
        let rows = fixture.rows(&sql);
        let after = fixture.cassie.midge.query_scan_entries_for_diagnostics();
        (rows, after - before)
    };

    // Act
    let answers = ["INNER", "LEFT"].map(|join| (join, read(join)));

    // Assert
    for (join, (rows, entries)) in answers {
        let expected = [
            [Value::Int64(7), Value::Int64(186)],
            [Value::Int64(30), Value::Null],
        ];
        assert_eq!(rows, expected, "{join}");
        // Two of the 40 riders pass, and each reads the 200 trips once.
        assert!(entries < 1000, "{join}: {entries} entries");
    }
}
