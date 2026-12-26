//! Defects that are known but have no issue of their own.

use crate::support_sql_script::{sql, Database};

const PARENT_AND_CHILD: [&str; 4] = [
    "CREATE TABLE parent (id INT PRIMARY KEY)",
    "CREATE TABLE child (id INT PRIMARY KEY, parent INT REFERENCES parent (id))",
    "INSERT INTO parent VALUES (1), (2)",
    "INSERT INTO child VALUES (1, 1)",
];

/// The check at `COMMIT` still finds the truncated child rows and fails with `23503`.
/// Found in the review of #2626.
#[test]
fn should_delete_a_parent_whose_children_were_truncated_in_the_transaction() {
    // Arrange
    let mut database = Database::with(&PARENT_AND_CHILD);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("TRUNCATE child").completes("TRUNCATE TABLE"),
        sql("DELETE FROM parent WHERE id = 1").completes("DELETE 1"),
        sql("COMMIT").completes("COMMIT"),
        sql("SELECT id FROM parent").returns(&["2"]),
        sql("SELECT count(*) FROM child").returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// The same check for a parent key that moves. Found in the review of #2626.
#[test]
fn should_move_a_parent_key_whose_children_were_truncated_in_the_transaction() {
    // Arrange
    let mut database = Database::with(&PARENT_AND_CHILD);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("TRUNCATE child").completes("TRUNCATE TABLE"),
        sql("UPDATE parent SET id = 10 WHERE id = 1").completes("UPDATE 1"),
        sql("INSERT INTO child VALUES (1, 10)").completes("INSERT 0 1"),
        sql("COMMIT").completes("COMMIT"),
        sql("SELECT id, parent FROM child").returns(&["1|10"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2626.
#[test]
fn should_check_new_children_after_a_truncate_hides_the_old_ones() {
    // Arrange
    let mut database = Database::with(&PARENT_AND_CHILD);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("TRUNCATE child").completes("TRUNCATE TABLE"),
        sql("INSERT INTO child VALUES (2, 2)").completes("INSERT 0 1"),
        sql("DELETE FROM parent WHERE id = 2").fails("23503"),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql("SELECT id, parent FROM child").returns(&["1|1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Old rows show NULL in the new column until `COMMIT`, and an `UPDATE` stores results of that NULL.
#[test]
fn should_read_the_default_of_a_column_added_in_a_repeatable_read_transaction() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 1), (2, 2)",
    ]);
    let script = [
        sql("BEGIN ISOLATION LEVEL REPEATABLE READ").completes("BEGIN"),
        sql("SELECT id FROM t ORDER BY id").returns(&["1", "2"]),
        sql("ALTER TABLE t ADD COLUMN c INT DEFAULT 7").completes("ALTER TABLE"),
        sql("SELECT id, n, c FROM t ORDER BY id").returns(&["1|1|7", "2|2|7"]),
        sql("SELECT id, n, c FROM t WHERE id = 2").returns(&["2|2|7"]),
        sql("UPDATE t SET n = n + c").completes("UPDATE 2"),
        sql("COMMIT").completes("COMMIT"),
        sql("SELECT id, n, c FROM t ORDER BY id").returns(&["1|8|7", "2|9|7"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// `COMMIT` fails with `40001` although no other session is there.
#[test]
fn should_commit_a_truncate_after_a_column_with_a_default_was_added() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 1), (2, 2)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("ALTER TABLE t ADD COLUMN c INT DEFAULT 7").completes("ALTER TABLE"),
        sql("TRUNCATE t").completes("TRUNCATE TABLE"),
        sql("INSERT INTO t (id, n) VALUES (3, 3)").completes("INSERT 0 1"),
        sql("COMMIT").completes("COMMIT"),
        sql("SELECT id, n, c FROM t").returns(&["3|3|7"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// The column is described as `text`.
#[test]
fn should_describe_the_current_schema_as_a_name() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT current_database()")
            .types(&[19])
            .returns(&["postgres"]),
        sql("SELECT current_schema()")
            .types(&[19])
            .returns(&["public"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// A timestamp from an array is read as UTC, and a timestamp column in the zone of the session.
#[test]
fn should_convert_an_array_element_in_the_time_zone_of_the_session() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE source (id INT PRIMARY KEY, times TIMESTAMP[])",
        "CREATE TABLE target (id INT PRIMARY KEY, at TIMESTAMPTZ)",
        "INSERT INTO source VALUES (1, '{2026-07-04 10:00}')",
    ]);
    let script = [
        sql("SET TimeZone = 'America/New_York'").completes("SET"),
        sql("INSERT INTO target SELECT id, times[1] FROM source").completes("INSERT 0 1"),
        sql("SELECT at FROM target").returns(&["2026-07-04 10:00:00-04"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// The constant is read again in the zone of each reader and of each `EXECUTE`.
#[test]
fn should_keep_a_time_constant_of_a_view_or_a_prepared_statement() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, at TIMESTAMPTZ)",
        "INSERT INTO t VALUES (1, '2026-01-05 10:00Z')",
    ]);
    let script = [
        sql("SET TimeZone = 'UTC'").completes("SET"),
        sql("CREATE VIEW v AS SELECT id FROM t WHERE at = '2026-01-05 10:00'")
            .completes("CREATE VIEW"),
        sql("PREPARE p AS INSERT INTO t VALUES (2, '2026-03-03 10:00')").completes("PREPARE"),
        sql("PREPARE p2 (int) AS INSERT INTO t (at, id) VALUES ('2026-03-04 10:00', $1)")
            .completes("PREPARE"),
        sql(
            "CREATE VIEW v2 AS SELECT id, '2026-01-05 10:00' AS note FROM t \
             WHERE at = '2026-01-05 10:00'",
        )
        .completes("CREATE VIEW"),
        sql("CREATE VIEW v3 AS SELECT id FROM t WHERE '2026-01-05 10:00' = at")
            .completes("CREATE VIEW"),
        sql(
            "CREATE VIEW v4 AS SELECT at = '2026-01-05 10:00' AS ok FROM t \
             WHERE at = '2026-01-05 10:00'",
        )
        .completes("CREATE VIEW"),
        sql(r#"CREATE TABLE quoted_at ("At" TIMESTAMPTZ)"#).completes("CREATE TABLE"),
        sql(r#"PREPARE p3 AS INSERT INTO quoted_at ("At") VALUES ('2026-03-03 10:00')"#)
            .completes("PREPARE"),
        sql("SELECT id FROM v").returns(&["1"]),
        sql("SET TimeZone = 'America/New_York'").completes("SET"),
        sql("SELECT id FROM v").returns(&["1"]),
        sql("EXECUTE p").completes("INSERT 0 1"),
        sql("SELECT at FROM t WHERE id = 2").returns(&["2026-03-03 05:00:00-05"]),
        sql("EXECUTE p2(3)").completes("INSERT 0 1"),
        sql("SELECT at FROM t WHERE id = 3").returns(&["2026-03-04 05:00:00-05"]),
        sql("SELECT id, note FROM v2").returns(&["1|2026-01-05 10:00"]),
        sql("SELECT id FROM v3").returns(&["1"]),
        sql("SELECT ok FROM v4").returns(&["t"]),
        sql("EXECUTE p3").completes("INSERT 0 1"),
        sql(r#"SELECT "At" FROM quoted_at"#).returns(&["2026-03-03 05:00:00-05"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// The precision of a column rounds what it stores, not what it is compared with.
#[test]
fn should_not_round_the_time_constant_of_a_view_to_the_precision_of_the_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT, at TIMESTAMPTZ(0))",
        "INSERT INTO t VALUES (1, '2026-01-05 10:00:01Z')",
    ]);
    let script = [
        sql("SET TimeZone = 'UTC'").completes("SET"),
        sql("CREATE VIEW v AS SELECT id FROM t WHERE at = '2026-01-05 10:00:00.6'")
            .completes("CREATE VIEW"),
        sql("SELECT id FROM v").returns_nothing(),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// `app.ev` has the column of the same name that is a time.
#[test]
fn should_keep_the_text_constant_of_a_view_on_the_relation_of_the_search_path() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA app",
        "CREATE TABLE app.ev (id INT, at TIMESTAMPTZ)",
        "CREATE TABLE public.ev (id INT, at TEXT)",
        "INSERT INTO public.ev VALUES (1, '2026-01-05 10:00')",
    ]);
    let script = [
        sql("SET TimeZone = 'UTC'").completes("SET"),
        sql("CREATE VIEW v AS SELECT id FROM ev WHERE at = '2026-01-05 10:00'")
            .completes("CREATE VIEW"),
        sql("SELECT id FROM v").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// The same string is a time beside one column and text beside another.
#[test]
fn should_tell_the_time_constants_of_a_definition_from_equal_strings() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TYPE word AS ENUM ('now', 'later')",
        "CREATE TABLE t (id INT, at TIMESTAMPTZ, state word)",
        "INSERT INTO t VALUES (1, '2026-01-05 10:00Z', 'now')",
        "CREATE TABLE logs (at TEXT)",
        "INSERT INTO logs VALUES ('2026-01-05 10:00')",
    ]);
    let definitions = [
        "CREATE VIEW nested AS SELECT id FROM t WHERE at = '2026-01-05 10:00' \
         AND EXISTS (SELECT 1 FROM logs WHERE at = '2026-01-05 10:00')",
        "CREATE VIEW joined AS SELECT t.id FROM t JOIN logs l ON true \
         WHERE t.at = '2026-01-05 10:00' AND l.at = '2026-01-05 10:00'",
        "CREATE VIEW ranges AS SELECT id FROM t \
         WHERE at BETWEEN '2026-01-05 10:00' AND '2026-01-05 10:30' \
         AND at IN ('2026-01-05 10:00', '2026-01-05 11:00')",
        "CREATE VIEW labels AS SELECT id FROM t \
         WHERE state = 'now' AND at = '2026-01-05 10:00'",
        "CREATE VIEW grouped AS SELECT at = '2026-01-05 10:00' AS ok, count(*) AS n FROM t \
         GROUP BY at = '2026-01-05 10:00'",
        "CREATE VIEW derived AS SELECT x.id FROM \
         (SELECT id FROM t WHERE at = '2026-01-05 10:00') x",
        "CREATE VIEW casts AS SELECT '2026-01-05 10:00'::timestamptz AS at, \
         '2026-01-05 10:00' AS note",
    ];
    let mut script = vec![sql("SET TimeZone = 'UTC'").completes("SET")];
    script.extend(definitions.map(|definition| sql(definition).completes("CREATE VIEW")));
    script.extend([
        sql("PREPARE p AS UPDATE t SET at = '2026-01-05 11:00' \
             WHERE at = '2026-01-05 10:00'")
        .completes("PREPARE"),
        sql("SET TimeZone = 'America/New_York'").completes("SET"),
        sql("SELECT id FROM nested").returns(&["1"]),
        sql("SELECT id FROM joined").returns(&["1"]),
        sql("SELECT id FROM ranges").returns(&["1"]),
        sql("SELECT id FROM labels").returns(&["1"]),
        sql("SELECT ok, n FROM grouped").returns(&["t|1"]),
        sql("SELECT id FROM derived").returns(&["1"]),
        sql("SELECT at, note FROM casts").returns(&["2026-01-05 05:00:00-05|2026-01-05 10:00"]),
        sql("EXECUTE p").completes("UPDATE 1"),
        sql("SELECT at FROM t").returns(&["2026-01-05 06:00:00-05"]),
    ]);

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Every row but the last one of the statement sees a later value of the sequence.
#[test]
fn should_return_the_sequence_value_of_each_updated_row() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SEQUENCE s",
        "CREATE TABLE t (id INT PRIMARY KEY, n BIGINT)",
        "INSERT INTO t VALUES (1, 0), (2, 0), (3, 0)",
    ]);
    let script = [
        sql("UPDATE t SET n = nextval('s') RETURNING n = currval('s')").returns(&["t", "t", "t"]),
        sql("UPDATE t SET n = nextval('s') RETURNING n = lastval()").returns(&["t", "t", "t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Each further operand multiplies the time by about four: 13 columns take seconds, 18 give no
/// answer in 40 seconds. The timeout only makes the test end early.
#[test]
fn should_add_many_columns_in_one_expression() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (n INT)", "INSERT INTO t VALUES (1)"]);
    let script = [
        sql("SET statement_timeout = '1s'").completes("SET"),
        sql("SELECT n + n + n + n + n + n + n + n + n + n + n + n + n FROM t").returns(&["13"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// The same for `||` and for constants.
#[test]
fn should_join_many_texts_in_one_expression() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (s TEXT)", "INSERT INTO t VALUES ('ab')"]);
    let script = [sql("SET statement_timeout = '1s'").completes("SET"),sql("SELECT length(s || s || s || s || s || s || s || s || s || s || s || s || s || s || s || s || s || s) FROM t").returns(&["36"])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// One NULL stands for each wildcard, without an error.
#[test]
fn should_return_every_column_of_both_row_images() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 2), (3, 4)",
        "CREATE TABLE s (id INT PRIMARY KEY, m INT)",
        "INSERT INTO s VALUES (1, 10)",
    ]);
    let script = [
        sql("UPDATE t SET n = 5 WHERE id = 3 RETURNING WITH (OLD AS o, NEW AS n) o.*, n.*")
            .returns(&["3|4|3|5"]),
        sql("DELETE FROM t USING s WHERE s.id = t.id RETURNING WITH (OLD AS o, NEW AS n) o.*, n.*")
            .returns(&["1|2|NULL|NULL"]),
        sql("INSERT INTO t VALUES (4, 8) RETURNING old.*, new.*")
            .names(&["id", "n", "id", "n"])
            .types(&[23, 23, 23, 23])
            .returns(&["NULL|NULL|4|8"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// The statement writes its rows and returns NULL for each of them.
#[test]
fn should_refuse_an_aggregate_in_returning() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 2), (3, 4)",
    ]);
    let script = [
        sql("UPDATE t SET n = 0 RETURNING count(*)").fails("42803"),
        sql("DELETE FROM t RETURNING sum(n)").fails("42803"),
        sql("INSERT INTO t VALUES (5, 5) RETURNING max(n)").fails("42803"),
        sql("SELECT id, n FROM t ORDER BY id").returns(&["1|2", "3|4"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// `UPDATE 3` is followed by `23503`, and nothing is changed.
#[test]
fn should_cascade_a_key_change_within_one_table() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE tree (id INT PRIMARY KEY, parent INT, FOREIGN KEY (parent) REFERENCES tree (id) ON UPDATE CASCADE)","INSERT INTO tree VALUES (1, NULL)","INSERT INTO tree VALUES (2, 1)","INSERT INTO tree VALUES (3, 2)"]);
    let script = [
        sql("UPDATE tree SET id = id + 10").completes("UPDATE 3"),
        sql("SELECT id, parent FROM tree ORDER BY id").returns(&["11|NULL", "12|11", "13|12"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// `1.5e10` lies between two values of the type. `PostgreSQL` prints the digits that name the
/// stored one.
#[test]
fn should_print_the_digits_that_name_a_stored_real() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT 1.5e10::real, 3e10::real, 8.5e9::real")
            .returns(&["1.5000001e+10|3.0000001e+10|8.4999997e+09"]),
        sql("SELECT 2e10::real, 1e7::real").returns(&["2e+10|1e+07"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// A constant that is no date finds no rows instead of failing, or fails as a syntax error.
#[test]
fn should_refuse_a_constant_that_is_no_date() {
    // Arrange
    let mut database =
        Database::with(&["CREATE TABLE t (id INT PRIMARY KEY, d DATE, at TIMESTAMPTZ)"]);
    let script = [
        sql("SELECT id FROM t WHERE d = '28/02/2026'").fails("22008"),
        sql("SELECT id FROM t WHERE at = 'nonsense'").fails("22007"),
        sql("SELECT id FROM t WHERE d IN ('2026-02-30')").fails("22008"),
        sql("DELETE FROM t WHERE d = '2026-02-30'").fails("22008"),
        sql("SELECT id FROM t WHERE at = '2026-02-30'").fails("22008"),
        sql("SET DateStyle = 'ISO, DMY'").completes("SET"),
        sql("SELECT id FROM t WHERE d = '28/02/2026'").returns_nothing(),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// The spaces of the JSONB text are lost.
#[test]
fn should_build_json_from_the_text_of_a_jsonb_value() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, b JSONB)",
        "INSERT INTO t VALUES (1, '{\"b\":1,\"a\":[1,2]}')",
    ]);
    let script = [sql("SELECT json_build_object('d', b) FROM t")
        .returns(&["{\"d\" : {\"a\": [1, 2], \"b\": 1}}"])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// `42P18`: a CASE whose branches are all parameters without a type has the type text.
#[test]
fn should_read_untyped_parameters_in_every_branch_of_a_case() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY)",
        "INSERT INTO t VALUES (1), (2)",
    ]);
    let script = [
        sql("SELECT CASE WHEN id = 1 THEN $1 ELSE $2 END FROM t ORDER BY id")
            .parameter_types(&[25, 25])
            .bind(&["a", "b"])
            .returns(&["a", "b"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
