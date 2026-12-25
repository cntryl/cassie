//! Open issues about foreign keys: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2177.
#[test]
fn should_keep_every_foreign_key_of_a_column() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE q (id INT PRIMARY KEY)",
        "INSERT INTO p VALUES (1)",
        "INSERT INTO q VALUES (2)",
        "CREATE TABLE c (pid INT REFERENCES p(id), FOREIGN KEY (pid) REFERENCES q(id))",
        "CREATE TABLE e (pid INT REFERENCES p(id))",
    ]);
    let script = [
        sql(
            "SELECT count(*) FROM pg_constraint WHERE contype = 'f' AND conrelid = \
             'c'::regclass",
        )
        .returns(&["2"]),
        sql("INSERT INTO c VALUES (2)").fails("23503"),
        sql("INSERT INTO c VALUES (1)").fails("23503"),
        sql("ALTER TABLE e ADD CONSTRAINT e_q FOREIGN KEY (pid) REFERENCES q(id)")
            .completes("ALTER TABLE"),
        sql("INSERT INTO e VALUES (2)").fails("23503"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2244.
#[test]
fn should_accept_a_foreign_key_to_a_key_of_the_same_alter_table() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE t (a INT, c INT)"]);
    let script = [
        sql(
            "ALTER TABLE t ADD CONSTRAINT f FOREIGN KEY (c) REFERENCES t (a), ADD CONSTRAINT u \
             UNIQUE (a)",
        )
        .completes("ALTER TABLE"),
        sql("INSERT INTO t VALUES (1, 2)").fails("23503"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2383.
#[test]
fn should_check_foreign_keys_when_a_type_change_changes_the_values() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "INSERT INTO p VALUES (1), (2)",
        "CREATE TABLE c (id INT PRIMARY KEY, x INT REFERENCES p(id))",
        "INSERT INTO c VALUES (1, 2)",
    ]);
    let script = [
        sql("ALTER TABLE c ALTER COLUMN x TYPE BIGINT USING x + 10").fails("23503"),
        sql("SELECT x FROM c").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2384.
#[test]
fn should_run_foreign_key_actions_before_checking_other_keys() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE q (id INT PRIMARY KEY)",
        "INSERT INTO q VALUES (1)",
        "CREATE TABLE e (a INT REFERENCES q(id) ON DELETE CASCADE, b INT REFERENCES q(id))",
        "INSERT INTO e VALUES (1, 1)",
    ]);
    let script = [
        sql("DELETE FROM q WHERE id = 1").completes("DELETE 1"),
        sql("SELECT count(*) FROM e").returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2384.
#[test]
fn should_send_only_the_error_of_a_refused_set_default() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "INSERT INTO p VALUES (1), (2)",
        "CREATE TABLE d (x INT DEFAULT 1 REFERENCES p(id) ON DELETE SET DEFAULT)",
        "INSERT INTO d VALUES (1)",
    ]);
    let script = [
        sql("DELETE FROM p WHERE id = 1").fails("23503"),
        sql("SELECT count(*) FROM p").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2384.
#[test]
fn should_refuse_a_restricted_delete_before_cascading_the_same_child() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE c (a INT REFERENCES p(id) ON DELETE CASCADE, \
         b INT REFERENCES p(id) ON DELETE RESTRICT)",
        "INSERT INTO p VALUES (1)",
        "INSERT INTO c VALUES (1, 1)",
    ]);
    let script = [
        sql("DELETE FROM p WHERE id = 1").fails("23001"),
        sql("SELECT * FROM c").returns(&["1|1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2407.
#[test]
fn should_run_foreign_key_actions_on_a_column_with_capitals() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE "User" ("id" INT PRIMARY KEY)"#,
        r#"CREATE TABLE "Post" ("id" INT PRIMARY KEY, "authorId" INT)"#,
        "ALTER TABLE \"Post\" ADD CONSTRAINT \"Post_authorId_fkey\" FOREIGN KEY (\"authorId\") \
         REFERENCES \"User\"(\"id\") ON DELETE CASCADE ON UPDATE CASCADE",
        "CREATE TABLE \"Tag\" (\"id\" INT PRIMARY KEY, \"userId\" INT REFERENCES \
         \"User\"(\"id\") ON DELETE SET NULL)",
        r#"INSERT INTO "User" VALUES (1), (2), (3)"#,
        r#"INSERT INTO "Post" VALUES (1, 1), (2, 2)"#,
        r#"INSERT INTO "Tag" VALUES (3, 3)"#,
    ]);
    let script = [
        sql(r#"DELETE FROM "User" WHERE "id" = 1"#).completes("DELETE 1"),
        sql(r#"UPDATE "User" SET "id" = 5 WHERE "id" = 2"#).completes("UPDATE 1"),
        sql(r#"SELECT "id", "authorId" FROM "Post""#).returns(&["2|5"]),
        sql(r#"DELETE FROM "User" WHERE "id" = 3"#).completes("DELETE 1"),
        sql(r#"SELECT "id", "userId" FROM "Tag""#).returns(&["3|NULL"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2407.
#[test]
fn should_follow_an_indexed_reference_whose_column_contains_a_dot() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE parent (id INT PRIMARY KEY)",
        r#"CREATE TABLE child ("Owner.Id" INT REFERENCES parent(id) ON DELETE CASCADE)"#,
        r#"CREATE INDEX child_owner ON child ("Owner.Id")"#,
        "INSERT INTO parent VALUES (1), (2)",
        "INSERT INTO child VALUES (1), (2)",
    ]);
    let script = [
        sql("DELETE FROM parent WHERE id = 1").completes("DELETE 1"),
        sql(r#"SELECT "Owner.Id" FROM child"#).returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2432.
#[test]
fn should_protect_a_parent_whose_key_has_another_type() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE n (id NUMERIC(6,2) PRIMARY KEY)",
        "CREATE TABLE c (id INT PRIMARY KEY, x INT, CONSTRAINT k FOREIGN KEY (x) REFERENCES \
         n(id))",
        "INSERT INTO n VALUES (1)",
        "INSERT INTO c VALUES (1, 1)",
        "CREATE TABLE n2 (id NUMERIC PRIMARY KEY)",
        "CREATE TABLE c2 (id INT PRIMARY KEY, x INT REFERENCES n2(id) ON DELETE CASCADE)",
        "INSERT INTO n2 VALUES (1)",
        "INSERT INTO c2 VALUES (1, 1)",
        "CREATE TABLE n3 (t TIMESTAMP PRIMARY KEY)",
        "CREATE TABLE c3 (id INT PRIMARY KEY, d DATE REFERENCES n3(t))",
        "INSERT INTO n3 VALUES ('2026-01-02')",
        "INSERT INTO c3 VALUES (1, '2026-01-02')",
    ]);
    let script = [
        sql("DELETE FROM n WHERE id = 1").fails("23503"),
        sql("DELETE FROM n2 WHERE id = 1").completes("DELETE 1"),
        sql("SELECT * FROM c2").returns_nothing(),
        sql("UPDATE n3 SET t = '2026-01-03'").fails("23503"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2432.
#[test]
fn should_find_an_indexed_child_key_with_a_different_storage_type() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE parent (id NUMERIC(6,2) PRIMARY KEY)",
        "CREATE TABLE child (x INT REFERENCES parent(id))",
        "CREATE INDEX child_x ON child(x)",
        "INSERT INTO parent VALUES (1), (2)",
        "INSERT INTO child VALUES (1)",
    ]);
    let script = [
        sql("DELETE FROM parent WHERE id = 2").completes("DELETE 1"),
        sql("DELETE FROM parent WHERE id = 1").fails("23503"),
        sql("SELECT count(*) FROM parent WHERE id = 1").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2509.
#[test]
fn should_check_a_self_reference_after_the_whole_statement() {
    // Arrange
    let mut database =
        Database::with(&["CREATE TABLE e (id INT PRIMARY KEY, boss INT REFERENCES e(id))"]);
    let script = [
        sql("INSERT INTO e VALUES (2, 1), (1, NULL)").completes("INSERT 0 2"),
        sql("UPDATE e SET id = id + 10, boss = boss + 10").completes("UPDATE 2"),
        sql("SELECT id, boss FROM e ORDER BY id").returns(&["11|NULL", "12|11"]),
        sql("DELETE FROM e").completes("DELETE 2"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2509.
#[test]
fn should_check_foreign_keys_after_all_parts_of_a_with_statement() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE a (id INT PRIMARY KEY)",
        "CREATE TABLE b (id INT PRIMARY KEY, a INT REFERENCES a(id))",
        "INSERT INTO a VALUES (1)",
        "INSERT INTO b VALUES (1, 1)",
    ]);
    let script = [
        sql("WITH x AS (INSERT INTO b VALUES (3, 3) RETURNING id) INSERT INTO a VALUES (3)")
            .completes("INSERT 0 1"),
        sql(
            "WITH x AS (DELETE FROM a WHERE id = 1 RETURNING id) DELETE FROM b WHERE a IN \
             (SELECT id FROM x)",
        )
        .completes("DELETE 1"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2156 and #2509.
#[test]
fn should_check_earlier_child_writes_before_a_later_with_cascade() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE c (id INT PRIMARY KEY, par INT REFERENCES p(id) ON UPDATE CASCADE ON DELETE CASCADE, v INT)",
        "INSERT INTO p VALUES (1)",
        "INSERT INTO c VALUES (4, 1, 0), (5, 1, 0)",
    ]);
    let script = [
        sql("WITH a AS (UPDATE c SET v = 1 WHERE id = 4 RETURNING id), \
             b AS (UPDATE p SET id = 2 FROM (SELECT 1 i) x WHERE id = x.i RETURNING p.id) \
             SELECT (SELECT count(*) FROM a), (SELECT count(*) FROM b)")
        .fails("23503"),
        sql("WITH a AS (UPDATE c SET v = 1 WHERE id = 4 RETURNING id), \
             b AS (DELETE FROM p WHERE id = 1 RETURNING id) \
             SELECT (SELECT count(*) FROM a), (SELECT count(*) FROM b)")
        .fails("23503"),
        sql("SELECT id, par, v FROM c ORDER BY id").returns(&["4|1|0", "5|1|0"]),
        sql("WITH a AS (UPDATE c SET v = 1 WHERE id = 4 RETURNING id), \
             b AS (UPDATE p SET id = 2 WHERE id = 1 RETURNING id) \
             SELECT (SELECT count(*) FROM a), (SELECT count(*) FROM b)")
        .fails("23503"),
        sql("UPDATE p SET id = 2 WHERE id = 1").completes("UPDATE 1"),
        sql("SELECT id, par, v FROM c ORDER BY id").returns(&["4|2|0", "5|2|0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2509.
#[test]
fn should_reject_an_orphan_at_the_end_of_a_writing_with_statement() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE c (id INT REFERENCES p(id))",
    ]);
    let script = [
        sql("WITH x AS (INSERT INTO c VALUES (1) RETURNING id) INSERT INTO p VALUES (2)")
            .fails("23503"),
        sql("SELECT count(*) FROM p").returns(&["0"]),
        sql("SELECT count(*) FROM c").returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2457.
#[test]
fn should_validate_fk_preview_against_rewritten_rows_not_old_parent_rows() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE rewritten_parent (id INT PRIMARY KEY, parent_id INT \
             REFERENCES rewritten_parent(id))",
        "INSERT INTO rewritten_parent VALUES (1, NULL), (2, 1)",
    ]);
    let statement = sql("ALTER TABLE rewritten_parent ALTER COLUMN id TYPE BIGINT USING id + 10")
        .fails("23503");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
