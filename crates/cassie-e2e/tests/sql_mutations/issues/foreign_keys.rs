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

/// Refs #2244.
#[test]
fn should_add_a_key_as_well_as_the_reference_to_it_in_either_order() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE u (a INT, c INT)",
        "CREATE TABLE k (a INT, c INT)",
    ]);
    let script = [
        sql("ALTER TABLE u ADD CONSTRAINT u_a UNIQUE (a), ADD CONSTRAINT u_f FOREIGN KEY (c) REFERENCES u (a)").completes("ALTER TABLE"),
        sql("INSERT INTO u VALUES (1, 2)").fails("23503"),
        sql("ALTER TABLE k ADD CONSTRAINT k_f FOREIGN KEY (c) REFERENCES k, ADD PRIMARY KEY (a)").completes("ALTER TABLE"),
        sql("INSERT INTO k VALUES (1, 2)").fails("23503"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2383.
#[test]
fn should_check_the_references_when_a_type_change_rewrites_the_parent_key() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "INSERT INTO p VALUES (1), (2)",
        "CREATE TABLE c (id INT PRIMARY KEY, x INT REFERENCES p(id))",
        "INSERT INTO c VALUES (1, 2)",
    ]);
    let script = [
        sql("ALTER TABLE p ALTER COLUMN id TYPE BIGINT USING id + 10").fails("23503"),
        sql("SELECT id FROM p ORDER BY id").returns(&["1", "2"]),
        sql("ALTER TABLE p ALTER COLUMN id TYPE BIGINT USING id").completes("ALTER TABLE"),
        sql("ALTER TABLE c ALTER COLUMN x TYPE BIGINT USING x - 1").completes("ALTER TABLE"),
        sql("SELECT x FROM c").returns(&["1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2384.
#[test]
fn should_set_null_before_checking_the_other_keys_of_the_row() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE q (id INT PRIMARY KEY)",
        "INSERT INTO q VALUES (1)",
        "CREATE TABLE e (a INT REFERENCES q(id) ON DELETE SET NULL, b INT REFERENCES q(id))",
        "INSERT INTO e VALUES (1, NULL)",
        "CREATE TABLE d (x INT DEFAULT 2, FOREIGN KEY (x) REFERENCES q(id) ON DELETE SET DEFAULT, FOREIGN KEY (x) REFERENCES q(id))",
        "INSERT INTO q VALUES (2), (3)",
        "INSERT INTO d VALUES (3)",
    ]);
    let script = [
        sql("DELETE FROM q WHERE id = 1").completes("DELETE 1"),
        sql("SELECT a, b FROM e").returns(&["NULL|NULL"]),
        sql("DELETE FROM q WHERE id = 3").completes("DELETE 1"),
        sql("SELECT x FROM d").returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2407.
#[test]
fn should_follow_references_whose_names_need_quotes_through_two_levels() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE "Org Unit" ("Unit Id" TEXT PRIMARY KEY)"#,
        r#"CREATE TABLE "Member" ("Id" UUID PRIMARY KEY, "a ""b"" unit" TEXT REFERENCES "Org Unit" ("Unit Id") ON DELETE CASCADE ON UPDATE CASCADE)"#,
        r#"CREATE TABLE "Badge" ("Id" INT PRIMARY KEY, "member.Id" UUID REFERENCES "Member" ("Id") ON DELETE CASCADE)"#,
        r#"INSERT INTO "Org Unit" VALUES ('a'), ('b')"#,
        r#"INSERT INTO "Member" VALUES ('00000000-0000-0000-0000-000000000001', 'a'), ('00000000-0000-0000-0000-000000000002', 'b')"#,
        r#"INSERT INTO "Badge" VALUES (1, '00000000-0000-0000-0000-000000000001'), (2, '00000000-0000-0000-0000-000000000002')"#,
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql(r#"DELETE FROM "Org Unit" WHERE "Unit Id" = 'a'"#).completes("DELETE 1"),
        sql(r#"UPDATE "Org Unit" SET "Unit Id" = 'c' WHERE "Unit Id" = 'b'"#).completes("UPDATE 1"),
        sql("COMMIT").completes("COMMIT"),
        sql(r#"SELECT "a ""b"" unit" FROM "Member""#).returns(&["c"]),
        sql(r#"SELECT "Id" FROM "Badge""#).returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2407.
#[test]
fn should_cascade_through_a_quoted_reference_of_a_table_to_itself() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE "Node" ("Id" INT PRIMARY KEY, "parentId" INT REFERENCES "Node" ("Id") ON DELETE CASCADE)"#,
        r#"INSERT INTO "Node" VALUES (1, NULL), (2, 1), (3, 2), (4, NULL)"#,
    ]);
    let script = [
        sql(r#"DELETE FROM "Node" WHERE "Id" = 1"#).completes("DELETE 1"),
        sql(r#"SELECT "Id" FROM "Node""#).returns(&["4"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #1872.
#[test]
fn should_check_every_row_of_a_multi_row_insert_against_its_parents() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "INSERT INTO p VALUES (1)",
        "CREATE TABLE c (id INT PRIMARY KEY, p INT REFERENCES p(id))",
    ]);
    let script = [
        sql("INSERT INTO c VALUES (1, 9), (2, 1), (2, 1)").fails("23505"),
        sql("INSERT INTO c VALUES (1, 9) RETURNING id").fails("23503"),
        sql("INSERT INTO c VALUES (1, 1), (2, 9), (3, 9)").fails("23503"),
        sql("SELECT * FROM c").returns_nothing(),
        sql("INSERT INTO c VALUES (3, NULL), (4, 1), (5, 1) RETURNING id, p")
            .returns(&["3|NULL", "4|1", "5|1"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #1872.
#[test]
fn should_see_staged_parents_until_a_savepoint_or_a_delete_takes_them() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE c (id INT PRIMARY KEY, p INT REFERENCES p(id))",
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("INSERT INTO p VALUES (5)").completes("INSERT 0 1"),
        sql("SAVEPOINT s").completes("SAVEPOINT"),
        sql("INSERT INTO c VALUES (10, 5), (11, 6)").fails("23503"),
        sql("ROLLBACK TO s").completes("ROLLBACK"),
        sql("INSERT INTO c VALUES (10, 5) RETURNING id").returns(&["10"]),
        sql("ROLLBACK TO s").completes("ROLLBACK"),
        sql("DELETE FROM p WHERE id = 5").completes("DELETE 1"),
        sql("INSERT INTO c VALUES (12, 5)").fails("23503"),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql("SELECT * FROM c").returns_nothing(),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2407.
#[test]
fn should_enforce_foreign_keys_on_quoted_columns_of_mixed_types_in_a_transaction() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE "Acc ount" ("Id.x" UUID PRIMARY KEY, "Na""me" TEXT UNIQUE)"#,
        r#"CREATE TABLE "Li nk" (n INT, "Acc.Id" UUID REFERENCES "Acc ount"("Id.x") ON DELETE CASCADE, "By ""name""" TEXT REFERENCES "Acc ount"("Na""me") ON UPDATE CASCADE ON DELETE SET NULL)"#,
        r#"CREATE TABLE "Ke ep" ("Acc Id" UUID REFERENCES "Acc ount"("Id.x") ON DELETE RESTRICT)"#,
        r#"INSERT INTO "Acc ount" VALUES ('00000000-0000-0000-0000-000000000001', 'a'), ('00000000-0000-0000-0000-000000000002', 'b'), ('00000000-0000-0000-0000-000000000003', 'c')"#,
        r#"INSERT INTO "Li nk" VALUES (1, '00000000-0000-0000-0000-000000000001', 'b'), (2, NULL, 'a'), (3, NULL, 'b')"#,
        r#"INSERT INTO "Ke ep" VALUES ('00000000-0000-0000-0000-000000000003')"#,
    ]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql(r#"UPDATE "Acc ount" SET "Na""me" = 'z' WHERE "Na""me" = 'b'"#).completes("UPDATE 1"),
        sql(r#"DELETE FROM "Acc ount" WHERE "Na""me" = 'a'"#).completes("DELETE 1"),
        sql("COMMIT").completes("COMMIT"),
        sql(r#"SELECT n, "By ""name""" FROM "Li nk" ORDER BY n"#).returns(&["2|NULL", "3|z"]),
        sql(r#"DELETE FROM "Acc ount" WHERE "Na""me" = 'c'"#).fails("23001"),
        sql(r#"SELECT "Na""me" FROM "Acc ount" ORDER BY 1"#).returns(&["c", "z"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2880.
#[test]
fn should_set_any_kind_of_default_when_a_parent_is_deleted() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SEQUENCE s START WITH 7",
        "CREATE DOMAIN parent_id AS INT DEFAULT 1",
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE d (id NUMERIC PRIMARY KEY)",
        "CREATE TABLE c (id INT PRIMARY KEY, \
         dom parent_id REFERENCES p(id) ON DELETE SET DEFAULT ON UPDATE SET DEFAULT, \
         ex INT DEFAULT (1 + 1) REFERENCES p(id) ON DELETE SET DEFAULT ON UPDATE SET DEFAULT, \
         seq INT DEFAULT nextval('s') REFERENCES p(id) ON DELETE SET DEFAULT ON UPDATE SET DEFAULT, \
         amount NUMERIC DEFAULT 2.5 REFERENCES d(id) ON DELETE SET DEFAULT ON UPDATE SET DEFAULT)",
        "CREATE TABLE lost (pid INT DEFAULT (50 + 50) REFERENCES p(id) ON DELETE SET DEFAULT)",
        "INSERT INTO p VALUES (1), (2), (5), (6), (7), (8), (9), (10)",
        "INSERT INTO d VALUES (2.5), (5), (6)",
        "INSERT INTO c VALUES (1, 5, 5, 5, 5), (2, 5, 5, 5, 5)",
        "INSERT INTO lost VALUES (6)",
    ]);
    let script = [
        sql("DELETE FROM p WHERE id = 5").completes("DELETE 1"),
        sql("DELETE FROM d WHERE id = 5").completes("DELETE 1"),
        sql("SELECT id, dom, ex, amount FROM c ORDER BY id").returns(&["1|1|2|2.5", "2|1|2|2.5"]),
        // Each row draws its own value, as `SET seq = DEFAULT` does.
        sql("SELECT seq FROM c ORDER BY seq").returns(&["7", "8"]),
        sql("INSERT INTO p VALUES (5)").completes("INSERT 0 1"),
        sql("UPDATE c SET dom = 5, ex = 5, seq = 5, amount = 6").completes("UPDATE 2"),
        sql("UPDATE p SET id = 50 WHERE id = 5").completes("UPDATE 1"),
        sql("UPDATE d SET id = 60 WHERE id = 6").completes("UPDATE 1"),
        sql("SELECT id, dom, ex, amount FROM c ORDER BY id").returns(&["1|1|2|2.5", "2|1|2|2.5"]),
        sql("SELECT seq FROM c ORDER BY seq").returns(&["9", "10"]),
        sql("DELETE FROM p WHERE id = 6").fails("23503"),
        sql("SELECT pid FROM lost").returns(&["6"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
