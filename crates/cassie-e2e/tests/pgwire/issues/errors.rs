//! Open issues about errors: each test shows the right answers.

use crate::support_sql_fixture::sql_fixture;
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

/// Refs #2269.
#[test]
fn should_report_an_unknown_column_inside_an_aggregate_of_a_joined_write() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
        "CREATE TABLE nov (id INT)",
    ]);
    let statement =
        sql("DELETE FROM held USING nov y WHERE held.id = y.id AND (SELECT count(y.v)) = 1")
            .fails("42703");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2277.
#[test]
fn should_name_the_function_or_operator_as_well_as_no_internal_alias() {
    // Arrange
    let fixture = sql_fixture(
        "correlated-subquery-error",
        &["CREATE TABLE o (id INT)", "CREATE TABLE i (id INT, v INT)"],
    );

    // Act
    let errors = [
        (
            "SELECT (SELECT nofun(i.v) FROM i WHERE i.id = o.id) FROM o",
            "nofun",
        ),
        (
            "SELECT (SELECT i.v + true FROM i WHERE i.id = o.id) FROM o",
            "+",
        ),
    ]
    .map(|(statement, named)| (fixture.error(statement).to_string(), named));

    // Assert
    for (message, named) in errors {
        assert!(message.contains(named), "{message}");
        assert!(!message.contains("__cassie_relation_alias_"), "{message}");
    }
}

