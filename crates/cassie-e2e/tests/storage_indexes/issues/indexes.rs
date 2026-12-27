//! Open issues about indexes: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2101.
#[test]
fn should_refuse_a_type_change_that_moves_the_condition_of_an_index() {
    // Arrange
    let mut database =
        Database::with(&["CREATE TABLE z (id INT PRIMARY KEY, k INT, z TIMESTAMPTZ)"]);
    let script = [
        sql("SET TIME ZONE 'Europe/Berlin'").completes("SET"),
        sql("CREATE UNIQUE INDEX z_i ON z (k) WHERE z >= '2024-01-01'").completes("CREATE INDEX"),
        sql("ALTER TABLE z ALTER COLUMN z TYPE TIMESTAMP").fails("42P17"),
        sql("ALTER TABLE z ALTER COLUMN z TYPE DATE").fails("42P17"),
        sql("INSERT INTO z VALUES (1, 1, '2023-12-31 23:30')").completes("INSERT 0 1"),
        sql("INSERT INTO z VALUES (2, 1, '2023-12-31 23:40')").completes("INSERT 0 1"),
        sql("INSERT INTO z VALUES (3, 1, '2024-01-01 00:10')").completes("INSERT 0 1"),
        sql("INSERT INTO z VALUES (4, 1, '2024-01-01 00:20')").fails("23505"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2105.
#[test]
fn should_name_the_expression_in_a_duplicate_key_error() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, email TEXT)",
        "CREATE UNIQUE INDEX t_u ON t (lower(email))",
        "INSERT INTO t VALUES (1, 'A@x')",
    ]);
    let script = [
        sql("INSERT INTO t VALUES (2, 'a@x')")
            .fails("23505")
            .with_error_field('D', "Key (lower(email))=(a@x) already exists.")
            .with_error_field('n', "t_u")
            .with_error_field('c', "none"),
        sql("INSERT INTO t VALUES (2, 'A@X')")
            .fails("23505")
            .with_error_field('D', "Key (lower(email))=(a@x) already exists."),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2105.
#[test]
fn should_name_every_expression_in_a_duplicate_key_error() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE multi (email TEXT, display_name TEXT)",
        "CREATE UNIQUE INDEX multi_u ON multi (lower(email), lower(display_name))",
        "INSERT INTO multi VALUES ('A@x', 'Ada')",
    ]);
    let statement = sql("INSERT INTO multi VALUES ('a@X', 'ADA')")
        .fails("23505")
        .with_error_field(
            'M',
            r#"duplicate key value violates unique constraint "multi_u""#,
        )
        .with_error_field(
            'D',
            "Key (lower(email), lower(display_name))=(a@x, ada) already exists.",
        )
        .with_error_field('n', "multi_u")
        .with_error_field('c', "none");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2105.
#[test]
fn should_name_both_parts_of_a_mixed_index_in_a_duplicate_key_error() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE mixed (account_id INT, email TEXT)",
        "CREATE UNIQUE INDEX mixed_u ON mixed (account_id, lower(email))",
        "INSERT INTO mixed VALUES (7, 'A@x')",
    ]);
    let statement = sql("INSERT INTO mixed VALUES (7, 'a@X')")
        .fails("23505")
        .with_error_field(
            'M',
            r#"duplicate key value violates unique constraint "mixed_u""#,
        )
        .with_error_field(
            'D',
            "Key (account_id, lower(email))=(7, a@x) already exists.",
        )
        .with_error_field('n', "mixed_u")
        .with_error_field('c', "none");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2171.
#[test]
fn should_name_the_key_in_a_unique_violation_of_an_expression_index() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE u (e TEXT)",
        "CREATE UNIQUE INDEX ue ON u (lower(e))",
        "INSERT INTO u VALUES ('A')",
    ]);
    let statement = sql("INSERT INTO u VALUES ('a')")
        .fails("23505")
        .with_error_field(
            'M',
            r#"duplicate key value violates unique constraint "ue""#,
        )
        .with_error_field('D', "Key (lower(e))=(a) already exists.")
        .with_error_field('n', "ue");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2438.
