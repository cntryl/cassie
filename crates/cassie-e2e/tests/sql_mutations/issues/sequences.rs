//! Open issues about sequences: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2215.
#[test]
fn should_find_the_sequence_of_a_table_whose_name_has_capitals() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE "Tab" (id SERIAL PRIMARY KEY, n INT)"#,
        r#"CREATE TABLE t ("Mixed" SERIAL)"#,
    ]);
    let script = [
        sql(r#"SELECT pg_get_serial_sequence('"Tab"', 'id')"#).returns(&[r#"public."Tab_id_seq""#]),
        sql(r#"SELECT setval(pg_get_serial_sequence('"Tab"', 'id'), 10)"#).returns(&["10"]),
        sql(r#"INSERT INTO "Tab" (n) VALUES (1) RETURNING id"#).returns(&["11"]),
        sql(r#"SELECT relname FROM pg_class WHERE relkind = 'S' ORDER BY relname COLLATE "C""#)
            .returns(&["Tab_id_seq", "t_Mixed_seq"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2335.
#[test]
fn should_change_a_sequence_in_a_transaction() {
    // Arrange
    let mut database = Database::with(&["CREATE SEQUENCE q"]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("ALTER SEQUENCE q INCREMENT BY 2").completes("ALTER SEQUENCE"),
        sql("COMMIT").completes("COMMIT"),
        sql("SELECT nextval('q')").returns(&["1"]),
        sql("SELECT nextval('q')").returns(&["3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2335.
#[test]
fn should_drop_a_sequence_with_a_quoted_name_by_cascade() {
    // Arrange
    let mut database = Database::with(&[r#"CREATE SEQUENCE "Seq""#]);
    let script = [
        sql(r#"DROP SEQUENCE "Seq" CASCADE"#).completes("DROP SEQUENCE"),
        sql("SELECT count(*) FROM pg_class WHERE relkind = 'S'").returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2386.
#[test]
fn should_refuse_to_drop_a_sequence_that_a_column_uses() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE sn (id SERIAL PRIMARY KEY, v INT)"]);
    let script = [
        sql("DROP SEQUENCE sn_id_seq").fails("2BP01"),
        sql("INSERT INTO sn (v) VALUES (1)").completes("INSERT 0 1"),
        sql("DROP SEQUENCE sn_id_seq CASCADE").completes("DROP SEQUENCE"),
        sql("INSERT INTO sn (id, v) VALUES (2, 2)").completes("INSERT 0 1"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2386.
#[test]
fn should_refuse_to_drop_a_table_that_a_foreign_key_uses() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE q (id INT PRIMARY KEY)",
        "CREATE TABLE e (b INT REFERENCES q(id))",
    ]);
    let statement = sql("DROP TABLE q").fails("2BP01");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2570.
#[test]
fn should_draw_nextval_only_for_the_rows_that_limit_returns() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, n INT)",
        "INSERT INTO t VALUES (1, 10), (2, 20), (3, 30)",
        "CREATE SEQUENCE s1",
    ]);
    let script = [
        sql("SELECT id, nextval('s1') FROM t ORDER BY n DESC LIMIT 1").returns(&["3|1"]),
        sql("SELECT currval('s1')").returns(&["1"]),
        sql("SELECT nextval('s1') FROM t ORDER BY n DESC LIMIT 1 OFFSET 1").returns(&["3"]),
        sql("SELECT nextval('s1') FROM t ORDER BY n DESC LIMIT 0 OFFSET 1").returns_nothing(),
        sql("SELECT currval('s1')").returns(&["3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2570.
#[test]
fn should_reuse_the_sequence_value_that_order_by_reads() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY)",
        "INSERT INTO t VALUES (1), (2), (3)",
        "CREATE SEQUENCE s1",
    ]);
    let script = [
        sql("SELECT nextval('s1') AS v FROM t ORDER BY v DESC LIMIT 1").returns(&["3"]),
        sql("SELECT currval('s1')").returns(&["3"]),
        sql("SELECT nextval('s1') FROM t ORDER BY nextval('s1') DESC LIMIT 1").returns(&["6"]),
        sql("SELECT currval('s1')").returns(&["6"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_draw_a_sequence_once_per_row_when_ordering_by_the_output() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE sorted_sequence (id INT PRIMARY KEY)",
        "INSERT INTO sorted_sequence VALUES (1), (2)",
        "CREATE SEQUENCE sorted_counter",
    ]);
    let script = [
        sql("SELECT nextval('sorted_counter') AS n FROM sorted_sequence ORDER BY n")
            .returns(&["1", "2"]),
        sql("SELECT currval('sorted_counter')").returns(&["2"]),
        sql("SELECT nextval('sorted_counter') + 1 AS n FROM sorted_sequence ORDER BY n DESC LIMIT 1")
            .returns(&["5"]),
        sql("SELECT currval('sorted_counter')").returns(&["4"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2594.
#[test]
fn should_rename_a_sequence() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SEQUENCE sq",
        "CREATE TABLE sq_oid_before (old_oid BIGINT)",
        "INSERT INTO sq_oid_before SELECT oid::BIGINT FROM pg_class \
         WHERE relkind = 'S' AND relname = 'sq'",
    ]);
    let script = [
        sql("ALTER SEQUENCE sq RENAME TO sq2").completes("ALTER SEQUENCE"),
        sql("SELECT nextval('sq2')").returns(&["1"]),
        sql(
            "SELECT c.oid::BIGINT = b.old_oid FROM pg_class c, sq_oid_before b \
             WHERE c.relkind = 'S' AND c.relname = 'sq2'",
        )
        .returns(&["t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2594.
#[test]
fn should_change_the_owner_of_a_sequence_with_its_rename_atomically() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE sequence_owner (id INT PRIMARY KEY)",
        "CREATE SEQUENCE sequence_owned",
    ]);
    let script = [
        sql("ALTER SEQUENCE sequence_owned OWNED BY sequence_owner.id").completes("ALTER SEQUENCE"),
        sql("ALTER SEQUENCE sequence_owned RENAME TO sequence_renamed").completes("ALTER SEQUENCE"),
        sql("SELECT nextval('sequence_renamed')").returns(&["1"]),
        sql("SELECT count(*) FROM pg_class WHERE relkind = 'S' AND relname = 'sequence_renamed'")
            .returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2594.
#[test]
fn should_keep_the_sequence_name_of_a_renamed_table() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE s (id SERIAL PRIMARY KEY)",
        "ALTER TABLE s RENAME TO s2",
    ]);
    let script = [
        sql("SELECT relname FROM pg_class WHERE relkind = 'S' AND relname LIKE 's%id_seq'")
            .returns(&["s_id_seq"]),
        sql("ALTER TABLE s_id_seq RENAME TO s2_id_seq").completes("ALTER TABLE"),
        sql("SELECT relname FROM pg_class WHERE relkind = 'S' AND relname LIKE 's%id_seq'")
            .returns(&["s2_id_seq"]),
        sql("INSERT INTO s2 DEFAULT VALUES RETURNING id").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2404.
#[test]
fn should_number_the_sequence_of_a_column_when_its_name_is_taken() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t_k_seq (a INT)",
        "CREATE SEQUENCE i_id_seq",
        "CREATE SEQUENCE i_x_seq",
        "CREATE SEQUENCE i_z_seq",
    ]);
    let script = [
        sql("CREATE TABLE t (k SERIAL, v INT)").completes("CREATE TABLE"),
        sql("CREATE TABLE i (id INT GENERATED ALWAYS AS IDENTITY, z INT NOT NULL)")
            .completes("CREATE TABLE"),
        sql("ALTER TABLE i ADD COLUMN x BIGSERIAL").completes("ALTER TABLE"),
        sql("ALTER TABLE i ALTER COLUMN z ADD GENERATED ALWAYS AS IDENTITY")
            .completes("ALTER TABLE"),
        sql("CREATE TABLE t_moved (LIKE i INCLUDING IDENTITY)").completes("CREATE TABLE"),
        sql("ALTER TABLE t RENAME TO renamed").completes("ALTER TABLE"),
        sql("CREATE TABLE t (k SERIAL, v INT)").completes("CREATE TABLE"),
        sql(r#"SELECT relname FROM pg_class WHERE relkind = 'S' ORDER BY relname COLLATE "C""#)
            .returns(&[
                "i_id_seq",
                "i_id_seq1",
                "i_x_seq",
                "i_x_seq1",
                "i_z_seq",
                "i_z_seq1",
                "t_k_seq1",
                "t_k_seq2",
                "t_moved_id_seq",
                "t_moved_z_seq",
            ]),
        sql("INSERT INTO i DEFAULT VALUES").completes("INSERT 0 1"),
        sql("SELECT * FROM i").returns(&["1|1|1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2404.
#[test]
fn should_keep_the_letters_of_a_table_in_the_sequence_of_an_added_column() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE "Emp" (n INT)"#,
        r#"CREATE TABLE "a.b" (n INT)"#,
    ]);
    let script = [sql(r#"ALTER TABLE "Emp" ADD COLUMN "Added" SERIAL"#).completes("ALTER TABLE"), sql(r#"ALTER TABLE "a.b" ADD COLUMN "C d" SERIAL"#).completes("ALTER TABLE"), sql(r#"SELECT relname FROM pg_class WHERE relkind = 'S' ORDER BY relname COLLATE "C""#).returns(&["Emp_Added_seq", "a.b_C d_seq"]), sql(r#"SELECT pg_get_serial_sequence('"Emp"', 'Added'), pg_get_serial_sequence('"a.b"', 'C d')"#).returns(&[r#"public."Emp_Added_seq"|public."a.b_C d_seq""#])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2215.
#[test]
fn should_index_a_serial_table_whose_name_has_capitals() {
    // Arrange
    let mut database = Database::with(&[r#"CREATE TABLE "Cc" (id SERIAL PRIMARY KEY, v INT)"#]);
    let script = [
        sql(r#"CREATE INDEX c1 ON "Cc" (v)"#).completes("CREATE INDEX"),
        sql("SELECT sequencename FROM pg_sequences").returns(&["Cc_id_seq"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2335.
#[test]
fn should_undo_a_sequence_change_that_is_rolled_back() {
    // Arrange
    let mut database = Database::with(&["CREATE SEQUENCE q"]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("ALTER SEQUENCE q INCREMENT BY 2").completes("ALTER SEQUENCE"),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql("SELECT nextval('q')").returns(&["1"]),
        sql("SELECT nextval('q')").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2335.
#[test]
fn should_change_the_owner_of_a_sequence_in_a_transaction() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ow (id INT)",
        "CREATE TABLE kept (id INT)",
        "CREATE SEQUENCE undone",
        "CREATE SEQUENCE stored",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("ALTER SEQUENCE undone OWNED BY ow.id").completes("ALTER SEQUENCE"),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql("DROP TABLE ow").completes("DROP TABLE"),
        sql("SELECT nextval('undone')").returns(&["1"]),
        sql("BEGIN").completes("BEGIN"),
        sql("ALTER SEQUENCE stored OWNED BY kept.id").completes("ALTER SEQUENCE"),
        sql("COMMIT").completes("COMMIT"),
        sql("DROP TABLE kept").completes("DROP TABLE"),
        sql("SELECT nextval('stored')").fails("42P01"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2386.
#[test]
fn should_drop_the_default_with_a_sequence_that_cascade_takes() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SEQUENCE named",
        "CREATE TABLE nd (id INT DEFAULT nextval('named'), v INT)",
        "CREATE TABLE sn (id SERIAL PRIMARY KEY, v INT)",
    ]);
    let script = [
        sql("DROP SEQUENCE named").fails("2BP01"),
        sql("DROP SEQUENCE named CASCADE").completes("DROP SEQUENCE"),
        sql("INSERT INTO nd (v) VALUES (1) RETURNING id").returns(&["NULL"]),
        sql("DROP SEQUENCE sn_id_seq CASCADE").completes("DROP SEQUENCE"),
        sql("INSERT INTO sn (v) VALUES (1)").fails("23502"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2386.
#[test]
fn should_keep_the_sequence_of_an_identity_column_even_with_cascade() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE idn (id INT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, v INT)",
    ]);
    let script = [
        sql("DROP SEQUENCE idn_id_seq").fails("2BP01"),
        sql("DROP SEQUENCE idn_id_seq CASCADE").fails("2BP01"),
        sql("INSERT INTO idn (v) VALUES (1) RETURNING id").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2570.
#[test]
fn should_draw_ten_values_for_a_limit_of_ten_over_many_rows() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE st (id INT PRIMARY KEY, n INT)",
        "INSERT INTO st SELECT i, i FROM generate_series(1, 2000) AS g(i)",
        "CREATE SEQUENCE s1",
    ]);
    let expected = (1..=10)
        .map(|drawn| format!("{}|{drawn}", 2001 - drawn))
        .collect::<Vec<_>>();
    let rows = expected.iter().map(String::as_str).collect::<Vec<_>>();
    let script = [
        sql("SELECT id, nextval('s1') FROM st ORDER BY n DESC LIMIT 10").returns(&rows),
        sql("SELECT currval('s1')").returns(&["10"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2594.
#[test]
fn should_keep_the_default_of_a_renamed_serial_sequence() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE s (id SERIAL PRIMARY KEY)"]);
    let script = [
        sql("ALTER SEQUENCE s_id_seq RENAME TO r").completes("ALTER SEQUENCE"),
        sql("INSERT INTO s DEFAULT VALUES RETURNING id").returns(&["1"]),
        sql("ALTER TABLE r RENAME TO r2").completes("ALTER TABLE"),
        sql("INSERT INTO s DEFAULT VALUES RETURNING id").returns(&["2"]),
        sql("SELECT nextval('r2')").returns(&["3"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
