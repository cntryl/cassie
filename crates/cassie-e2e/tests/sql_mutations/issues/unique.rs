//! Open issues about unique: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2417.
#[test]
fn should_enforce_a_unique_column_beside_a_composite_unique() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE t ("Id" INT UNIQUE, e INT, UNIQUE ("Id", e))"#,
        "INSERT INTO t VALUES (1, 1)",
        r#"CREATE TABLE u ("Id" INT, e INT, UNIQUE ("Id", e), UNIQUE ("Id"))"#,
    ]);
    let script = [
        sql("INSERT INTO t VALUES (1, 2)").fails("23505"),
        sql("INSERT INTO u VALUES (1, 1), (1, 2)").fails("23505"),
        sql("CREATE TABLE p (d INT UNIQUE, e INT, UNIQUE (d, e))").completes("CREATE TABLE"),
        sql("INSERT INTO p VALUES (1, 1), (1, 2)").fails("23505"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2418.
#[test]
fn should_name_the_violated_constraint_beside_a_composite_key() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE one (a INT, b INT, PRIMARY KEY (a, b), CONSTRAINT one_b UNIQUE (b))",
        "INSERT INTO one VALUES (1, 1)",
    ]);
    let script = [
        sql("INSERT INTO one VALUES (2, 1)")
            .fails("23505")
            .with_error_field('n', "one_b"),
        // A row that breaks both rules names the primary key.
        sql("INSERT INTO one VALUES (1, 1)")
            .fails("23505")
            .with_error_field('n', "one_pkey"),
        sql("CREATE TABLE doubled (id INT PRIMARY KEY UNIQUE)").completes("CREATE TABLE"),
        sql("INSERT INTO doubled VALUES (1)").completes("INSERT 0 1"),
        sql("INSERT INTO doubled VALUES (1)")
            .fails("23505")
            .with_error_field('n', "doubled_pkey"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2528.
#[test]
fn should_refuse_a_duplicate_key_in_the_update_that_creates_it() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE d (id INT PRIMARY KEY, a INT)",
        "CREATE UNIQUE INDEX du ON d (a)",
        "INSERT INTO d VALUES (1, 1), (2, 2)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("SAVEPOINT s").completes("SAVEPOINT"),
        sql("UPDATE d SET a = 9").fails("23505"),
        sql("ROLLBACK TO s").completes("ROLLBACK"),
        sql("UPDATE d SET a = 3 WHERE id = 1").completes("UPDATE 1"),
        sql("COMMIT").completes("COMMIT"),
        sql("UPDATE d SET a = 9").fails("23505"),
        sql("SELECT id, a FROM d ORDER BY id").returns(&["1|3", "2|2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2528.
#[test]
fn should_refuse_a_duplicate_composite_key_in_the_update_that_creates_it() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE e (id INT PRIMARY KEY, a INT, b INT, UNIQUE (a, b))",
        "INSERT INTO e VALUES (1, 1, 1), (2, 2, 2)",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("UPDATE e SET a = 9, b = 9").fails("23505"),
        sql("ROLLBACK").completes("ROLLBACK"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_name_a_composite_key_without_the_quotes_of_its_columns() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql(r#"CREATE TABLE u ("Id" INT, e INT, UNIQUE ("Id", e), UNIQUE ("Id"))"#)
            .completes("CREATE TABLE"),
        sql("SELECT conname FROM pg_constraint WHERE conrelid = 'u'::regclass ORDER BY 1")
            .returns(&["u_Id_e_key", "u_Id_key"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2418.
#[test]
fn should_name_the_unique_constraint_that_an_update_an_upsert_or_copy_breaks() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE one (a INT, b INT, PRIMARY KEY (a, b), CONSTRAINT one_b UNIQUE (b))",
        "INSERT INTO one VALUES (1, 1), (2, 2)",
        "CREATE TABLE added (a INT, b INT, PRIMARY KEY (a, b))",
        "ALTER TABLE added ADD CONSTRAINT added_b UNIQUE (b)",
        "INSERT INTO added VALUES (1, 1)",
    ]);
    let script = [
        sql("UPDATE one SET b = 1 WHERE a = 2")
            .fails("23505")
            .with_error_field('n', "one_b"),
        sql("INSERT INTO one VALUES (3, 1) ON CONFLICT (a, b) DO NOTHING")
            .fails("23505")
            .with_error_field('n', "one_b"),
        sql("COPY one FROM STDIN")
            .copy_input("3\t1\n")
            .fails("23505")
            .with_error_field('n', "one_b"),
        sql("INSERT INTO added VALUES (2, 1)")
            .fails("23505")
            .with_error_field('n', "added_b"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2417.
#[test]
fn should_add_a_unique_column_as_well_as_a_composite_unique_over_it() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE p (d INT, e INT)"]);
    let script = [
        sql("ALTER TABLE p ADD CONSTRAINT p_de UNIQUE (d, e), ADD CONSTRAINT p_d UNIQUE (d)")
            .completes("ALTER TABLE"),
        sql("INSERT INTO p VALUES (1, 1)").completes("INSERT 0 1"),
        sql("INSERT INTO p VALUES (1, 2)")
            .fails("23505")
            .with_error_field('n', "p_d"),
        sql("SELECT conname FROM pg_constraint WHERE conrelid = 'p'::regclass ORDER BY 1")
            .returns(&["p_d", "p_de"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2528.
#[test]
fn should_refuse_an_update_that_duplicates_a_multi_column_index_key() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE d (id INT PRIMARY KEY, a INT, b INT, s TEXT, f BOOLEAN)",
        "CREATE UNIQUE INDEX du ON d (a, b)",
        "INSERT INTO d VALUES (1, 1, 1, 'a', true), (2, 2, 2, 'b', true)",
    ]);
    let script = [
        sql("UPDATE d SET a = 9, b = 9").fails("23505"),
        sql("UPDATE d SET a = 9, b = 9 RETURNING id").fails("23505"),
        sql("WITH w AS (UPDATE d SET a = 9, b = 9 RETURNING *) SELECT * FROM w").fails("23505"),
        sql("BEGIN").completes("BEGIN"),
        sql("SAVEPOINT s").completes("SAVEPOINT"),
        sql("UPDATE d SET a = 9, b = 9").fails("23505"),
        sql("ROLLBACK TO s").completes("ROLLBACK"),
        sql("INSERT INTO d VALUES (3, 3, 3, 'c', true)").completes("INSERT 0 1"),
        sql("COMMIT").completes("COMMIT"),
        sql("SELECT id, a, s FROM d ORDER BY id").returns(&["1|1|a", "2|2|b", "3|3|c"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2528.
#[test]
fn should_refuse_an_update_that_duplicates_a_partial_index_key() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE d (id INT PRIMARY KEY, a INT, b INT, s TEXT, f BOOLEAN)",
        "CREATE UNIQUE INDEX du ON d (a) WHERE f",
        "INSERT INTO d VALUES (1, 1, 1, 'a', true), (2, 2, 2, 'b', true)",
    ]);
    let script = [
        sql("UPDATE d SET a = 9").fails("23505"),
        sql("UPDATE d SET a = 9 RETURNING id").fails("23505"),
        sql("WITH w AS (UPDATE d SET a = 9 RETURNING *) SELECT * FROM w").fails("23505"),
        sql("BEGIN").completes("BEGIN"),
        sql("SAVEPOINT s").completes("SAVEPOINT"),
        sql("UPDATE d SET a = 9").fails("23505"),
        sql("ROLLBACK TO s").completes("ROLLBACK"),
        sql("INSERT INTO d VALUES (3, 3, 3, 'c', true)").completes("INSERT 0 1"),
        sql("COMMIT").completes("COMMIT"),
        sql("SELECT id, a, s FROM d ORDER BY id").returns(&["1|1|a", "2|2|b", "3|3|c"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2528.
#[test]
fn should_refuse_an_update_that_duplicates_a_expression_index_key() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE d (id INT PRIMARY KEY, a INT, b INT, s TEXT, f BOOLEAN)",
        "CREATE UNIQUE INDEX du ON d (lower(s))",
        "INSERT INTO d VALUES (1, 1, 1, 'a', true), (2, 2, 2, 'b', true)",
    ]);
    let script = [
        sql("UPDATE d SET s = 'z'").fails("23505"),
        sql("UPDATE d SET s = 'z' RETURNING id").fails("23505"),
        sql("WITH w AS (UPDATE d SET s = 'z' RETURNING *) SELECT * FROM w").fails("23505"),
        sql("BEGIN").completes("BEGIN"),
        sql("SAVEPOINT s").completes("SAVEPOINT"),
        sql("UPDATE d SET s = 'z'").fails("23505"),
        sql("ROLLBACK TO s").completes("ROLLBACK"),
        sql("INSERT INTO d VALUES (3, 3, 3, 'c', true)").completes("INSERT 0 1"),
        sql("COMMIT").completes("COMMIT"),
        sql("SELECT id, a, s FROM d ORDER BY id").returns(&["1|1|a", "2|2|b", "3|3|c"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2417.
#[test]
fn should_list_a_unique_column_beside_a_composite_unique_over_it() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE q ("A" INT UNIQUE, b INT, UNIQUE ("A", b))"#,
        "CREATE TABLE p (a INT UNIQUE, b INT, UNIQUE (a, b))",
    ]);
    let script = [
        sql("SELECT count(*) FROM pg_constraint WHERE contype = 'u' AND conrelid = 'q'::regclass")
            .returns(&["2"]),
        sql("SELECT count(*) FROM pg_constraint WHERE contype = 'u' AND conrelid = 'p'::regclass")
            .returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2417. The steps of `docs/indexes-and-constraints.md`.
#[test]
fn should_repair_duplicates_before_a_unique_constraint_is_added() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE t (id INT PRIMARY KEY, "Code" INT, b INT, UNIQUE ("Code", b))"#,
        "INSERT INTO t VALUES (1, 1, 1), (2, 1, 2), (3, 2, 1)",
    ]);
    let script = [
        sql(r#"ALTER TABLE t ADD CONSTRAINT t_code UNIQUE ("Code")"#).fails("23505"),
        sql(r#"SELECT "Code", count(*) FROM t GROUP BY "Code" HAVING count(*) > 1"#)
            .returns(&["1|2"]),
        sql(r#"DELETE FROM t WHERE id NOT IN (SELECT min(id) FROM t GROUP BY "Code")"#)
            .completes("DELETE 1"),
        sql(r#"ALTER TABLE t ADD CONSTRAINT t_code UNIQUE ("Code")"#).completes("ALTER TABLE"),
        sql("INSERT INTO t VALUES (4, 2, 9)").fails("23505"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
