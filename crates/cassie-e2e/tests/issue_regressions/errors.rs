//! Open issues about errors: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2269.
#[test]
fn should_report_an_unknown_column_in_a_write() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE held (id INT PRIMARY KEY, v INT)"]);
    let script = [
        sql("DELETE FROM held WHERE nope = $1")
            .bind(&["1"])
            .fails("42703"),
        sql("UPDATE held SET v = nope + $1")
            .bind(&["1"])
            .fails("42703"),
        sql("UPDATE held SET nope = $1").bind(&["1"]).fails("42703"),
        sql("INSERT INTO held (nope) VALUES ($1)")
            .bind(&["1"])
            .fails("42703"),
        sql("UPDATE held SET nope = 1").fails("42703"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2277.
#[test]
fn should_report_the_cause_of_an_error_in_a_correlated_subquery() {
    // Arrange
    let mut database =
        Database::with(&["CREATE TABLE o (id INT)", "CREATE TABLE i (id INT, v INT)"]);
    let script = [
        sql("SELECT (SELECT nofun(i.v) FROM i WHERE i.id = o.id) FROM o").fails("42883"),
        sql("SELECT (SELECT i.v + 'x'::text FROM i WHERE i.id = o.id) FROM o").fails("42883"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2381.
#[test]
fn should_use_the_error_codes_of_postgresql_for_schema_changes() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (id INT, n INT, g TEXT)"]);
    let script = [
        sql("ALTER TABLE t ADD COLUMN n INT").fails("42701"),
        sql("ALTER TABLE t DROP COLUMN missing").fails("42703"),
        sql("ALTER TABLE t ADD CHECK (missing > 0)").fails("42703"),
        sql("CREATE TABLE t (id INT)").fails("42P07"),
        sql("ALTER TABLE t DROP CONSTRAINT missing").fails("42704"),
        sql("DROP INDEX IF EXISTS missing")
            .notifies(r#"NOTICE 00000: index "missing" does not exist, skipping"#)
            .completes("DROP INDEX"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2381.
#[test]
fn should_use_the_error_codes_of_postgresql_for_window_calls() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (id INT, n INT, g TEXT)"]);
    let script = [
        sql("SELECT sum(n) OVER nope FROM t").fails("42704"),
        sql("SELECT upper(g) OVER () FROM t").fails("42809"),
        sql("SELECT lag(n) FROM t").fails("42809"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2468.
#[test]
fn should_refuse_arithmetic_on_wrong_operand_types_in_writes() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE tt (id INT PRIMARY KEY, n TEXT, i INT, j JSONB)",
        r#"INSERT INTO tt VALUES (1, 'alice', 5, '{"a": "x"}'), (2, 'bob', 6, '{"a": "x"}')"#,
    ]);
    let script = [
        sql("UPDATE tt SET n = n + 1 WHERE id = 2").fails("42883"),
        sql("UPDATE tt SET n = n - 1 WHERE id = 2").fails("42883"),
        sql("UPDATE tt SET n = n * 2 WHERE id = 2").fails("42883"),
        sql("UPDATE tt SET n = n / 2 WHERE id = 2").fails("42883"),
        sql("UPDATE tt SET n = n + n WHERE id = 2").fails("42883"),
        sql("UPDATE tt SET i = i + 'abc'::text WHERE id = 2").fails("42883"),
        sql("UPDATE tt SET i = i + (j->>'a') WHERE id = 2").fails("42883"),
        sql("UPDATE tt SET j = j + 1 WHERE id = 2").fails("42883"),
        sql("DELETE FROM tt WHERE (n + 1) IS NULL").fails("42883"),
        sql("INSERT INTO tt (id, i) VALUES (3, 1 + 'x'::text)").fails("42883"),
        sql(
            "INSERT INTO tt (id, i) VALUES (1, 7) ON CONFLICT (id) DO UPDATE \
           SET i = tt.i + 'x'::text",
        )
        .fails("42883"),
        sql("UPDATE tt SET i = tt.i + s.v FROM (VALUES ('x'::text)) s(v) WHERE id = 1")
            .fails("42883"),
        sql(
            "MERGE INTO tt t USING (VALUES ('x'::text)) s(v) ON t.id = 1 \
           WHEN MATCHED THEN UPDATE SET i = t.i + s.v",
        )
        .fails("42883"),
        sql(
            "MERGE INTO tt t USING (VALUES (3, 'x'::text)) s(id, v) ON t.id = s.id \
           WHEN NOT MATCHED THEN INSERT (id, i) VALUES (s.id, s.v + 1)",
        )
        .fails("42883"),
        sql("UPDATE tt SET i = i WHERE id = 1 RETURNING i + 'x'::text").fails("42883"),
        sql("DELETE FROM tt WHERE id = 2 RETURNING i + 'x'::text").fails("42883"),
        sql("INSERT INTO tt (id, i) VALUES (3, 7) RETURNING i + 'x'::text").fails("42883"),
        sql("SELECT i + 'x'::text FROM tt").fails("42883"),
        sql("SELECT id, n, i, j->>'a' FROM tt ORDER BY id").returns(&["1|alice|5|x", "2|bob|6|x"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2534.
#[test]
fn should_report_a_missing_table_before_the_type_of_a_parameter() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("INSERT INTO nope (a) VALUES ($1)")
            .bind(&["1"])
            .fails("42P01"),
        sql("DELETE FROM nope WHERE a = $1")
            .bind(&["1"])
            .fails("42P01"),
        sql("UPDATE nope SET a = $1").bind(&["1"]).fails("42P01"),
        sql("SELECT * FROM nope WHERE a = $1")
            .bind(&["1"])
            .fails("42P01"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2581.
#[test]
fn should_report_a_restricted_delete_with_its_own_code() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE acc (id INT PRIMARY KEY)",
        "CREATE TABLE mv (id INT PRIMARY KEY, a INT REFERENCES acc ON DELETE RESTRICT)",
        "INSERT INTO acc VALUES (1)",
        "INSERT INTO mv VALUES (1, 1)",
    ]);
    let statement = sql("DELETE FROM acc WHERE id = 1").fails("23001");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2581.
#[test]
fn should_report_the_drop_of_a_referenced_table_with_its_own_code() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE acc (id INT PRIMARY KEY)",
        "CREATE TABLE mv (id INT PRIMARY KEY, a INT REFERENCES acc)",
    ]);
    let statement = sql("DROP TABLE acc").fails("2BP01");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2612.
#[test]
fn should_refuse_an_aggregate_in_where_before_the_query_runs() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (id INT PRIMARY KEY, a INT)"]);
    let script = [
        sql("SELECT count(*) FROM t WHERE count(*) > 1").fails("42803"),
        sql("INSERT INTO t VALUES (1, 1), (2, 5)").completes("INSERT 0 2"),
        sql("SELECT id FROM t WHERE max(a) = 5").fails("42803"),
        sql("SELECT id FROM t WHERE sum(a) = 6").fails("42803"),
        sql("SELECT t.id FROM t JOIN t u ON max(t.a) = u.a").fails("42803"),
        sql("DELETE FROM t WHERE max(a) = 5").fails("42803"),
        sql("UPDATE t SET a = 3 WHERE count(*) > 1").fails("42803"),
        sql("UPDATE t SET a = max(a)").fails("42803"),
        sql("SELECT id FROM t WHERE row_number() OVER () = 1").fails("42P20"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