/// Refs #2381.
#[test]
fn should_report_a_missing_column_in_each_statement_that_names_one() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (id INT PRIMARY KEY, a INT)"]);
    let script = [
        sql("INSERT INTO t (id, zz) VALUES (1, 2)").fails("42703"),
        sql("UPDATE t SET zz = 1").fails("42703"),
        sql("COPY t (id, zz) FROM STDIN").fails("42703"),
        sql("INSERT INTO t (id) VALUES (1) RETURNING zz").fails("42703"),
        sql("INSERT INTO t (id) VALUES (1) ON CONFLICT (zz) DO NOTHING").fails("42703"),
        sql("ALTER TABLE t ALTER COLUMN zz TYPE INT").fails("42703"),
        sql("ALTER TABLE t ALTER COLUMN zz SET DEFAULT 1").fails("42703"),
        sql("ALTER TABLE t ALTER COLUMN zz SET NOT NULL").fails("42703"),
        sql("ALTER TABLE t RENAME COLUMN zz TO b").fails("42703"),
        sql("CREATE TABLE r1 (x INT REFERENCES t(zz))").fails("42703"),
        sql("INSERT INTO t (id, a, zz) VALUES ($1, $2, $3)")
            .bind(&["1", "2", "3"])
            .fails("42703"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2381.
#[test]
fn should_use_the_error_codes_of_postgresql_for_other_common_mistakes() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, a INT)",
        "CREATE VIEW vv AS SELECT 1",
        "CREATE SCHEMA ss",
    ]);
    let script = [
        sql("ALTER TABLE t RENAME COLUMN a TO id").fails("42701"),
        sql("CREATE VIEW vv AS SELECT 1").fails("42P07"),
        sql("CREATE SCHEMA ss").fails("42P06"),
        sql("CREATE TABLE two (a INT PRIMARY KEY, b INT PRIMARY KEY)").fails("42P16"),
        sql("CREATE TABLE r2 (x INT REFERENCES t(a))").fails("42830"),
        sql("SELECT abs('a'::text)").fails("42883"),
        sql("SELECT 1 + 'x'::text").fails("42883"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2381.
#[test]
fn should_send_the_notice_of_each_drop_if_exists_of_a_missing_object() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (id INT)"]);
    let script = [
        (
            "DROP TABLE IF EXISTS missing",
            r#"table "missing" does not exist, skipping"#,
            "DROP TABLE",
        ),
        (
            "DROP VIEW IF EXISTS missing",
            r#"view "missing" does not exist, skipping"#,
            "DROP VIEW",
        ),
        (
            "DROP SEQUENCE IF EXISTS missing",
            r#"sequence "missing" does not exist, skipping"#,
            "DROP SEQUENCE",
        ),
        (
            "DROP SCHEMA IF EXISTS missing",
            r#"schema "missing" does not exist, skipping"#,
            "DROP SCHEMA",
        ),
        (
            "DROP TYPE IF EXISTS missing",
            r#"type "missing" does not exist, skipping"#,
            "DROP TYPE",
        ),
        (
            "ALTER TABLE t DROP COLUMN IF EXISTS missing",
            r#"column "missing" of relation "t" does not exist, skipping"#,
            "ALTER TABLE",
        ),
        (
            "ALTER TABLE t DROP CONSTRAINT IF EXISTS missing",
            r#"constraint "missing" of relation "t" does not exist, skipping"#,
            "ALTER TABLE",
        ),
    ]
    .map(|(statement, notice, tag)| {
        sql(statement)
            .notifies(&format!("NOTICE 00000: {notice}"))
            .completes(tag)
    });

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2468.
#[test]
fn should_refuse_wrong_operand_types_in_every_kind_of_write() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE tt (id INT PRIMARY KEY, n TEXT, i INT)",
        "INSERT INTO tt VALUES (1, 'alice', 5)",
    ]);
    let script = [
        sql("UPDATE tt SET n = n - 1").fails("42883"),
        sql("UPDATE tt SET n = n / 2").fails("42883"),
        sql("UPDATE tt SET n = n + n").fails("42883"),
        sql("UPDATE tt SET n = n + 1 WHERE id = $1")
            .bind(&["1"])
            .fails("42883"),
        sql("UPDATE tt SET n = n + $1").bind(&["1"]).fails("42883"),
        // The unknown literal is read as an integer.
        sql("INSERT INTO tt (id, n) VALUES (2, 'x' + 1)").fails("22P02"),
        sql("INSERT INTO tt (id, n) VALUES (1, 'a') ON CONFLICT (id) DO UPDATE SET n = tt.n + 1")
            .fails("42883"),
        sql("MERGE INTO tt USING (SELECT 1 AS k) s ON tt.id = s.k \
             WHEN MATCHED THEN UPDATE SET n = tt.n + 1")
        .fails("42883"),
        sql("UPDATE tt SET i = 1 WHERE id = 1 RETURNING n + 1").fails("42883"),
        sql("DELETE FROM tt WHERE id = 1 RETURNING n + 1").fails("42883"),
        sql("INSERT INTO tt (id, n) VALUES (4, 'd') RETURNING n * 2").fails("42883"),
        sql("SELECT id, n, i FROM tt ORDER BY id").returns(&["1|alice|5"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2581.
#[test]
fn should_keep_the_code_of_no_action_as_well_as_report_a_restricted_update() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE acc (id INT PRIMARY KEY)",
        "CREATE TABLE mv (a INT REFERENCES acc ON UPDATE RESTRICT)",
        "CREATE TABLE na (id INT PRIMARY KEY)",
        "CREATE TABLE nb (a INT REFERENCES na)",
        "INSERT INTO acc VALUES (1)",
        "INSERT INTO mv VALUES (1)",
        "INSERT INTO na VALUES (1)",
        "INSERT INTO nb VALUES (1)",
    ]);
    let script = [
        sql("UPDATE acc SET id = 2 WHERE id = 1").fails("23001"),
        sql("DELETE FROM na").fails("23503"),
        sql("UPDATE na SET id = 2").fails("23503"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2581.
#[test]
fn should_report_invalid_json_in_a_write_as_bad_data() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE b (id INT PRIMARY KEY, j JSON, jb JSONB)",
        "INSERT INTO b (id) VALUES (1)",
        "PREPARE p AS INSERT INTO b (id, jb) VALUES (2, $1)",
    ]);
    let script = [
        sql("INSERT INTO b (id, jb) VALUES (3, '{bad}')").fails("22P02"),
        sql("INSERT INTO b (id, j) VALUES (3, '{bad}')").fails("22P02"),
        sql(r#"UPDATE b SET jb = '{"a":}' WHERE id = 1"#).fails("22P02"),
        sql("EXECUTE p('{bad}')").fails("22P02"),
        sql("SELECT '{bad}'::jsonb").fails("22P02"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2612.
#[test]
fn should_refuse_aggregates_as_well_as_windows_on_an_empty_table() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (id INT PRIMARY KEY, a INT)"]);
    let script = [
        sql("SELECT id FROM t WHERE max(a) = 5").fails("42803"),
        sql("SELECT t.id FROM t JOIN t u ON max(t.a) = u.a").fails("42803"),
        sql("DELETE FROM t WHERE max(a) = 5").fails("42803"),
        sql("UPDATE t SET a = max(a)").fails("42803"),
        sql("SELECT id FROM t WHERE row_number() OVER () = 1").fails("42P20"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2612. A control: the aggregate belongs to the outer query.
#[test]
fn should_keep_an_outer_aggregate_inside_a_subquery_of_having() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, a INT)",
        "INSERT INTO t VALUES (1, 1), (2, 5)",
    ]);
    let statement = sql(
        "SELECT a FROM t GROUP BY a HAVING EXISTS (SELECT 1 FROM t u WHERE u.a = max(t.a)) \
         ORDER BY a",
    )
    .returns(&["1", "5"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2381.
#[test]
fn should_send_the_drop_notice_for_what_the_transaction_has_changed() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (a INT, b INT)"]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("ALTER TABLE t DROP COLUMN IF EXISTS b").completes("ALTER TABLE"),
        sql("ALTER TABLE t DROP COLUMN IF EXISTS b")
            .notifies(r#"NOTICE 00000: column "b" of relation "t" does not exist, skipping"#)
            .completes("ALTER TABLE"),
        sql("ROLLBACK").completes("ROLLBACK"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
