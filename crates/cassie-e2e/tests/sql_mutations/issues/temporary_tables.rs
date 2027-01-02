//! Open issue about temporary tables: each test shows the right answers.

use crate::support_sql_script::{on, sql, Database};

/// Refs #2585.
#[test]
fn should_load_a_batch_through_a_temporary_table() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE target (id INT PRIMARY KEY, a INT)",
        "INSERT INTO target VALUES (1, 1)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("CREATE TEMP TABLE staging (LIKE target) ON COMMIT DROP").completes("CREATE TABLE"),
        sql("COPY staging FROM STDIN")
            .copy_input("1\t10\n2\t20\n")
            .completes("COPY 2"),
        sql("INSERT INTO target SELECT * FROM staging ON CONFLICT (id) DO UPDATE SET a = EXCLUDED.a")
            .completes("INSERT 0 2"),
        sql("COMMIT").completes("COMMIT"),
        sql("SELECT * FROM target ORDER BY id").returns(&["1|10", "2|20"]),
        sql("SELECT * FROM staging").fails("42P01"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2655.
#[test]
fn should_keep_mixed_temporary_writes_atomic() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE target (id INT PRIMARY KEY)",
        "CREATE TEMP TABLE staging (id INT PRIMARY KEY) ON COMMIT PRESERVE ROWS",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("INSERT INTO staging VALUES (1)").completes("INSERT 0 1"),
        sql("INSERT INTO target VALUES (1)").completes("INSERT 0 1"),
        sql("SELECT id FROM staging").returns(&["1"]),
        sql("SELECT id FROM target").returns(&["1"]),
        on("b", "SELECT id FROM target").returns(&[]),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql("SELECT id FROM staging").returns(&[]),
        on("b", "SELECT id FROM target").returns(&[]),
        sql("BEGIN").completes("BEGIN"),
        sql("INSERT INTO staging VALUES (2)").completes("INSERT 0 1"),
        sql("INSERT INTO target VALUES (2)").completes("INSERT 0 1"),
        on("b", "SELECT id FROM target").returns(&[]),
        sql("COMMIT").completes("COMMIT"),
        sql("SELECT id FROM staging").returns(&["2"]),
        on("b", "SELECT id FROM target").returns(&["2"]),
        on("b", "SELECT id FROM staging").fails("42P01"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2585.
#[test]
fn should_create_temporary_tables_in_each_form() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE TEMP TABLE t1 (i INT)").completes("CREATE TABLE"),
        sql("CREATE TEMPORARY TABLE t2 AS SELECT 1 AS i").completes("SELECT 1"),
        sql("CREATE TEMP TABLE IF NOT EXISTS t1 (i INT)").completes("CREATE TABLE"),
        sql("CREATE TEMPORARY TABLE d_base_id_tmp (id INT NOT NULL, PRIMARY KEY(id))")
            .completes("CREATE TABLE"),
        sql("CREATE TEMP TABLE pr (i INT) ON COMMIT PRESERVE ROWS").completes("CREATE TABLE"),
        sql("CREATE TEMP TABLE dr (i INT) ON COMMIT DELETE ROWS").completes("CREATE TABLE"),
        sql("BEGIN").completes("BEGIN"),
        sql("INSERT INTO pr VALUES (1)").completes("INSERT 0 1"),
        sql("INSERT INTO dr VALUES (1)").completes("INSERT 0 1"),
        sql("COMMIT").completes("COMMIT"),
        sql("SELECT (SELECT count(*) FROM pr), (SELECT count(*) FROM dr)").returns(&["1|0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2585.
#[test]
fn should_show_a_temporary_table_to_its_session_only() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE target (id INT)",
        "INSERT INTO target VALUES (1), (2)",
    ]);
    let script = [
        sql("CREATE TEMP TABLE target (id INT)").completes("CREATE TABLE"),
        sql("SELECT count(*) FROM target").returns(&["0"]),
        on("b", "SELECT count(*) FROM target").returns(&["2"]),
        on("b", "CREATE TEMP TABLE target (id INT)").completes("CREATE TABLE"),
        on("b", "INSERT INTO target VALUES (7)").completes("INSERT 0 1"),
        sql("INSERT INTO target VALUES (8)").completes("INSERT 0 1"),
        sql("SELECT id FROM target").returns(&["8"]),
        on("b", "SELECT id FROM target").returns(&["7"]),
        sql("DROP TABLE target").completes("DROP TABLE"),
        sql("SELECT count(*) FROM target").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2585.
#[test]
fn should_write_index_join_as_well_as_roll_back_a_temporary_table() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE target (id INT PRIMARY KEY, a INT)",
        "INSERT INTO target VALUES (1, 10), (2, 20)",
    ]);
    let script = [
        sql("CREATE TEMP TABLE t1 (i INT)").completes("CREATE TABLE"),
        sql("CREATE INDEX t1_i ON t1 (i)").completes("CREATE INDEX"),
        sql("INSERT INTO t1 VALUES (1), (2)").completes("INSERT 0 2"),
        sql("UPDATE t1 SET i = 3 WHERE i = 2").completes("UPDATE 1"),
        sql("DELETE FROM t1 WHERE i = 1").completes("DELETE 1"),
        sql("MERGE INTO t1 USING target s ON t1.i = s.id WHEN NOT MATCHED THEN INSERT VALUES (s.id)")
            .completes("MERGE 2"),
        sql("SELECT t1.i, target.a FROM t1 JOIN target ON t1.i = target.id ORDER BY 1")
            .returns(&["1|10", "2|20"]),
        sql("BEGIN").completes("BEGIN"),
        sql("INSERT INTO t1 VALUES (9)").completes("INSERT 0 1"),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql("SELECT i FROM t1 ORDER BY i").returns(&["1", "2", "3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2585.
#[test]
fn should_apply_on_commit_after_each_kind_of_statement() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("CREATE TEMP TABLE d (i INT) ON COMMIT DELETE ROWS").completes("CREATE TABLE"),
        sql("INSERT INTO d VALUES (1) RETURNING i").returns(&["1"]),
        sql("SELECT count(*) FROM d").returns(&["0"]),
        sql("COPY d FROM STDIN")
            .copy_input("1\n")
            .completes("COPY 1"),
        sql("SELECT count(*) FROM d").returns(&["0"]),
        sql("PREPARE q AS INSERT INTO d VALUES (3)").completes("PREPARE"),
        sql("EXECUTE q").completes("INSERT 0 1"),
        sql("SELECT count(*) FROM d").returns(&["0"]),
        sql("BEGIN").completes("BEGIN"),
        sql("INSERT INTO d VALUES (4)").completes("INSERT 0 1"),
        sql("SELECT count(*) FROM d").returns(&["1"]),
        sql("COMMIT AND CHAIN").completes("COMMIT"),
        sql("SELECT count(*) FROM d").returns(&["0"]),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql("CREATE TEMP TABLE g (i INT) ON COMMIT DROP").completes("CREATE TABLE"),
        sql("SELECT * FROM g").fails("42P01"),
        sql("BEGIN").completes("BEGIN"),
        sql("CREATE TEMP TABLE g (i INT) ON COMMIT DROP").completes("CREATE TABLE"),
        sql("ALTER TABLE g RENAME TO h").completes("ALTER TABLE"),
        sql("COMMIT").completes("COMMIT"),
        sql("SELECT * FROM h").fails("42P01"),
        sql("CREATE TABLE p (i INT) ON COMMIT DROP").fails("42P16"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2585.
#[test]
fn should_keep_a_temporary_table_apart_from_permanent_objects() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE perm (id INT PRIMARY KEY)",
        "INSERT INTO perm VALUES (1), (2)",
    ]);
    let script = [
        sql("SELECT pg_my_temp_schema()").returns(&["0"]),
        sql("CREATE TEMP TABLE perm (id INT PRIMARY KEY)").completes("CREATE TABLE"),
        sql(
            "SELECT (SELECT count(*) FROM perm), (SELECT count(*) FROM public.perm), \
             (SELECT count(*) FROM pg_temp.perm)",
        )
        .returns(&["0|2|0"]),
        sql("SELECT 'perm'::regclass, 'public.perm'::regclass, current_schema()")
            .returns(&["perm|public.perm|public"]),
        sql(
            "SELECT table_type FROM information_schema.tables WHERE table_name = 'perm' \
             ORDER BY 1",
        )
        .returns(&["BASE TABLE", "LOCAL TEMPORARY"]),
        sql("SELECT count(*) FROM pg_namespace WHERE oid = pg_my_temp_schema()").returns(&["1"]),
        on(
            "b",
            "SELECT count(*) FROM pg_namespace WHERE pg_is_other_temp_schema(oid)",
        )
        .returns(&["1"]),
        on("b", "SELECT * FROM pg_temp.perm").fails("42P01"),
        sql("CREATE TABLE child (i INT REFERENCES pg_temp.perm (id))").fails("42P16"),
        sql("CREATE TEMP TABLE child (i INT REFERENCES public.perm (id))").fails("42P16"),
        sql("CREATE TEMP TABLE child (i INT REFERENCES perm (id))").completes("CREATE TABLE"),
        sql("CREATE VIEW v AS SELECT * FROM perm").fails("0A000"),
        sql("CREATE TEMP TABLE public.other (i INT)").fails("42P16"),
        sql("SET search_path = public, pg_temp").completes("SET"),
        sql("SELECT count(*) FROM perm").returns(&["2"]),
        sql("RESET search_path").completes("RESET"),
        sql("DISCARD TEMP").completes("DISCARD TEMP"),
        sql("SELECT count(*) FROM perm").returns(&["2"]),
        sql("SELECT count(*) FROM pg_class WHERE relname = 'child'").returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2585.
#[test]
fn should_let_a_role_use_only_its_own_temporary_tables() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE shown (i INT)",
        "INSERT INTO shown VALUES (1), (2)",
        "CREATE TABLE hidden (i INT)",
        "CREATE SEQUENCE hidden_numbers",
    ]);
    database.add_login("loader");
    let script = [
        sql("GRANT CONNECT ON DATABASE postgres TO loader").succeeds(),
        sql("GRANT USAGE ON SCHEMA public TO loader").succeeds(),
        sql("GRANT SELECT ON TABLE shown TO loader").succeeds(),
        on("l", "CREATE TEMP TABLE t (id SERIAL PRIMARY KEY, i INT)")
            .logged_in_as("loader")
            .completes("CREATE TABLE"),
        on("l", "INSERT INTO t (i) SELECT i FROM shown").completes("INSERT 0 2"),
        on("l", "SELECT * FROM t JOIN shown USING (i) ORDER BY i").returns(&["1|1", "2|2"]),
        on("l", "CREATE INDEX ti ON t (i)").completes("CREATE INDEX"),
        on("l", "ALTER TABLE t ADD COLUMN n INT").completes("ALTER TABLE"),
        on("l", "CREATE TEMP TABLE h AS SELECT * FROM hidden").fails("42501"),
        on("l", "CREATE TEMP TABLE h (LIKE hidden)").fails("42501"),
        on(
            "l",
            "CREATE TEMP TABLE n (i INT DEFAULT nextval('hidden_numbers'))",
        )
        .succeeds(),
        on("l", "INSERT INTO n DEFAULT VALUES").fails("42501"),
        on("l", "CREATE TABLE permanent (i INT)").fails("42501"),
        on("l", "DROP TABLE shown").fails("42501"),
        on("l", "TRUNCATE t, shown").fails("42501"),
        on("l", "DROP TABLE t").completes("DROP TABLE"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2585. Loads that run at once each have a table of the same name.
#[test]
fn should_commit_a_temporary_load_beside_a_schema_change() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE target (id INT PRIMARY KEY, a INT)",
        "INSERT INTO target VALUES (1, 0), (2, 0)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("CREATE TEMP TABLE s (LIKE target) ON COMMIT DROP").completes("CREATE TABLE"),
        sql("INSERT INTO s VALUES (1, 10)").completes("INSERT 0 1"),
        on("b", "BEGIN").completes("BEGIN"),
        on("b", "CREATE TEMP TABLE s AS SELECT 2 AS id, 20 AS a").completes("SELECT 1"),
        on("b", "UPDATE target t SET a = s.a FROM s WHERE s.id = t.id").completes("UPDATE 1"),
        on("c", "CREATE TABLE other (i INT)").completes("CREATE TABLE"),
        on("b", "COMMIT").completes("COMMIT"),
        sql("UPDATE target t SET a = s.a FROM s WHERE s.id = t.id").completes("UPDATE 1"),
        sql("COMMIT").completes("COMMIT"),
        sql("SELECT id, a FROM target ORDER BY id").returns(&["1|10", "2|20"]),
        sql("SELECT count(*) FROM pg_class WHERE relname = 's'").returns(&["1"]),
        sql("SELECT count(*) FROM other").returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Each session prepares the text that another one has just run.
///
/// Refs #2944.
#[test]
fn should_keep_a_bound_plan_over_a_temporary_table_to_its_session() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE target (id INT)",
        "INSERT INTO target VALUES (1)",
        "CREATE TABLE loaded (id INT)",
        "CREATE TEMP TABLE target (id INT)",
        "INSERT INTO target VALUES (8)",
        "CREATE TEMP TABLE staged (id INT)",
        "INSERT INTO staged VALUES (9)",
    ]);
    let read = "SELECT id FROM target";
    let filtered = "SELECT id FROM target WHERE id > $1";
    let staged = "SELECT id FROM staged";
    let load = "INSERT INTO loaded SELECT id FROM target";
    let script = [
        sql(read).bind(&[]).returns(&["8"]),
        on("b", read).bind(&[]).returns(&["1"]),
        on("b", filtered)
            .declare(&[23])
            .bind(&["0"])
            .returns(&["1"]),
        sql(filtered).declare(&[23]).bind(&["0"]).returns(&["8"]),
        on("c", filtered)
            .declare(&[23])
            .bind(&["0"])
            .returns(&["1"]),
        sql(staged).bind(&[]).returns(&["9"]),
        on("b", staged).bind(&[]).fails("42P01"),
        sql(load).bind(&[]).completes("INSERT 0 1"),
        on("b", load).bind(&[]).completes("INSERT 0 1"),
        sql("SELECT id FROM loaded ORDER BY id").returns(&["1", "8"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// The result of a query that calls a user function is kept until any row in
/// the database changes, whichever table it read.
///
/// Refs #2944.
#[test]
fn should_keep_a_cached_result_over_a_temporary_table_to_its_session() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE FUNCTION same(x INT) RETURNS INT LANGUAGE SQL IMMUTABLE AS 'SELECT x'",
        "CREATE TABLE target (id INT)",
        "INSERT INTO target VALUES (1)",
        "CREATE TEMP TABLE target (id INT)",
        "INSERT INTO target VALUES (8)",
    ]);
    let read = "SELECT same(id) FROM target";
    let script = [
        sql(read).returns(&["8"]),
        on("b", read).returns(&["1"]),
        sql(read).returns(&["8"]),
        sql(read).bind(&[]).returns(&["8"]),
        on("b", read).bind(&[]).returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2944.
#[test]
fn should_not_find_the_temporary_tables_of_a_session_named_in_the_search_path() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE target (id INT)",
        "INSERT INTO target VALUES (1)",
        "CREATE TEMP TABLE target (id INT)",
        "INSERT INTO target VALUES (8)",
        "CREATE TEMP TABLE staged (id INT)",
    ]);
    // The number of the first session is not fixed, so the path names many.
    let others = (1..=32)
        .map(|number| format!("pg_temp_{number}"))
        .collect::<Vec<_>>()
        .join(", ");
    let set_path = format!("SET search_path TO {others}, public");
    let read = "SELECT id FROM target";
    let script = [
        sql(read).returns(&["8"]),
        sql(read).bind(&[]).returns(&["8"]),
        on("b", &set_path).succeeds(),
        on("b", read).returns(&["1"]),
        on("b", read).bind(&[]).returns(&["1"]),
        on("b", "SELECT id FROM staged").fails("42P01"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
