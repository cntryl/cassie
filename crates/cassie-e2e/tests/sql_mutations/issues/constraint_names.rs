//! Open issues about constraint names: each test shows the right answers.

use crate::support_sql_script::{sql, Database};

/// Refs #2546.
#[test]
fn should_enforce_a_primary_key_added_with_alter_table_only() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE ordinary (id INT)",
        "CREATE TABLE raw (id INT, payload TEXT)",
        "INSERT INTO raw VALUES (1, 'original')",
    ]);
    let script = [
        sql("ALTER TABLE public.ordinary ADD CONSTRAINT ordinary_pkey PRIMARY KEY (id)")
            .completes("ALTER TABLE"),
        sql("ALTER TABLE ONLY public.raw ADD CONSTRAINT raw_pkey PRIMARY KEY (id)")
            .completes("ALTER TABLE"),
        sql("INSERT INTO raw VALUES (1, 'duplicate')").fails("23505"),
        sql("INSERT INTO raw VALUES (NULL, 'missing')").fails("23502"),
        sql("SELECT id, payload FROM raw").returns(&["1|original"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2320.
#[test]
fn should_name_a_unique_constraint_as_postgresql_does() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE un (v INT UNIQUE)"]);
    let statement = sql("SELECT conname FROM pg_constraint WHERE conrelid = 'un'::regclass")
        .returns(&["un_v_key"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2320.
#[test]
fn should_refuse_to_drop_a_missing_constraint() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE s (v INT NOT NULL)"]);
    let statement = sql("ALTER TABLE s DROP CONSTRAINT s_v_check").fails("42704");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2358.
#[test]
fn should_refuse_a_second_unique_constraint_with_a_used_name() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE d (a INT, b INT)",
        "ALTER TABLE d ADD CONSTRAINT zz UNIQUE (a)",
    ]);
    let script = [
        sql("ALTER TABLE d ADD CONSTRAINT zz UNIQUE (b)").fails("42P07"),
        sql("INSERT INTO d VALUES (1, 1), (1, 2)").fails("23505"),
        sql("CREATE TABLE e (a INT, b INT, CONSTRAINT yy UNIQUE (a), CONSTRAINT yy UNIQUE (b))")
            .fails("42P07"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2376.
#[test]
fn should_drop_a_unique_constraint_after_its_column_was_renamed() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE u (a INT UNIQUE, b INT)",
        "ALTER TABLE u RENAME COLUMN a TO z",
    ]);
    let script = [
        sql("ALTER TABLE u DROP CONSTRAINT u_a_key").completes("ALTER TABLE"),
        sql("INSERT INTO u VALUES (1, 1), (1, 2)").completes("INSERT 0 2"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2376.
#[test]
fn should_refuse_a_used_name_for_a_new_constraint() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE w (a INT)",
        "CREATE TABLE i (x INT)",
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE c (pid INT, CONSTRAINT k CHECK (pid > 0))",
    ]);
    let script = [
        sql("ALTER TABLE w ADD CONSTRAINT i UNIQUE (a)").fails("42P07"),
        sql("ALTER TABLE c ADD CONSTRAINT k FOREIGN KEY (pid) REFERENCES p (id)").fails("42710"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2438.
#[test]
fn should_drop_a_primary_key_by_the_name_in_the_catalogs() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE dp (id INT PRIMARY KEY, v INT)",
        "CREATE TABLE dr (id INT PRIMARY KEY)",
    ]);
    let script = [
        sql("ALTER TABLE dp DROP CONSTRAINT dp_pkey").completes("ALTER TABLE"),
        sql("INSERT INTO dp VALUES (1, 1), (1, 2)").completes("INSERT 0 2"),
        sql("ALTER TABLE dr DROP CONSTRAINT dr_pkey, ADD COLUMN k INT, ADD PRIMARY KEY (k)")
            .completes("ALTER TABLE"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2438.
#[test]
fn should_report_a_primary_key_by_the_name_in_the_catalogs() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE dp (id INT PRIMARY KEY, v INT)",
        "INSERT INTO dp VALUES (1, 1)",
    ]);
    let statement = sql("INSERT INTO dp VALUES (1, 2)")
        .fails("23505")
        .with_error_field('n', "dp_pkey");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2438.
#[test]
fn should_keep_not_null_after_a_primary_key_was_dropped() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE dq (id INT, CONSTRAINT my_key PRIMARY KEY (id))",
        "ALTER TABLE dq DROP CONSTRAINT my_key",
    ]);
    let statement = sql("INSERT INTO dq VALUES (NULL)").fails("23502");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2438.
#[test]
fn should_follow_the_lifecycle_in_the_identity_of_a_not_null_constraint() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE nn_identity (v INT)",
        "ALTER TABLE nn_identity ALTER COLUMN v SET NOT NULL",
        "CREATE TABLE nn_identity_before (old_oid BIGINT)",
        "INSERT INTO nn_identity_before SELECT oid::BIGINT FROM pg_constraint \
         WHERE conrelid = 'nn_identity'::regclass AND contype = 'n'",
    ]);
    let script = [
        sql("ALTER TABLE nn_identity ALTER COLUMN v TYPE BIGINT").completes("ALTER TABLE"),
        sql(
            "SELECT c.oid::BIGINT = b.old_oid FROM pg_constraint c, nn_identity_before b \
             WHERE c.conrelid = 'nn_identity'::regclass AND c.contype = 'n'",
        )
        .returns(&["t"]),
        sql("ALTER TABLE nn_identity ALTER COLUMN v DROP NOT NULL").completes("ALTER TABLE"),
        sql("ALTER TABLE nn_identity ALTER COLUMN v SET NOT NULL").completes("ALTER TABLE"),
        sql(
            "SELECT c.oid::BIGINT <> b.old_oid FROM pg_constraint c, nn_identity_before b \
             WHERE c.conrelid = 'nn_identity'::regclass AND c.contype = 'n'",
        )
        .returns(&["t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2376.
#[test]
fn should_reserve_only_index_backing_constraint_names_in_relation_namespace() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE relation_name (id INT)",
        "CREATE TABLE foreign_name (id INT PRIMARY KEY)",
        "CREATE TABLE relation_owner (id INT PRIMARY KEY, n INT)",
    ]);
    let script = [
        sql("ALTER TABLE relation_owner ADD CONSTRAINT relation_name CHECK (id > 0)")
            .completes("ALTER TABLE"),
        sql(
            "ALTER TABLE relation_owner ADD CONSTRAINT relation_name FOREIGN KEY (n) \
             REFERENCES relation_owner(id)",
        )
        .fails("42710"),
        sql(
            "ALTER TABLE relation_owner ADD CONSTRAINT foreign_name FOREIGN KEY (n) \
             REFERENCES foreign_name(id)",
        )
        .completes("ALTER TABLE"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_number_a_key_name_that_another_relation_has() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE a_pkey (id INT)",
        "CREATE TABLE b_x_key (id INT)",
        "CREATE TABLE c_x_y_key (id INT)",
    ]);
    let script = [sql("CREATE TABLE a (id INT PRIMARY KEY)").completes("CREATE TABLE"), sql("CREATE TABLE b (x INT UNIQUE)").completes("CREATE TABLE"), sql("CREATE TABLE c (x INT, y INT, UNIQUE (x, y))").completes("CREATE TABLE"), sql("SELECT conname FROM pg_constraint WHERE conrelid IN ('a'::regclass, 'b'::regclass, 'c'::regclass) AND contype <> 'n' ORDER BY 1").returns(&["a_pkey1", "b_x_key1", "c_x_y_key1"]), sql("INSERT INTO c VALUES (1, 1), (1, 1)").fails("23505")];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2404.
#[test]
fn should_keep_the_letters_of_a_key_name_in_its_index() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE "Mixed" (id INT PRIMARY KEY)"#,
        r#"CREATE TABLE "a.b" (id INT PRIMARY KEY, "X y" INT UNIQUE, z INT, UNIQUE ("X y", z))"#,
        r#"CREATE TABLE "we""ird" (id INT PRIMARY KEY)"#,
    ]);
    let script = [sql(r#"SELECT relname FROM pg_class WHERE relkind = 'i' AND relname IN ('Mixed_pkey', 'a.b_X y_key', 'a.b_X y_z_key', 'a.b_pkey', 'we"ird_pkey') ORDER BY relname COLLATE "C""#).returns(&["Mixed_pkey", "a.b_X y_key", "a.b_X y_z_key", "a.b_pkey", r#"we"ird_pkey"#]), sql("SELECT c.relname FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid JOIN pg_constraint n ON n.conname = c.relname WHERE i.indisprimary AND c.relname LIKE '%b_pkey'").returns(&["a.b_pkey"]), sql(r#"INSERT INTO "a.b" VALUES (1, 1, 1)"#).completes("INSERT 0 1"), sql(r#"INSERT INTO "a.b" VALUES (1, 1, 1) ON CONFLICT ON CONSTRAINT "a.b_X y_key" DO NOTHING"#).completes("INSERT 0 0"), sql(r#"INSERT INTO "a.b" VALUES (1, 1, 1) ON CONFLICT ON CONSTRAINT "a.b_X y_z_key" DO NOTHING"#).completes("INSERT 0 0"), sql(r#"ALTER TABLE "a.b" RENAME CONSTRAINT "a.b_X y_key" TO "New Key""#).completes("ALTER TABLE"), sql(r#"DROP INDEX "New Key""#).fails("2BP01"), sql(r#"ALTER TABLE "a.b" DROP CONSTRAINT "New Key""#).completes("ALTER TABLE"), sql(r#"INSERT INTO "a.b" VALUES (2, 1, 2)"#).completes("INSERT 0 1"), sql(r#"CREATE UNIQUE INDEX "U 2" ON "a.b" (z)"#).completes("CREATE INDEX"), sql(r#"ALTER TABLE "a.b" ADD CONSTRAINT "U 3" UNIQUE USING INDEX "U 2""#).completes("ALTER TABLE"), sql(r#"ALTER TABLE "a.b" DROP CONSTRAINT "U 3", DROP CONSTRAINT "a.b_X y_z_key", DROP CONSTRAINT "a.b_pkey""#).completes("ALTER TABLE"), sql("SELECT relname FROM pg_class WHERE relkind = 'i' AND relname LIKE 'a.b%'").returns_nothing()];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2404.
#[test]
fn should_number_an_added_key_whose_name_is_taken() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE people (n INT NOT NULL, city TEXT)",
        "CREATE INDEX people_email_key ON people (city)",
        "CREATE INDEX people_pkey ON people (city)",
    ]);
    let script = [sql("ALTER TABLE people ADD COLUMN email TEXT UNIQUE").completes("ALTER TABLE"), sql("ALTER TABLE people ADD PRIMARY KEY (n)").completes("ALTER TABLE"), sql("SELECT conname FROM pg_constraint WHERE contype IN ('p', 'u') AND conname LIKE 'people%' ORDER BY 1").returns(&["people_email_key1", "people_pkey1"])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2358.
#[test]
fn should_refuse_a_constraint_under_the_name_of_another_kind() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE n (a INT CONSTRAINT ck CHECK (a > 0), b INT CONSTRAINT pk PRIMARY KEY, r INT CONSTRAINT fk REFERENCES p (id))",
        "CREATE INDEX idx ON n (r)",
    ]);
    let script = [
        sql("ALTER TABLE n ADD CONSTRAINT ck UNIQUE (a)").fails("42710"),
        sql("ALTER TABLE n ADD CONSTRAINT pk UNIQUE (a)").fails("42P07"),
        sql("ALTER TABLE n ADD CONSTRAINT fk UNIQUE (a)").fails("42710"),
        sql("ALTER TABLE n ADD CONSTRAINT idx UNIQUE (a)").fails("42P07"),
        sql("INSERT INTO n VALUES (-1, 1, NULL)").fails("23514"),
        sql("INSERT INTO n VALUES (1, 1, 9)").fails("23503"),
        sql("INSERT INTO n VALUES (1, 1, NULL)").completes("INSERT 0 1"),
        sql("INSERT INTO n VALUES (1, 2, NULL)").completes("INSERT 0 1"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2358.
#[test]
fn should_keep_two_unique_constraints_whose_names_differ_in_case() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE uq (x INT CONSTRAINT "U" UNIQUE, y INT CONSTRAINT "u" UNIQUE)"#,
        "CREATE TABLE added (a INT, b INT)",
        r#"ALTER TABLE added ADD CONSTRAINT "Zz" UNIQUE (a)"#,
        "ALTER TABLE added ADD CONSTRAINT zz UNIQUE (b)",
        "INSERT INTO uq VALUES (1, 1)",
        "INSERT INTO added VALUES (1, 1)",
    ]);
    let script = [
        sql("INSERT INTO uq VALUES (1, 2)")
            .fails("23505")
            .with_error_field('n', "U"),
        sql("INSERT INTO uq VALUES (2, 1)")
            .fails("23505")
            .with_error_field('n', "u"),
        sql("INSERT INTO added VALUES (1, 2)")
            .fails("23505")
            .with_error_field('n', "Zz"),
        sql("INSERT INTO added VALUES (2, 1)")
            .fails("23505")
            .with_error_field('n', "zz"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2376.
#[test]
fn should_drop_the_index_of_a_unique_constraint_after_table_as_well_as_column_renames() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE u (a INT UNIQUE, b INT)",
        "ALTER TABLE u RENAME COLUMN a TO z",
        "ALTER TABLE u RENAME TO moved",
    ]);
    let script = [
        sql("ALTER TABLE moved DROP CONSTRAINT u_a_key").completes("ALTER TABLE"),
        sql("INSERT INTO moved VALUES (1, 1), (1, 2)").completes("INSERT 0 2"),
        sql("SELECT indexname FROM pg_indexes WHERE tablename = 'moved'").returns_nothing(),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2376.
#[test]
fn should_keep_both_rules_when_a_foreign_key_takes_the_name_of_a_check() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE np (id INT PRIMARY KEY)",
        "CREATE TABLE nc (id INT PRIMARY KEY, x INT CONSTRAINT k CHECK (x > 0), y INT)",
    ]);
    let script = [
        sql("ALTER TABLE nc ADD CONSTRAINT k FOREIGN KEY (y) REFERENCES np(id)").fails("42710"),
        sql("INSERT INTO nc VALUES (1, -1, NULL)").fails("23514"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2376.
#[test]
fn should_keep_the_new_rule_when_one_statement_drops_and_adds_its_name() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE ch (id INT PRIMARY KEY, x INT, CONSTRAINT k FOREIGN KEY (x) REFERENCES p(id))",
    ]);
    let script = [
        sql("ALTER TABLE ch ADD CONSTRAINT k FOREIGN KEY (x) REFERENCES p(id), DROP CONSTRAINT k")
            .completes("ALTER TABLE"),
        sql("INSERT INTO ch VALUES (1, 77)").fails("23503"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