#[test]
fn should_allow_unique_using_index_to_keep_its_backing_name() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE attached (id INT, v INT)",
        "CREATE UNIQUE INDEX attached_v_key ON attached (v)",
    ]);
    let script = [
        sql("ALTER TABLE attached ADD CONSTRAINT attached_v_key \
             UNIQUE USING INDEX attached_v_key")
        .completes("ALTER TABLE"),
        sql(
            "SELECT conname, conindid::BIGINT = 'attached_v_key'::regclass::BIGINT \
             FROM pg_constraint WHERE conrelid = 'attached'::regclass \
             AND contype = 'u'",
        )
        .returns(&["attached_v_key|t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2358.
#[test]
fn should_reject_unique_using_index_name_that_belongs_to_another_object() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE owner (id INT)",
        "CREATE UNIQUE INDEX backing_index ON owner (id)",
        "CREATE TABLE wanted_name (id INT)",
    ]);
    let statement =
        sql("ALTER TABLE owner ADD CONSTRAINT wanted_name UNIQUE USING INDEX backing_index")
            .fails("42P07");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2101.
#[test]
fn should_not_keep_a_same_type_cast_in_an_index_expression_when_its_column_changes_type() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ab (id INT, v INT)",
        "CREATE UNIQUE INDEX ab_u ON ab ((abs(v)::int))",
    ]);
    let script = [
        sql("ALTER TABLE ab ALTER COLUMN v TYPE NUMERIC").completes("ALTER TABLE"),
        sql("INSERT INTO ab VALUES (1, 2.3)").completes("INSERT 0 1"),
        // PostgreSQL 19 stores `abs(v)`, so the two values stay distinct.
        sql("INSERT INTO ab VALUES (2, 2.4)").completes("INSERT 0 1"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2105.
#[test]
fn should_name_every_key_of_an_index_over_expressions_in_a_duplicate_key_error() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE t (id INT PRIMARY KEY, a TEXT, b TEXT, n INT)",
        "CREATE UNIQUE INDEX t_two ON t (lower(a), upper(b))",
        "CREATE UNIQUE INDEX t_mix ON t (n, lower(a))",
        "INSERT INTO t VALUES (1, 'A@x', 'q', 1)",
    ]);
    let script = [
        sql("INSERT INTO t VALUES (2, 'a@x', 'Q', 2)")
            .fails("23505")
            .with_error_field('D', "Key (lower(a), upper(b))=(a@x, Q) already exists.")
            .with_error_field('n', "t_two")
            .with_error_field('c', "none"),
        sql("INSERT INTO t VALUES (3, 'a@x', 'r', 1)")
            .fails("23505")
            .with_error_field('D', "Key (n, lower(a))=(1, a@x) already exists.")
            .with_error_field('n', "t_mix")
            .with_error_field('c', "none"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2051.
#[test]
fn should_keep_an_index_right_after_the_columns_it_names_are_renamed() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE o (id INT PRIMARY KEY, code TEXT, note TEXT, live BOOLEAN, unused INT)",
        "CREATE INDEX o_cover ON o (code) INCLUDE (note)",
        "CREATE UNIQUE INDEX o_live ON o (lower(code)) WHERE live",
        "INSERT INTO o VALUES (1, 'a', 'n1', true, 0), (2, 'b', 'n2', false, 0)",
    ]);
    let script = [
        sql("ALTER TABLE o RENAME COLUMN code TO sku").completes("ALTER TABLE"),
        sql("ALTER TABLE o RENAME COLUMN note TO memo").completes("ALTER TABLE"),
        sql("ALTER TABLE o RENAME COLUMN live TO active").completes("ALTER TABLE"),
        sql("ALTER TABLE o DROP COLUMN unused").completes("ALTER TABLE"),
        sql("SELECT sku, memo FROM o WHERE sku = 'a'").returns(&["a|n1"]),
        sql("INSERT INTO o VALUES (3, 'A', 'n3', true)").fails("23505"),
        sql("INSERT INTO o VALUES (4, 'A', 'n4', false)").completes("INSERT 0 1"),
        sql("SELECT id FROM o WHERE lower(sku) = 'a' AND active").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2518.
#[test]
fn should_accept_the_pattern_operator_classes_of_character_columns() {
    // Arrange
    let fixture = crate::support_sql_fixture::sql_fixture(
        "pattern-operator-classes",
        &[
            "CREATE TABLE t (v VARCHAR(30), c CHAR(5), x TEXT)",
            "INSERT INTO t VALUES ('abc', 'abc', 'abc'), ('abd', 'abd', 'abd'), ('b', 'b', 'b')",
        ],
    );
    let indexes = [
        ("t_v_varchar", "v", "varchar_pattern_ops"),
        ("t_x_varchar", "x", "varchar_pattern_ops"),
        ("t_c_bpchar", "c", "bpchar_pattern_ops"),
        ("t_x_bpchar", "x", "bpchar_pattern_ops"),
        ("t_v_bpchar", "v", "bpchar_pattern_ops"),
    ];

    for (index, column, class) in indexes {
        // Act
        let created = fixture.execute(&format!("CREATE INDEX {index} ON t ({column} {class})"));
        let refused = created.err().map(|error| error.to_string());

        // Assert
        assert_eq!(refused, None, "{column} {class}");
        let definition = fixture.rows(&format!("SELECT pg_get_indexdef('{index}'::regclass)"));
        assert!(
            format!("{definition:?}").contains(&format!("{column} {class}")),
            "{definition:?}"
        );
        let plan = fixture.rows(&format!(
            "EXPLAIN SELECT {column} FROM t WHERE {column} LIKE 'ab%'"
        ));
        assert!(format!("{plan:?}").contains("t_"), "{plan:?}");
        assert_eq!(
            fixture
                .rows(&format!("SELECT {column} FROM t WHERE {column} LIKE 'ab%'"))
                .len(),
            2,
            "{column} {class}"
        );
        let _ = fixture.rows(&format!("DROP INDEX {index}"));
    }
}
