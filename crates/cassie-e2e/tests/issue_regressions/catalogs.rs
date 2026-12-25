//! Open issues about catalogs: each test shows the right answers.

use crate::support_sql_script::{on, sql, Database};

/// Refs #2161.
#[test]
fn should_hide_the_internal_table_of_a_materialized_view() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE plain (a INT, b TEXT)",
        "CREATE MATERIALIZED VIEW mv AS SELECT a, b FROM plain",
    ]);
    let script = [
        sql("SELECT relname, relkind FROM pg_class WHERE relname LIKE '%mv%'").returns(&["mv|m"]),
        sql("SELECT table_name FROM information_schema.tables WHERE table_name LIKE '%mv%'")
            .returns_nothing(),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2178.
#[test]
fn should_quote_names_in_a_constraint_definition() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE "Par" ("Id" INT PRIMARY KEY)"#,
        r#"CREATE TABLE f ("Pid" INT, FOREIGN KEY ("Pid") REFERENCES "Par"("Id"))"#,
    ]);
    let statement = sql(
        "SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conrelid = 'f'::regclass \
         AND contype = 'f'",
    )
    .returns(&[r#"FOREIGN KEY ("Pid") REFERENCES "Par"("Id")"#]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2178.
#[test]
fn should_accept_the_default_constraint_clauses() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE p (id INT PRIMARY KEY)"]);
    let statement = sql(
        "CREATE TABLE g (pid INT, FOREIGN KEY (pid) REFERENCES p(id) NOT DEFERRABLE INITIALLY \
         IMMEDIATE)",
    )
    .completes("CREATE TABLE");

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2281.
#[test]
fn should_read_pg_attribute_after_another_session_dropped_a_table() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE nov (id INT)", "CREATE TABLE gone (id INT)"]);
    let script = [
        sql("BEGIN ISOLATION LEVEL REPEATABLE READ").completes("BEGIN"),
        sql("SELECT count(*) FROM nov").returns(&["0"]),
        on("b", "DROP TABLE gone").completes("DROP TABLE"),
        sql("SELECT count(*) > 0 FROM pg_attribute").returns(&["t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2283.
#[test]
fn should_give_catalog_columns_the_types_of_postgresql() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT pg_typeof(relkind) FROM pg_class LIMIT 1").returns(&[r#""char""#]),
        sql("SELECT pg_typeof(c.relkind), pg_typeof(c.relpersistence) FROM pg_class AS c LIMIT 1")
            .returns(&[r#""char"|"char""#]),
        sql("CREATE TABLE local_kind (relkind CHAR(1))").completes("CREATE TABLE"),
        sql("INSERT INTO local_kind VALUES ('x')").completes("INSERT 0 1"),
        sql("SELECT pg_typeof(relkind) FROM local_kind").returns(&["character"]),
        sql("SELECT pg_typeof(attnum) FROM pg_attribute LIMIT 1").returns(&["smallint"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2352.
#[test]
fn should_require_connect_for_database_size_by_name_and_oid() {
    // Arrange
    let mut database = Database::with(&["CREATE DATABASE analytics"]);
    database.add_login("reader");
    let by_name = "SELECT pg_catalog.pg_database_size('analytics')";
    let by_oid = "SELECT pg_database_size(oid) FROM pg_database WHERE datname = 'analytics'";
    let script = [
        sql("GRANT CONNECT ON DATABASE postgres TO reader").completes("GRANT"),
        on("reader", by_name).logged_in_as("reader").fails("42501"),
        on("reader", by_oid).logged_in_as("reader").fails("42501"),
        sql("GRANT CONNECT ON DATABASE analytics TO reader").completes("GRANT"),
        on("reader", "SELECT pg_database_size(oid) = pg_database_size(datname) FROM pg_database WHERE datname = 'analytics'")
            .logged_in_as("reader")
            .returns(&["t"]),
        sql("SELECT pg_database_size(NULL::name), pg_database_size(NULL::oid)")
            .returns(&["NULL|NULL"]),
        sql("SELECT pg_database_size(0::oid)").fails("42704"),
        sql("SELECT pg_database_size('ANALYTICS')").fails("3D000"),
        sql("SELECT has_database_privilege('ANALYTICS', 'CONNECT')").fails("3D000"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2419.
#[test]
fn should_resolve_privileges_by_object_oid_for_admin_and_reader() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE a (n INT)"]);
    database.add_login("reader");
    let script = [
        sql("SELECT has_database_privilege(0::oid, 'CONNECT'), has_schema_privilege(0::oid, 'USAGE'), has_table_privilege(0::oid, 'SELECT')")
            .returns(&["t|t|NULL"]),
        sql("SELECT has_database_privilege('reader', 0::oid, 'CONNECT'), has_schema_privilege('reader', 0::oid, 'USAGE'), has_table_privilege('reader', 0::oid, 'SELECT')")
            .returns(&["NULL|NULL|NULL"]),
        sql("GRANT SELECT ON TABLE a TO reader").completes("GRANT"),
        sql("SELECT has_table_privilege('reader', 'a'::regclass::oid, 'SELECT'), has_table_privilege('reader', 'a'::regclass::oid, 'INSERT')")
            .returns(&["t|f"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2352.
#[test]
fn should_answer_the_detailed_database_list_of_psql() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT pg_database_size(current_database()) > 0").returns(&["t"]),
        sql("SELECT pg_size_pretty(pg_database_size(current_database())) IS NOT NULL")
            .returns(&["t"]),
        sql("SELECT spcname FROM pg_tablespace ORDER BY spcname")
            .returns(&["pg_default", "pg_global"]),
        sql("SELECT count(dattablespace) > 0 FROM pg_database").returns(&["t"]),
        sql(
            "SELECT spcname, shobj_description(t.oid, 'pg_tablespace') IS NULL \
             FROM pg_tablespace t JOIN pg_database d ON t.oid = d.dattablespace \
             WHERE d.datname = current_database()",
        )
        .returns(&["pg_default|t"]),
        sql(
            "SELECT shobj_description(oid, 'pg_database') IS NULL FROM pg_database WHERE \
             datname = 'none' OR datname = current_database()",
        )
        .returns(&["t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2353.
#[test]
fn should_show_constraints_as_postgresql_does() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE cn (\"User Name\" TEXT, a INT, b INT, UNIQUE (\"User Name\"), PRIMARY \
         KEY (a, b), UNIQUE (a))",
        "CREATE TABLE cf (x INT REFERENCES cn (a))",
    ]);
    let script = [
        sql(
            "SELECT conname, pg_get_constraintdef(oid) FROM pg_constraint WHERE conrelid = \
             'cn'::regclass ORDER BY conname",
        )
        .returns(&[
            r#"cn_User Name_key|UNIQUE ("User Name")"#,
            "cn_a_key|UNIQUE (a)",
            "cn_a_not_null|NOT NULL a",
            "cn_b_not_null|NOT NULL b",
            "cn_pkey|PRIMARY KEY (a, b)",
        ]),
        sql("SELECT unique_constraint_name FROM information_schema.referential_constraints")
            .returns(&["cn_a_key"]),
        sql(
            "SELECT c.relname FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE \
             i.indrelid = 'cn'::regclass ORDER BY 1",
        )
        .returns(&["cn_User Name_key", "cn_a_key", "cn_pkey"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2419.
#[test]
fn should_answer_the_lookups_of_psql_list_commands() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE k (id INT PRIMARY KEY)"]);
    let script = [
        sql("SELECT has_schema_privilege('public', 'CREATE')").returns(&["t"]),
        sql("SELECT has_schema_privilege('public'::regnamespace::oid, 'USAGE')").returns(&["t"]),
        sql("SELECT to_regclass('k') = $1")
            .bind(&["1"])
            .returns(&["f"]),
        sql(
            "SELECT constraint_name FROM information_schema.table_constraints WHERE table_name \
             = 'k' ORDER BY 1",
        )
        .returns(&["k_id_not_null", "k_pkey"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2469.
#[test]
fn should_return_type_names_from_format_type() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql(
            "SELECT format_type(1700,655366), format_type(1184,3), format_type(1009,-1), \
             format_type(700,-1), format_type(3802,-1)",
        )
        .returns(&["numeric(10,2)|timestamp(3) with time zone|text[]|real|jsonb"]),
        sql(
            "SELECT format_type(1186,-1), format_type(1184,-1), format_type(1266,-1), \
             format_type(869,-1), format_type(19,-1), format_type(26,-1)",
        )
        .returns(&["interval|timestamp with time zone|time with time zone|inet|name|oid"]),
        sql(
            "SELECT format_type(1560,-1), format_type(1562,-1), format_type(1042,-1), \
             format_type(1007,-1), format_type(1231,-1), format_type(1114,3)",
        )
        .returns(&[
            r#""bit"|bit varying|bpchar|integer[]|numeric[]|timestamp(3) without time zone"#,
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2499.
#[test]
fn should_show_constraints_only_for_tables_the_role_may_read() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE payroll (id INT PRIMARY KEY, ssn TEXT UNIQUE, pid INT REFERENCES p(id))",
    ]);
    database.add_login("u");
    let script = [
        sql("GRANT CONNECT ON DATABASE postgres TO u").completes("GRANT"),
        on(
            "u",
            "SELECT table_name, column_name FROM information_schema.key_column_usage WHERE \
             table_schema = 'public' ORDER BY 1, 2",
        )
        .logged_in_as("u")
        .returns_nothing(),
        on(
            "u",
            "SELECT table_name, constraint_type FROM information_schema.table_constraints \
             ORDER BY 1, 2",
        )
        .logged_in_as("u")
        .returns_nothing(),
        on(
            "u",
            "SELECT count(*) FROM information_schema.referential_constraints",
        )
        .logged_in_as("u")
        .returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_filter_each_constraint_view_by_its_required_table_privileges() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE c (id INT REFERENCES p(id))",
    ]);
    database.add_login("reader");
    let script = [
        sql("GRANT USAGE ON SCHEMA public TO reader").completes("GRANT"),
        sql("GRANT SELECT ON c TO reader").completes("GRANT"),
        on(
            "reader",
            "SELECT table_name FROM information_schema.key_column_usage ORDER BY 1",
        )
        .logged_in_as("reader")
        .returns(&["c"]),
        on(
            "reader",
            "SELECT count(*) FROM information_schema.table_constraints",
        )
        .logged_in_as("reader")
        .returns(&["0"]),
        on(
            "reader",
            "SELECT count(*) FROM information_schema.referential_constraints",
        )
        .logged_in_as("reader")
        .returns(&["0"]),
        sql("GRANT INSERT ON c TO reader").completes("GRANT"),
        on(
            "reader",
            "SELECT table_name FROM information_schema.table_constraints ORDER BY 1",
        )
        .logged_in_as("reader")
        .returns(&["c"]),
        on(
            "reader",
            "SELECT count(*) FROM information_schema.referential_constraints",
        )
        .logged_in_as("reader")
        .returns(&["1"]),
        sql("SELECT table_name FROM information_schema.key_column_usage ORDER BY 1")
            .returns(&["c", "p"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

#[test]
fn should_show_the_namespace_of_a_constraint() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE n (id INT CONSTRAINT n_key PRIMARY KEY)"]);
    let script = [sql("SELECT c.conname, c.connamespace = r.relnamespace FROM pg_constraint c JOIN pg_class r ON r.oid = c.conrelid WHERE r.oid = 'n'::regclass AND c.contype = 'p'").returns(&["n_key|t"])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
