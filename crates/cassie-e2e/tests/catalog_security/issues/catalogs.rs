//! Open issues about catalogs: each test shows the right answers.

use crate::support_sql_script::{on, sql, Database};

/// Refs #2546.
#[test]
fn should_confirm_the_existing_root_owner_during_restore() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE raw (id INT)",
        "INSERT INTO raw VALUES (7)",
        "CREATE VIEW raw_v AS SELECT id FROM raw",
        "CREATE SEQUENCE probe_seq START WITH 8",
    ]);
    let script = [
        sql("ALTER TABLE public.raw OWNER TO root").completes("ALTER TABLE"),
        sql(r#"ALTER VIEW public.raw_v OWNER TO "root""#).completes("ALTER VIEW"),
        sql("ALTER SEQUENCE public.probe_seq OWNER TO root").completes("ALTER SEQUENCE"),
        sql("ALTER TABLE public.raw_v OWNER TO root").completes("ALTER TABLE"),
        sql("ALTER TABLE public.probe_seq OWNER TO root").completes("ALTER TABLE"),
        sql("SELECT relname, pg_get_userbyid(relowner) FROM pg_class
             WHERE relname IN ('raw', 'raw_v', 'probe_seq') ORDER BY relname")
        .returns(&["probe_seq|root", "raw|root", "raw_v|root"]),
        sql("SELECT id FROM raw_v").returns(&["7"]),
        sql("SELECT nextval('probe_seq')").returns(&["8"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2546.
#[test]
fn should_validate_restore_owner_confirmation_targets() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE raw (id INT)",
        "CREATE VIEW raw_v AS SELECT id FROM raw",
        "CREATE SEQUENCE probe_seq",
    ]);
    database.add_login("restore_reader");
    let script = [
        sql("GRANT USAGE ON SCHEMA public TO restore_reader").succeeds(),
        sql("ALTER TABLE public.raw OWNER TO restore_reader").fails("0A000"),
        sql("ALTER VIEW public.raw_v OWNER TO restore_reader").fails("0A000"),
        sql("ALTER SEQUENCE public.probe_seq OWNER TO restore_reader").fails("0A000"),
        sql("ALTER TABLE IF EXISTS public.probe_seq OWNER TO restore_reader").fails("0A000"),
        sql("ALTER VIEW IF EXISTS public.raw OWNER TO root").fails("42809"),
        sql("ALTER SEQUENCE IF EXISTS public.raw OWNER TO root").fails("42809"),
        sql("ALTER TABLE public.absent OWNER TO root").fails("42P01"),
        sql("ALTER VIEW public.absent OWNER TO root").fails("42P01"),
        sql("ALTER SEQUENCE public.absent OWNER TO root").fails("42P01"),
        sql("ALTER TABLE IF EXISTS public.absent OWNER TO root").completes("ALTER TABLE"),
        sql("ALTER VIEW IF EXISTS public.absent OWNER TO absent_role").completes("ALTER VIEW"),
        sql("ALTER SEQUENCE IF EXISTS public.absent OWNER TO root").completes("ALTER SEQUENCE"),
        on("reader", "ALTER TABLE public.raw OWNER TO root")
            .logged_in_as("restore_reader")
            .fails("42501"),
        on("reader", "ALTER VIEW public.raw_v OWNER TO root")
            .logged_in_as("restore_reader")
            .fails("42501"),
        on("reader", "ALTER SEQUENCE public.probe_seq OWNER TO root")
            .logged_in_as("restore_reader")
            .fails("42501"),
        on("reader", "CREATE TEMP TABLE private_owner_check (id INT)")
            .logged_in_as("restore_reader")
            .completes("CREATE TABLE"),
        on("reader", "ALTER TABLE private_owner_check OWNER TO root")
            .logged_in_as("restore_reader")
            .fails("42501"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2546.
#[test]
fn should_emit_restore_owner_skip_notices_for_missing_relations() {
    // Arrange
    let mut database = Database::with(&[]);
    let missing = r#"NOTICE 00000: relation "owner_probe_absent" does not exist, skipping"#;
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("CREATE SCHEMA restore_scope").completes("CREATE SCHEMA"),
        sql("CREATE SEQUENCE restore_scope.owner_probe_present").completes("CREATE SEQUENCE"),
        sql("SET LOCAL search_path TO restore_scope").completes("SET"),
        sql("ALTER TABLE IF EXISTS owner_probe_absent OWNER TO absent_role")
            .notifies(missing)
            .completes("ALTER TABLE"),
        sql("ALTER VIEW IF EXISTS owner_probe_absent OWNER TO absent_role")
            .notifies(missing)
            .completes("ALTER VIEW"),
        sql("ALTER SEQUENCE IF EXISTS owner_probe_absent OWNER TO absent_role")
            .notifies(missing)
            .completes("ALTER SEQUENCE"),
        sql("ALTER TABLE IF EXISTS owner_probe_present OWNER TO root")
            .checks_notices()
            .completes("ALTER TABLE"),
        sql("ALTER SEQUENCE IF EXISTS owner_probe_present OWNER TO root")
            .checks_notices()
            .completes("ALTER SEQUENCE"),
        sql("ROLLBACK").completes("ROLLBACK"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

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
fn should_require_connect_for_both_database_size_overloads() {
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
fn should_resolve_privileges_by_object_oid_for_each_role() {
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

/// Refs #2499.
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
            "SELECT table_name FROM information_schema.key_column_usage WHERE table_schema = \
             'public' ORDER BY 1",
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
        sql("SELECT table_name FROM information_schema.key_column_usage WHERE table_schema = 'public' ORDER BY 1")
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

/// Refs #2178.
#[test]
fn should_accept_the_default_constraint_clauses_in_every_place() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p (id INT PRIMARY KEY)",
        "CREATE TABLE late (pid INT)",
    ]);
    let script = [
        sql(
            "CREATE TABLE c1 (id INT PRIMARY KEY NOT DEFERRABLE INITIALLY IMMEDIATE, \
             pid INT REFERENCES p(id) NOT DEFERRABLE INITIALLY IMMEDIATE)",
        )
        .completes("CREATE TABLE"),
        sql(
            "CREATE TABLE c2 (u INT UNIQUE NOT DEFERRABLE INITIALLY IMMEDIATE, v INT, w INT, x INT, \
             UNIQUE (v) NOT DEFERRABLE INITIALLY IMMEDIATE, UNIQUE (w) INITIALLY IMMEDIATE, \
             PRIMARY KEY (x) NOT DEFERRABLE INITIALLY IMMEDIATE)",
        )
        .completes("CREATE TABLE"),
        sql("ALTER TABLE late ADD CONSTRAINT late_fk FOREIGN KEY (pid) REFERENCES p(id) NOT DEFERRABLE INITIALLY IMMEDIATE")
            .completes("ALTER TABLE"),
        sql("INSERT INTO late VALUES (9)").fails("23503"),
        sql("CREATE TABLE c3 (pid INT REFERENCES p(id) DEFERRABLE)").completes("CREATE TABLE"),
        // Refused by Cassie on purpose: it checks a unique key at once.
        sql("CREATE TABLE c4 (u INT UNIQUE DEFERRABLE)").fails("0A000"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2283.
#[test]
fn should_give_each_offered_catalog_column_the_type_of_postgresql() {
    // Arrange
    let mut database =
        Database::with(&["CREATE TABLE typed (id INT DEFAULT 1 CONSTRAINT typed_key PRIMARY KEY)"]);
    let script = [
        sql("SELECT pg_typeof(relname), pg_typeof(relowner), pg_typeof(relreplident), \
             pg_typeof(reltuples), pg_typeof(relchecks) FROM pg_class WHERE relname = 'typed'")
            .returns(&[r#"name|oid|"char"|real|smallint"#]),
        sql("SELECT pg_typeof(nspname), pg_typeof(nspowner) FROM pg_namespace WHERE nspname = 'public'")
            .returns(&["name|oid"]),
        sql("SELECT pg_typeof(attname), pg_typeof(attidentity), pg_typeof(attgenerated), \
             pg_typeof(attstorage), pg_typeof(attcompression), pg_typeof(attstattarget) \
             FROM pg_attribute WHERE attrelid = 'typed'::regclass AND attname = 'id'")
            .returns(&[r#"name|"char"|"char"|"char"|"char"|smallint"#]),
        sql("SELECT pg_typeof(typname), pg_typeof(typlen), pg_typeof(typtype), \
             pg_typeof(typcategory), pg_typeof(typdelim), pg_typeof(typalign) FROM pg_type \
             WHERE typname = 'int4'")
            .returns(&[r#"name|smallint|"char"|"char"|"char"|"char""#]),
        sql("SELECT pg_typeof(amname), pg_typeof(amtype) FROM pg_am LIMIT 1")
            .returns(&[r#"name|"char""#]),
        sql("SELECT pg_typeof(indnatts), pg_typeof(indnkeyatts), pg_typeof(indkey), \
             pg_typeof(indoption) FROM pg_index WHERE indrelid = 'typed'::regclass")
            .returns(&["smallint|smallint|text|text"]),
        sql("SELECT pg_typeof(adnum) FROM pg_attrdef WHERE adrelid = 'typed'::regclass")
            .returns(&["smallint"]),
        sql("SELECT pg_typeof(conname), pg_typeof(contype), pg_typeof(conkey) FROM \
             pg_constraint WHERE conrelid = 'typed'::regclass AND contype = 'p'")
            .returns(&[r#"name|"char"|smallint[]"#]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2283.
#[test]
fn should_keep_pg_index_vectors_as_text() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE typed (id INT PRIMARY KEY)"]);
    let statement = sql(
        "SELECT pg_typeof(indkey), pg_typeof(indoption) FROM pg_index \
                         WHERE indrelid = 'typed'::regclass",
    )
    .returns(&["text|text"]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2283.
#[test]
fn should_keep_parameter_inference_distinct_from_catalog_pg_typeof() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE typed (id INT PRIMARY KEY)"]);
    let script = [
        sql("SELECT 1 FROM pg_class WHERE relkind = $1")
            .parameter_types(&[1042])
            .bind(&["r"])
            .returns(&["1"]),
        sql("SELECT 1 FROM pg_attribute WHERE attrelid = 'typed'::regclass AND attidentity = $1")
            .parameter_types(&[25])
            .bind(&[""])
            .returns(&["1"]),
        sql("SELECT amtype FROM pg_am LIMIT 1")
            .types(&[18])
            .returns(&["t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2353.
#[test]
fn should_keep_apart_constraints_whose_names_differ_in_case() {
    // Arrange
    let mut database = Database::with(&[
        r#"CREATE TABLE nm (id INT, a INT CONSTRAINT kk CHECK (a > 0), b INT CONSTRAINT "KK" CHECK (b > 5))"#,
    ]);
    let script = [
        sql(
            "SELECT conname, pg_get_constraintdef(oid) FROM pg_constraint WHERE conrelid = \
             'nm'::regclass AND contype = 'c' ORDER BY conname",
        )
        .returns(&["KK|CHECK ((b > 5))", "kk|CHECK ((a > 0))"]),
        sql(
            "SELECT count(DISTINCT oid) FROM pg_constraint WHERE conrelid = 'nm'::regclass \
             AND contype = 'c'",
        )
        .returns(&["2"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2469.
#[test]
fn should_return_type_names_with_their_modifiers_from_format_type() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT format_type(1083,3), format_type(1266,2), format_type(1185,3), \
             format_type(1042,14), format_type(1043,14)")
            .returns(&["time(3) without time zone|time(2) with time zone|timestamp(3) with time zone[]|character(10)|character varying(10)"]),
        sql("SELECT format_type(1560,5), format_type(1562,5), format_type(1700,-1), \
             format_type(1231,655366), format_type(1015,14), format_type(1014,14)")
            .returns(&["bit(5)|bit varying(5)|numeric|numeric(10,2)[]|character varying(10)[]|character(10)[]"]),
        sql("SELECT format_type(3807,-1), format_type(1041,-1), format_type(2951,-1), \
             format_type(1001,-1), format_type(1185,-1)")
            .returns(&["jsonb[]|inet[]|uuid[]|bytea[]|timestamp with time zone[]"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2546.
#[test]
fn should_filter_relation_options_as_text_arrays_for_pg_dump() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE dump_opts (id INT)",
        "CREATE INDEX dump_opts_idx ON dump_opts (id) WITH (fillfactor = 81)",
    ]);
    let script = [sql(
        "SELECT array_remove(array_remove(c.reloptions, 'check_option=local'), \
                'check_option=cascaded')::text \
         FROM pg_catalog.pg_class c WHERE c.relname IN ('dump_opts', 'dump_opts_idx') \
         ORDER BY c.relname",
    )
    .returns(&["NULL", "{fillfactor=81}"])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2546.
#[test]
fn should_resolve_the_cast_registry_for_pg_dump() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql(
            "SELECT tableoid, oid, castsource, casttarget, castfunc, castcontext, castmethod \
             FROM pg_catalog.pg_cast",
        )
        .names(&[
            "tableoid",
            "oid",
            "castsource",
            "casttarget",
            "castfunc",
            "castcontext",
            "castmethod",
        ])
        .types(&[26, 26, 26, 26, 24, 25, 25]),
        sql(
            "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_proc p WHERE EXISTS (\
             SELECT 1 FROM pg_catalog.pg_cast c WHERE c.oid > 16383 AND p.oid = c.castfunc))",
        )
        .returns(&["f"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2546.
#[test]
fn should_compare_initial_privileges_with_procedure_acls_for_pg_dump() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT initprivs FROM pg_catalog.pg_init_privs").types(&[1009]),
        sql(
            "SELECT p.oid FROM pg_catalog.pg_proc p LEFT JOIN pg_catalog.pg_init_privs pip \
             ON p.oid = pip.objoid AND pip.classoid = 'pg_proc'::regclass AND pip.objsubid = 0 \
             WHERE p.oid = 0 AND p.proacl IS DISTINCT FROM pip.initprivs",
        )
        .types(&[26]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2546.
#[test]
fn should_describe_empty_text_search_registries_for_pg_dump() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT tableoid, oid, prsname, prsnamespace, prsstart::oid, prstoken::oid, \
                    prsend::oid, prsheadline::oid, prslextype::oid FROM pg_ts_parser")
            .types(&[26, 26, 19, 26, 26, 26, 26, 26, 26]),
        sql("SELECT tableoid, oid, tmplname, tmplnamespace, tmplinit::oid, tmpllexize::oid \
             FROM pg_ts_template")
            .types(&[26, 26, 19, 26, 26, 26]),
        sql("SELECT tableoid, oid, dictname, dictnamespace, dictowner, dicttemplate, dictinitoption \
             FROM pg_ts_dict")
            .types(&[26, 26, 19, 26, 26, 26, 25]),
        sql("SELECT tableoid, oid, cfgname, cfgnamespace, cfgowner, cfgparser FROM pg_ts_config")
            .types(&[26, 26, 19, 26, 26, 26]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2546.
#[test]
fn should_describe_empty_database_object_registries_for_pg_dump() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql(
            "SELECT label, provider, classoid, objoid, objsubid FROM pg_catalog.pg_seclabels \
             ORDER BY classoid, objoid, objsubid",
        )
        .types(&[25, 25, 26, 26, 23]),
        sql("SELECT oid, amprocfamily, amproc FROM pg_amproc").types(&[26, 26, 24]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2546.
#[test]
fn should_expose_nullable_vector_catalog_identities_for_pg_dump() {
    // Arrange
    let mut database = Database::with(&["CREATE EXTENSION vector"]);
    let script = [
        sql("SELECT oprcode::oid FROM pg_catalog.pg_operator ORDER BY oprname")
            .types(&[26])
            .returns(&["NULL", "NULL", "NULL"]),
        sql("SELECT count(*) FROM pg_catalog.pg_amop WHERE oid IS NULL").returns(&["6"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2546.
#[test]
fn should_report_composite_array_dependencies_for_pg_dump() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [sql(
        "SELECT d.classid::bigint, d.objsubid, t.typname, d.deptype \
         FROM pg_catalog.pg_depend d JOIN pg_catalog.pg_type t ON t.oid = d.refobjid \
         JOIN pg_catalog.pg_type graph_ref ON graph_ref.typname = 'graph_element_ref' \
         JOIN pg_catalog.pg_type key_part ON key_part.typname = 'graph_key_part' \
         WHERE d.refclassid = 'pg_type'::regclass AND (\
           (d.classid = 'pg_class'::regclass AND d.objid = graph_ref.typrelid) OR \
           (d.classid = 'pg_type'::regclass AND d.objid = key_part.typarray)) \
         ORDER BY 1, 2",
    )
    .returns(&[
        "1247|0|graph_key_part|i",
        "1259|0|graph_element_ref|i",
        "1259|5|_graph_key_part|n",
    ])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2546.
#[test]
fn should_omit_composite_dependency_targets_outside_the_database() {
    // Arrange
    let mut database = Database::with(&["CREATE DATABASE otherdb"]);
    let script = [
        on("remote", "CREATE TYPE public.remote_t AS (id INTEGER)")
            .in_database("otherdb")
            .completes("CREATE TYPE"),
        sql("CREATE TYPE local_parent AS (remote otherdb.public.remote_t)")
            .completes("CREATE TYPE"),
        sql("SELECT count(*) FROM pg_catalog.pg_depend d \
             JOIN pg_catalog.pg_type t ON t.typrelid = d.objid \
             WHERE t.typname = 'local_parent' AND d.classid = 'pg_class'::regclass \
               AND d.refclassid = 'pg_type'::regclass AND d.objsubid > 0")
        .returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2546.
#[test]
fn should_report_composite_dependencies_on_local_table_row_types() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE dependency_parent (id INT)",
        "CREATE TYPE dependency_holder AS (item dependency_parent, items dependency_parent[])",
    ]);
    let script = [sql(
        "SELECT d.objsubid, target.typname FROM pg_catalog.pg_depend d \
         JOIN pg_catalog.pg_type holder ON holder.typrelid = d.objid \
         JOIN pg_catalog.pg_type target ON target.oid = d.refobjid \
         WHERE holder.typname = 'dependency_holder' AND d.classid = 'pg_class'::regclass \
           AND d.refclassid = 'pg_type'::regclass AND d.objsubid > 0 ORDER BY d.objsubid",
    )
    .returns(&["1|dependency_parent", "2|_dependency_parent"])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// The rows are those of `PostgreSQL` 19.
///
/// Refs #2771.
#[test]
fn should_describe_column_types_with_standard_names() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TYPE mood AS ENUM ('a')",
        "CREATE DOMAIN dd AS VARCHAR(7)",
        "CREATE TYPE comp AS (a INT)",
        "CREATE TABLE ty (a VARCHAR(10), b VARCHAR, c CHAR(3), e TIME, f TIMESTAMP, \
         g TIMESTAMPTZ, h TIMETZ, i INTERVAL, j NUMERIC(5,2), k REAL, l BYTEA, m UUID, n DATE, \
         o JSON, p JSONB, q INT[], r mood, s dd, t comp, u BIT(3), v VARBIT, w INET, x NAME, \
         y SMALLINT, z TIMESTAMP(3), aa BIGINT, ab mood[], ac VARCHAR(10)[], ad INTERVAL(3), \
         ae TIME(2))",
    ]);
    let script = [sql(
        "SELECT column_name, data_type, character_maximum_length, numeric_precision, \
         numeric_scale, datetime_precision, udt_name, domain_name \
         FROM information_schema.columns WHERE table_name = 'ty' ORDER BY ordinal_position",
    )
    .returns(&[
        "a|character varying|10|NULL|NULL|NULL|varchar|NULL",
        "b|character varying|NULL|NULL|NULL|NULL|varchar|NULL",
        "c|character|3|NULL|NULL|NULL|bpchar|NULL",
        "e|time without time zone|NULL|NULL|NULL|6|time|NULL",
        "f|timestamp without time zone|NULL|NULL|NULL|6|timestamp|NULL",
        "g|timestamp with time zone|NULL|NULL|NULL|6|timestamptz|NULL",
        "h|time with time zone|NULL|NULL|NULL|6|timetz|NULL",
        "i|interval|NULL|NULL|NULL|6|interval|NULL",
        "j|numeric|NULL|5|2|NULL|numeric|NULL",
        "k|real|NULL|24|NULL|NULL|float4|NULL",
        "l|bytea|NULL|NULL|NULL|NULL|bytea|NULL",
        "m|uuid|NULL|NULL|NULL|NULL|uuid|NULL",
        "n|date|NULL|NULL|NULL|0|date|NULL",
        "o|json|NULL|NULL|NULL|NULL|json|NULL",
        "p|jsonb|NULL|NULL|NULL|NULL|jsonb|NULL",
        "q|ARRAY|NULL|NULL|NULL|NULL|_int4|NULL",
        "r|USER-DEFINED|NULL|NULL|NULL|NULL|mood|NULL",
        "s|character varying|7|NULL|NULL|NULL|varchar|dd",
        "t|USER-DEFINED|NULL|NULL|NULL|NULL|comp|NULL",
        "u|bit|3|NULL|NULL|NULL|bit|NULL",
        "v|bit varying|NULL|NULL|NULL|NULL|varbit|NULL",
        "w|inet|NULL|NULL|NULL|NULL|inet|NULL",
        "x|name|NULL|NULL|NULL|NULL|name|NULL",
        "y|smallint|NULL|16|0|NULL|int2|NULL",
        "z|timestamp without time zone|NULL|NULL|NULL|3|timestamp|NULL",
        "aa|bigint|NULL|64|0|NULL|int8|NULL",
        "ab|ARRAY|NULL|NULL|NULL|NULL|_mood|NULL",
        "ac|ARRAY|NULL|NULL|NULL|NULL|_varchar|NULL",
        "ad|interval|NULL|NULL|NULL|3|interval|NULL",
        "ae|time without time zone|NULL|NULL|NULL|2|time|NULL",
    ])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// The rows are those of `PostgreSQL` 19.
///
/// Refs #2771.
#[test]
fn should_show_sequence_defaults_as_the_search_path_finds_them() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA s1",
        "CREATE TABLE public.ser (id SERIAL)",
        "CREATE TABLE s1.ser (id SERIAL)",
        "CREATE SEQUENCE q START 100",
        "CREATE SEQUENCE s1.q START 500",
        "CREATE TABLE s1.fed (a INT DEFAULT nextval('public.q'))",
        "ALTER TABLE s1.fed ALTER COLUMN a SET DEFAULT nextval('q'::regclass)",
    ]);
    let columns = "SELECT table_schema, column_default FROM information_schema.columns \
                   WHERE table_name = 'ser' ORDER BY 1";
    let attributes = "SELECT pg_get_expr(d.adbin, d.adrelid) FROM pg_attrdef d \
                      JOIN pg_class c ON c.oid = d.adrelid WHERE c.relname = 'ser' ORDER BY 1";
    let hidden = [
        sql("CREATE TEMP TABLE ser (id SERIAL)").succeeds(),
        // The temporary sequence hides the one of `public`.
        sql("SELECT column_default FROM information_schema.columns \
             WHERE table_name = 'ser' AND table_schema <> 's1' ORDER BY 1")
        .returns(&[
            "nextval('public.ser_id_seq'::regclass)",
            "nextval('ser_id_seq'::regclass)",
        ]),
    ];
    let script = [
        sql(columns).returns(&[
            "public|nextval('ser_id_seq'::regclass)",
            "s1|nextval('s1.ser_id_seq'::regclass)",
        ]),
        sql("INSERT INTO s1.fed DEFAULT VALUES RETURNING a").returns(&["100"]),
        // A serial or identity column uses its own sequence, whatever `public` holds.
        sql("CREATE SEQUENCE own_id_seq START 900").succeeds(),
        sql("CREATE SEQUENCE own_n_seq START 900").succeeds(),
        sql("CREATE TABLE s1.own (id SERIAL, n INT GENERATED ALWAYS AS IDENTITY)").succeeds(),
        sql("ALTER TABLE s1.own ADD COLUMN m SERIAL").succeeds(),
        sql("INSERT INTO s1.own DEFAULT VALUES RETURNING id, n, m").returns(&["1|1|1"]),
        sql("SET search_path TO s1").succeeds(),
        sql(columns).returns(&[
            "public|nextval('public.ser_id_seq'::regclass)",
            "s1|nextval('ser_id_seq'::regclass)",
        ]),
        sql("SET search_path TO pg_catalog").succeeds(),
        sql(columns).returns(&[
            "public|nextval('public.ser_id_seq'::regclass)",
            "s1|nextval('s1.ser_id_seq'::regclass)",
        ]),
        sql(attributes).returns(&[
            "nextval('public.ser_id_seq'::regclass)",
            "nextval('s1.ser_id_seq'::regclass)",
        ]),
        sql("RESET search_path").succeeds(),
    ];

    // Act
    let differences = database.differences(&script) + &database.differences(&hidden);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2771.
#[test]
fn should_index_a_quoted_function_call_like_a_plain_one() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE words (a INT, b TEXT, \"lower\" TEXT, \"odd(name\" INT, \"f(a)\" INT)",
    ]);
    let script = [
        sql("CREATE INDEX words_cut ON words (\"substring\"(b, 1, 2))").succeeds(),
        sql("CREATE UNIQUE INDEX words_low ON words (\"lower\"(b) DESC)").succeeds(),
        sql("CREATE INDEX words_name ON words (\"lower\")").succeeds(),
        sql("CREATE INDEX words_odd ON words (\"odd(name\", \"f(a)\")").succeeds(),
        sql("INSERT INTO words VALUES (1, 'Abc', 'x')").succeeds(),
        sql("SELECT a FROM words WHERE substring(b, 1, 2) = 'Ab'").returns(&["1"]),
        sql("INSERT INTO words VALUES (2, 'aBC', 'x')").fails("23505"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
