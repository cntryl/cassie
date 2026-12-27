//! Open issues about the catalog queries of clients and tools: each test shows
//! the right answers.

use crate::support_sql_fixture::sql_fixture;
use crate::support_sql_script::{on, sql, Database};
use cassie::types::Value;

const KEYED: [&str; 2] = [
    "CREATE TABLE kk (id INT CONSTRAINT kk_pkey PRIMARY KEY, n TEXT UNIQUE)",
    "CREATE VIEW kv AS SELECT id FROM kk",
];

/// Refs #2473.
#[test]
fn should_offer_the_catalog_columns_that_clients_select() {
    // Arrange
    let mut database = Database::with(&KEYED);
    let script = [
        sql("SELECT attlen, attndims FROM pg_attribute WHERE attrelid = 'kk'::regclass AND attname = 'id'")
            .returns(&["4|0"]),
        sql("SELECT datallowconn, datistemplate FROM pg_database WHERE datname = current_database()")
            .returns(&["t|f"]),
        sql("SELECT typinput, typreceive FROM pg_type WHERE typname = 'int4'").succeeds(),
        sql("SELECT connamespace, confdeltype, confupdtype FROM pg_constraint LIMIT 1").succeeds(),
        sql("SELECT relpages >= 0, relhassubclass FROM pg_class WHERE relname = 'kk'")
            .returns(&["t|f"]),
        sql("SELECT indclass, indimmediate FROM pg_index LIMIT 1").succeeds(),
        sql("SELECT numeric_precision_radix, is_updatable, table_catalog, identity_increment \
             FROM information_schema.columns WHERE table_name = 'kk' AND column_name = 'id'")
            .returns(&["2|YES|postgres|NULL"]),
        sql("SELECT is_deferrable FROM information_schema.table_constraints \
             WHERE table_name = 'kk' AND constraint_type = 'PRIMARY KEY'")
            .returns(&["NO"]),
        sql("SELECT is_updatable FROM information_schema.views WHERE table_name = 'kv'")
            .returns(&["YES"]),
        sql("SELECT table_catalog FROM information_schema.tables WHERE table_name = 'kk'")
            .returns(&["postgres"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2473.
#[test]
fn should_offer_the_catalog_relations_that_clients_read() {
    // Arrange
    let mut database = Database::with(&KEYED);
    let script = [
        sql("SELECT collnamespace, collcollate FROM pg_collation LIMIT 1").succeeds(),
        sql("SELECT count(*) FROM pg_catalog.pg_statio_all_tables WHERE relname = 'kk'")
            .returns(&["1"]),
        sql(
            "SELECT column_name FROM information_schema.constraint_column_usage \
             WHERE table_name = 'kk' AND column_name = 'id'",
        )
        .succeeds(),
        sql(
            "SELECT constraint_schema FROM information_schema.key_column_usage \
             WHERE table_name = 'kk' ORDER BY 1",
        )
        .returns(&["public", "public"]),
        sql("SELECT tableoid = 'pg_class'::regclass FROM pg_class WHERE relname = 'kk'")
            .returns(&["t"]),
        sql("SELECT pg_typeof(array_agg(attname)) FROM pg_attribute \
             WHERE attrelid = 'kk'::regclass AND attnum > 0")
        .returns(&["name[]"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2474.
#[test]
fn should_run_the_catalog_functions_that_clients_use() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE r (id INT)",
        "CREATE TABLE kk (id INT CONSTRAINT kk_pkey PRIMARY KEY)",
    ]);
    let script = [
        sql("SELECT information_schema._pg_expandarray(ARRAY[7,8])").returns(&["(7,1)", "(8,2)"]),
        sql("SELECT current_database()::information_schema.sql_identifier").returns(&["postgres"]),
        sql("SELECT count(*) > 0 FROM pg_get_keywords()").returns(&["t"]),
        sql("SELECT unnest(ARRAY[1,2])").returns(&["1", "2"]),
        sql("SELECT generate_subscripts(ARRAY[1],1)").returns(&["1"]),
        sql("SELECT k FROM generate_subscripts(ARRAY[7,8], 1) AS k").returns(&["1", "2"]),
        sql("SELECT pg_relation_size('r') >= 0, pg_total_relation_size('r') >= 0")
            .returns(&["t|t"]),
        sql(
            "SELECT pg_size_pretty(sum(pg_total_relation_size(oid))) IS NOT NULL FROM pg_class \
             WHERE relkind = 'r'",
        )
        .returns(&["t"]),
        sql("SELECT has_schema_privilege(2200,'USAGE')").returns(&["t"]),
        sql("SELECT nullif(23::oid, 0)").returns(&["23"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2474.
#[test]
fn should_offer_the_catalog_types_as_well_as_views_that_clients_use() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE kk (id INT CONSTRAINT kk_pkey PRIMARY KEY)"]);
    let script = [
        sql(r#"SELECT NULL::"char""#).returns(&["NULL"]),
        sql(
            "SELECT column_name FROM information_schema.constraint_column_usage \
             WHERE table_name = 'kk' AND constraint_name = 'kk_pkey'",
        )
        .returns(&["id"]),
        sql("SELECT count(*) > 0 FROM pg_language").returns(&["t"]),
        sql("SELECT setting FROM pg_settings WHERE name = 'max_index_keys'").returns(&["32"]),
        sql(
            "SELECT 1 = ANY (indkey), array_position(indkey, 1::int2) FROM pg_index \
             WHERE indrelid = 'kk'::regclass AND indisprimary",
        )
        .returns(&["t|0"]),
        sql(
            "SELECT a.attname FROM pg_index ix JOIN pg_attribute a ON a.attrelid = ix.indrelid \
             AND a.attnum = ANY (ix.indkey) WHERE ix.indrelid = 'kk'::regclass",
        )
        .returns(&["id"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2546. Only the first catalog query of `pg_dump`; a whole dump needs the tool.
#[test]
fn should_answer_the_first_catalog_query_of_pg_dump() {
    // Arrange
    let mut database = Database::with(&[]);
    let statement = sql(
        "SELECT x.tableoid, x.oid, x.extname, n.nspname, x.extrelocatable, x.extversion, \
         x.extconfig, x.extcondition FROM pg_extension x \
         JOIN pg_namespace n ON n.oid = x.extnamespace",
    )
    .succeeds();

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2546.
#[test]
fn should_resolve_typed_tableoid_on_supported_base_catalogs() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE oid_witness (id INT)"]);
    let script = [
        sql(
            "SELECT n.tableoid, n.oid FROM pg_catalog.pg_namespace AS n WHERE n.nspname = 'public'",
        )
        .names(&["tableoid", "oid"])
        .types(&[26, 26])
        .returns(&["2615|2200"]),
        sql("SELECT tableoid FROM pg_namespace WHERE nspname = 'public'")
            .names(&["tableoid"])
            .types(&[26])
            .returns(&["2615"]),
        sql("SELECT pg_namespace.tableoid FROM pg_catalog.pg_namespace WHERE nspname = 'public'")
            .types(&[26])
            .returns(&["2615"]),
        sql("SELECT tableoid FROM pg_proc LIMIT 1")
            .types(&[26])
            .returns(&["1255"]),
        sql("SELECT a.tableoid FROM pg_attribute a LIMIT 1")
            .types(&[26])
            .returns(&["1249"]),
        sql("SELECT tableoid FROM pg_catalog.pg_tables LIMIT 1").fails("42703"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2546.
#[test]
fn should_export_catalog_tableoid_only_when_explicitly_projected() {
    // Arrange
    let mut database = Database::with(&["CREATE EXTENSION vector"]);
    let namespace_columns = ["oid", "nspname", "nspowner", "nspacl"];
    let script = [
        sql("SELECT * FROM pg_catalog.pg_namespace WHERE 1 = 0")
            .names(&namespace_columns)
            .returns_nothing(),
        sql("SELECT n.* FROM pg_catalog.pg_namespace AS n WHERE 1 = 0")
            .names(&namespace_columns)
            .returns_nothing(),
        sql("SELECT d.tableoid FROM (SELECT * FROM pg_namespace) d LIMIT 1").fails("42703"),
        sql("SELECT d.tableoid FROM (SELECT n.tableoid FROM pg_namespace n) d LIMIT 1")
            .names(&["tableoid"])
            .types(&[26])
            .returns(&["2615"]),
        sql("SELECT d.tableoid FROM (SELECT * FROM pg_class) d LIMIT 1")
            .types(&[26])
            .returns(&["1259"]),
        sql("SELECT d.tableoid FROM (SELECT * FROM pg_type) d LIMIT 1")
            .types(&[26])
            .returns(&["1247"]),
        sql("SELECT d.tableoid FROM (SELECT * FROM pg_extension) d LIMIT 1")
            .types(&[26])
            .returns(&["3079"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2546.
#[test]
fn should_prefer_a_positional_alias_named_tableoid_over_the_system_column() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT n.tableoid, pg_typeof(n.tableoid)::text
             FROM pg_namespace AS n(oid_alias, tableoid) WHERE n.tableoid = 'public'")
        .types(&[19, 25])
        .returns(&["public|name"]),
        sql("SELECT tableoid FROM pg_namespace AS n(tableoid) WHERE n.nspname = 'public'")
            .types(&[26])
            .returns(&["2200"]),
        sql("SELECT n.tableoid, p.tableoid
             FROM pg_namespace AS n(tableoid), pg_proc AS p
             WHERE n.nspname = 'public' AND p.oid = 870::oid")
        .types(&[26, 26])
        .returns(&["2200|1255"]),
        sql("SELECT n.* FROM pg_namespace AS n(oid_alias, tableoid) WHERE 1 = 0")
            .names(&["oid_alias", "tableoid", "nspowner", "nspacl"])
            .returns_nothing(),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2546.
#[test]
fn should_preserve_catalog_tableoid_ownership_through_joins() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql("SELECT tableoid FROM pg_namespace n, pg_proc p LIMIT 1").fails("42702"),
        sql("SELECT tableoid FROM pg_namespace CROSS JOIN pg_class LIMIT 1").fails("42702"),
        sql("SELECT n.tableoid, p.tableoid
             FROM pg_namespace n LEFT JOIN pg_proc p ON p.oid = 0::oid
             WHERE n.nspname = 'public'")
        .types(&[26, 26])
        .returns(&["2615|NULL"]),
        sql("SELECT n.tableoid, p.tableoid
             FROM pg_namespace n LEFT JOIN pg_proc p ON p.oid = 870::oid
             WHERE n.nspname = 'public'")
        .types(&[26, 26])
        .returns(&["2615|1255"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2546.
#[test]
fn should_return_the_default_acl_alongside_explicit_schema_grants_for_pg_dump() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE ROLE acl_reader",
        "GRANT USAGE ON SCHEMA public TO acl_reader",
    ]);
    let script = [
        sql("SELECT n.tableoid, n.oid, n.nspname, n.nspowner, n.nspacl,
                    acldefault('n', n.nspowner) AS acldefault FROM pg_namespace n")
        .succeeds(),
        sql("SELECT n.tableoid, n.oid, n.nspname, n.nspowner, n.nspacl,
                    acldefault('n', n.nspowner) AS acldefault
             FROM pg_namespace n WHERE n.nspname = 'public'")
        .names(&[
            "tableoid",
            "oid",
            "nspname",
            "nspowner",
            "nspacl",
            "acldefault",
        ])
        .types(&[26, 26, 19, 26, 1009, 1009])
        .returns(&["2615|2200|public|10|{acl_reader=U/root}|{root=UC/root}"]),
        sql("SELECT pg_catalog.acldefault($1, $2)")
            .bind(&["n", "10"])
            .parameter_types(&[25, 26])
            .types(&[1009])
            .returns(&["{root=UC/root}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2546.
#[test]
fn should_render_postgres_default_privileges_for_each_supported_object_kind() {
    // Arrange
    let mut database = Database::with(&[]);
    let statement = sql(
        "SELECT kind, pg_catalog.acldefault(kind, current_user::regrole::oid)
                        FROM (VALUES ('c'), ('r'), ('s'), ('d'), ('f'), ('l'), ('L'), ('n'),
                                     ('p'), ('t'), ('F'), ('S'), ('T')) AS kinds(kind)
                        ORDER BY kind",
    )
    .types(&[25, 1009])
    .returns(&[
        "F|{root=U/root}",
        "L|{root=rw/root}",
        "S|{root=U/root}",
        "T|{=U/root,root=U/root}",
        "c|{}",
        "d|{=Tc/root,root=CTc/root}",
        "f|{=X/root,root=X/root}",
        "l|{=U/root,root=U/root}",
        "n|{root=UC/root}",
        "p|{root=sA/root}",
        "r|{root=arwdDxtm/root}",
        "s|{root=rwU/root}",
        "t|{root=C/root}",
    ]);

    // Act
    let differences = database.differences(&[statement]);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2546.
#[test]
fn should_render_default_acl_role_labels() {
    // Arrange
    let mut database =
        Database::with(&[r#"CREATE ROLE "Mixed.role""#, r#"CREATE ROLE "MixedRole""#]);
    let script = [
        sql(r#"SELECT acldefault('n', '"Mixed.role"'::regrole::oid)"#)
            .returns(&[r#"{"\"Mixed.role\"=UC/\"Mixed.role\""}"#]),
        sql(r#"SELECT acldefault('n', '"MixedRole"'::regrole::oid)"#)
            .returns(&["{MixedRole=UC/MixedRole}"]),
        sql("SELECT acldefault('r', 4294967295::oid), acldefault('r', 0::oid)")
            .returns(&["{4294967295=arwdDxtm/4294967295}|{=arwdDxtm/0}"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2546.
#[test]
fn should_handle_default_acl_input_boundaries() {
    // Arrange
    let mut database = Database::with(&[]);
    let script = [
        sql(
            "SELECT pg_catalog.acldefault('n', 10), acldefault('n', '10'), \
             acldefault('n', 10::oid)",
        )
        .types(&[1009, 1009, 1009])
        .returns(&["{root=UC/root}|{root=UC/root}|{root=UC/root}"]),
        sql("SELECT acldefault('r', -1), acldefault('r', '-1')")
            .returns(&["{4294967295=arwdDxtm/4294967295}|{4294967295=arwdDxtm/4294967295}"]),
        sql("SELECT acldefault(NULL::text, 10::oid), acldefault('n', NULL::oid)")
            .types(&[1009, 1009])
            .returns(&["NULL|NULL"]),
        sql("SELECT pg_catalog.acldefault(NULL::text, 4294967296)").fails("22003"),
        sql("SELECT acldefault(NULL::text, '4294967296')").fails("22003"),
        sql("SELECT acldefault(NULL::text, true)").fails("42883"),
        sql("SELECT acldefault('z', NULL::oid)")
            .types(&[1009])
            .returns(&["NULL"]),
        sql("SELECT acldefault('z', 10::oid)")
            .fails("XX000")
            .with_error_field('M', "unrecognized object type abbreviation: z"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2586.
#[test]
fn should_answer_the_statements_that_dbt_sends() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE raw (id INT PRIMARY KEY, a INT)",
        "CREATE VIEW vw AS SELECT id FROM raw",
    ]);
    let script = [
        sql("SELECT tablename FROM pg_tables WHERE schemaname ILIKE 'public'").returns(&["raw"]),
        sql("ALTER TABLE vw RENAME TO vw2").completes("ALTER TABLE"),
        sql("ALTER VIEW vw2 RENAME TO vw3").completes("ALTER VIEW"),
        sql("SELECT count(*) > 0 FROM pg_rewrite").returns(&["t"]),
        sql(
            "SELECT a.attname FROM pg_index ix JOIN pg_attribute a ON a.attrelid = ix.indrelid \
             AND a.attnum = ANY (ix.indkey) WHERE ix.indrelid = 'raw'::regclass",
        )
        .returns(&["id"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2586.
#[test]
fn should_expose_the_rewrite_dependencies_that_dbt_uses_to_invalidate_its_view_cache() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE raw (id INT PRIMARY KEY, a INT)",
        "CREATE TABLE extra (value INT)",
        "CREATE VIEW vw AS SELECT id FROM raw",
        "CREATE VIEW via_cte AS WITH extra AS (SELECT id FROM raw) SELECT id FROM extra",
    ]);
    let dependencies = "\
        SELECT DISTINCT dependent.relname, referenced.relname
        FROM pg_class dependent
        JOIN pg_depend owner ON owner.refobjid = dependent.oid
            AND owner.classid = 'pg_rewrite'::regclass
            AND owner.refclassid = 'pg_class'::regclass AND owner.deptype = 'i'
        JOIN pg_rewrite rule ON rule.oid = owner.objid AND rule.ev_class = dependent.oid
        JOIN pg_depend reference ON reference.objid = owner.objid
            AND reference.classid = 'pg_rewrite'::regclass
            AND reference.refclassid = 'pg_class'::regclass AND reference.deptype = 'n'
        JOIN pg_class referenced ON referenced.oid = reference.refobjid
        WHERE dependent.relname IN ('vw', 'renamed_view', 'via_cte')
        ORDER BY dependent.relname, referenced.relname";
    let script = [
        sql(dependencies).returns(&["via_cte|raw", "vw|raw"]),
        sql("ALTER VIEW vw RENAME TO renamed_view").completes("ALTER VIEW"),
        sql("ALTER TABLE raw RENAME TO raw_backup").completes("ALTER TABLE"),
        sql("CREATE TABLE raw (id INT PRIMARY KEY, a INT)").completes("CREATE TABLE"),
        sql(dependencies).returns(&["renamed_view|raw_backup", "via_cte|raw_backup"]),
        sql("DROP TABLE raw_backup CASCADE").completes("DROP TABLE"),
        sql(dependencies).returns_nothing(),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2586.
#[test]
fn should_resolve_view_dependencies_in_the_stored_search_path() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA intended",
        "CREATE SCHEMA other",
        "CREATE TABLE intended.source (id INT)",
        "CREATE TABLE other.source (id INT)",
        "SET search_path TO intended, public",
        "CREATE VIEW intended.scoped_view AS SELECT id FROM source",
    ]);
    let script = [
        sql("SET search_path TO other, public").completes("SET"),
        sql("SELECT d.refobjid = 'intended.source'::regclass, \
                    d.refobjid = 'other.source'::regclass \
             FROM pg_rewrite r JOIN pg_depend d ON d.objid = r.oid \
             WHERE r.ev_class = 'intended.scoped_view'::regclass \
               AND d.classid = 'pg_rewrite'::regclass \
               AND d.refclassid = 'pg_class'::regclass AND d.deptype = 'n'")
        .returns(&["t|f"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2586.
#[test]
fn should_expose_view_dependencies_in_an_unstarted_embedded_catalog() {
    // Arrange
    let fixture = sql_fixture(
        "issue-2586-unstarted-view-dependencies",
        &[
            "CREATE TABLE source (id INT PRIMARY KEY)",
            "CREATE VIEW current_source AS SELECT id FROM source",
            "INSERT INTO source VALUES (7)",
        ],
    );

    // Act
    let view_rows = fixture.rows("SELECT id FROM current_source");
    let dependencies = fixture.rows(
        "SELECT referenced.relname
         FROM pg_rewrite rule
         JOIN pg_class owner ON rule.ev_class = owner.oid
         JOIN pg_depend edge ON rule.oid = edge.objid
         JOIN pg_class referenced ON edge.refobjid = referenced.oid
         WHERE owner.relname = 'current_source'
           AND edge.classid = 'pg_rewrite'::regclass
           AND edge.refclassid = 'pg_class'::regclass AND edge.deptype = 'n'",
    );

    // Assert
    assert_eq!(view_rows, vec![vec![Value::Int64(7)]]);
    assert_eq!(dependencies, vec![vec![Value::String("source".to_owned())]]);
}

/// Refs #2586.
#[test]
fn should_discover_qualified_table_columns_with_the_grafana_editor_expression() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA analytics",
        "CREATE TABLE analytics.raw (id INT PRIMARY KEY, a TEXT)",
    ]);
    let script = [sql(
        "SELECT quote_ident(column_name), data_type FROM information_schema.columns
           WHERE CASE WHEN array_length(parse_ident('analytics.raw'), 1) = 2
             THEN quote_ident(table_schema) = (parse_ident('analytics.raw'))[1]
              AND quote_ident(table_name) = (parse_ident('analytics.raw'))[2]
             ELSE quote_ident(table_name) = 'analytics.raw' END
           ORDER BY ordinal_position",
    )
    .returns(&["id|integer", "a|text"])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2586.
#[test]
fn should_report_any_column_privilege_from_scoped_table_grants() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE raw (id INT PRIMARY KEY, a INT)",
        "CREATE ROLE probe_reader",
    ]);
    let script = [
        sql("SELECT pg_catalog.has_any_column_privilege('raw'::regclass, 'SELECT')")
            .returns(&["t"]),
        sql(
            r#"SELECT pg_catalog.has_any_column_privilege(current_user, '"public"."raw"', 'UPDATE'),
                      pg_catalog.has_any_column_privilege(current_user, '"public"."raw"', 'SELECT'),
                      pg_catalog.has_any_column_privilege(current_user, '"public"."raw"', 'INSERT')"#,
        )
        .returns(&["t|t|t"]),
        sql("SELECT has_any_column_privilege('probe_reader', 'raw', 'SELECT')").returns(&["f"]),
        sql("GRANT SELECT ON raw TO probe_reader").completes("GRANT"),
        sql(
            "SELECT has_any_column_privilege('probe_reader', 'raw', 'INSERT, SELECT'), \
             has_any_column_privilege('probe_reader', 'raw'::regclass, 'UPDATE'), \
             has_any_column_privilege(oid, 'raw'::regclass, 'SELECT') \
             FROM pg_roles WHERE rolname = 'probe_reader'",
        )
        .returns(&["t|f|t"]),
        sql("SELECT has_any_column_privilege(0::oid, 'SELECT')").returns(&["NULL"]),
        sql("SELECT has_any_column_privilege(0::oid, 'raw', 'SELECT')").returns(&["f"]),
        sql("SELECT has_any_column_privilege('raw', 'DELETE')").fails("22023"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2586.
#[test]
fn should_check_named_objects_before_privilege_text_in_any_column_privilege() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE source (a INT)"]);
    let script = [
        sql("SELECT has_any_column_privilege('missing_role', 'source', 'INVALID')").fails("42704"),
        sql("SELECT has_any_column_privilege(current_user, 'missing_relation', 'INVALID')")
            .fails("42P01"),
        sql("SELECT has_any_column_privilege(0::oid, 'INVALID')").fails("22023"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2586.
#[test]
fn should_check_schema_usage_for_named_column_privilege_probes() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE SCHEMA private_scan",
        "CREATE TABLE private_scan.fixture (a INT)",
    ]);
    database.add_login("privacy_probe");
    let reader = |text| on("reader", text).logged_in_as("privacy_probe");
    let implicit_role = "SELECT has_any_column_privilege('private_scan.fixture', 'SELECT')";
    let explicit_role =
        "SELECT has_any_column_privilege('privacy_probe', 'private_scan.fixture', 'SELECT')";
    let script = [
        sql("GRANT SELECT ON private_scan.fixture TO privacy_probe").completes("GRANT"),
        reader(implicit_role).fails("42501"),
        reader(explicit_role).fails("42501"),
        reader(
            "SELECT has_any_column_privilege(c.oid, 'SELECT'),
                    has_any_column_privilege('privacy_probe', c.oid, 'SELECT')
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = 'private_scan' AND c.relname = 'fixture'",
        )
        .returns(&["t|t"]),
        sql("GRANT USAGE ON SCHEMA private_scan TO privacy_probe").completes("GRANT"),
        reader(implicit_role).returns(&["t"]),
        reader(explicit_role).returns(&["t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2586.
#[test]
fn should_report_column_select_only_for_exposed_system_catalogs() {
    // Arrange
    let mut database = Database::with(&["CREATE ROLE probe_reader"]);
    let script = [sql(
        "SELECT has_any_column_privilege('probe_reader', 'pg_catalog.pg_roles', 'SELECT'),
                has_any_column_privilege('probe_reader', 'pg_catalog.pg_roles', 'UPDATE'),
                has_any_column_privilege('probe_reader', 1260::oid, 'SELECT'),
                has_any_column_privilege('probe_reader', 'pg_catalog.pg_authid', 'SELECT')",
    )
    .returns(&["t|f|f|f"])];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2586.
#[test]
fn should_answer_the_statements_that_dashboards_as_well_as_monitors_send() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE raw (id INT PRIMARY KEY, a INT)"]);
    let script = [
        sql("SELECT count(*) FROM pg_stat_user_tables WHERE relname = 'raw'").returns(&["1"]),
        sql("SELECT s[i] FROM generate_series(1, 2) AS i, string_to_array('a,b', ',') s")
            .returns(&["a", "b"]),
        sql("SELECT datname FROM pg_database WHERE NOT datistemplate AND datname = current_database()")
            .returns(&["postgres"]),
        sql("SELECT column_name FROM information_schema.columns WHERE table_catalog = 'postgres' \
             AND table_name = 'raw' ORDER BY ordinal_position")
            .returns(&["id", "a"]),
        // Sizes and statistics may be documented placeholders.
        sql("SELECT pg_database_size('postgres'), pg_relation_size('raw'), \
             pg_total_relation_size('raw')")
            .succeeds(),
        sql("SELECT count(*) FROM pg_locks").succeeds(),
        sql("SELECT count(*) FROM pg_stat_database").succeeds(),
        sql("GRANT SELECT ON raw TO PUBLIC").completes("GRANT"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

const TWO_TABLES: [&str; 5] = [
    "CREATE TABLE p (id INT PRIMARY KEY, n TEXT UNIQUE)",
    "CREATE TABLE c (a INT, b INT REFERENCES p (id) ON DELETE CASCADE ON UPDATE SET NULL, \
     CONSTRAINT ab CHECK (a > b))",
    "CREATE INDEX c_i ON c (b, a DESC)",
    "CREATE TABLE own (indkey TEXT, indclass INT[])",
    "INSERT INTO own VALUES ('1 2', '{4,5}')",
];

/// Refs #2474.
#[test]
fn should_read_the_key_columns_of_an_index_as_an_array() {
    // Arrange
    let mut database = Database::with(&TWO_TABLES);
    let index = "FROM pg_index WHERE indexrelid = 'c_i'::regclass";
    let script = [
        sql(&format!("SELECT indkey, indclass, indoption {index}")).returns(&["2 1|1978 1978|0 3"]),
        sql(&format!(
            "SELECT array_length(indkey, 1), array_lower(indkey, 1), indkey[0], indkey[1] {index}"
        ))
        .returns(&["2|0|2|1"]),
        sql(&format!("SELECT unnest(indkey) {index}")).returns(&["2", "1"]),
        sql(&format!("SELECT generate_subscripts(indkey, 1) {index}")).returns(&["0", "1"]),
        sql(&format!(
            "SELECT (information_schema._pg_expandarray(indkey)).n, \
             (information_schema._pg_expandarray(indkey)).x {index}"
        ))
        .returns(&["1|2", "2|1"]),
        sql("SELECT k.i, a.attname FROM pg_index ix, unnest(ix.indkey) \
             WITH ORDINALITY AS k(attnum, i), pg_attribute a \
             WHERE ix.indexrelid = 'c_i'::regclass AND a.attrelid = ix.indrelid \
             AND a.attnum = k.attnum ORDER BY 1")
        .returns(&["1|b", "2|a"]),
        // A table can have columns with these names.
        sql("SELECT indkey, indclass[1], 5 = ANY (indclass) FROM own").returns(&["1 2|4|t"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2473.
#[test]
fn should_describe_foreign_keys_as_well_as_the_columns_of_constraints() {
    // Arrange
    let mut database = Database::with(&TWO_TABLES);
    let script = [
        sql(
            "SELECT conname, confupdtype, confdeltype, confmatchtype FROM pg_constraint \
             WHERE conrelid = 'c'::regclass ORDER BY conname",
        )
        .returns(&["ab| | | ", "c_b_fkey|n|c|s"]),
        sql("SELECT table_name, column_name, constraint_name \
             FROM information_schema.constraint_column_usage \
             WHERE table_name IN ('p', 'c') AND constraint_name NOT LIKE '%not_null' \
             ORDER BY constraint_name, column_name")
        .returns(&[
            "c|a|ab",
            "c|b|ab",
            "p|id|c_b_fkey",
            "p|n|p_n_key",
            "p|id|p_pkey",
        ]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2473.
#[test]
fn should_tell_which_views_have_updatable_columns() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE p (id INT PRIMARY KEY, n TEXT)",
        "CREATE VIEW plain AS SELECT id, upper(n) AS u FROM p",
        "CREATE VIEW nested AS SELECT * FROM plain WHERE id > 1",
        "CREATE VIEW counted AS SELECT count(*) AS c FROM p",
        "CREATE VIEW apart AS SELECT DISTINCT id FROM p",
        "CREATE VIEW joined AS SELECT p.id FROM p JOIN p AS q ON q.id = p.id",
        "CREATE MATERIALIZED VIEW kept AS SELECT id FROM p",
        "CREATE VIEW of_kept AS SELECT id FROM kept",
    ]);
    let script = [
        sql(
            "SELECT table_name, is_updatable FROM information_schema.views \
             WHERE table_schema = 'public' ORDER BY 1",
        )
        .returns(&[
            "apart|NO",
            "counted|NO",
            "joined|NO",
            "nested|YES",
            "of_kept|NO",
            "plain|YES",
        ]),
        sql(
            "SELECT table_name, column_name, is_updatable FROM information_schema.columns \
             WHERE table_name IN ('plain', 'nested') ORDER BY 1, 2",
        )
        .returns(&["nested|id|YES", "nested|u|NO", "plain|id|YES", "plain|u|NO"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2474.
#[test]
fn should_measure_a_table_apart_from_its_indexes() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE m (id INT PRIMARY KEY, n TEXT)",
        "CREATE INDEX m_n ON m (n)",
        "INSERT INTO m SELECT i, 'row ' || i FROM generate_series(1, 20) AS i",
        "CREATE VIEW mv AS SELECT id FROM m",
    ]);
    let script = [
        sql(
            "SELECT pg_relation_size('m') > 0, pg_indexes_size('m') > 0, \
             pg_relation_size('m_n') > 0, pg_relation_size('mv')",
        )
        .returns(&["t|t|t|0"]),
        sql(
            "SELECT pg_total_relation_size('m') = pg_table_size('m') + pg_indexes_size('m'), \
             pg_relation_size('m', 'fsm'), pg_relation_size(4000000000::oid)",
        )
        .returns(&["t|0|NULL"]),
        sql("SELECT pg_relation_size('m', 'other')").fails("22023"),
        sql("SELECT pg_relation_size('missing')").fails("42P01"),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2473.
#[test]
fn should_list_the_columns_of_an_index() {
    // Arrange
    let mut database = Database::with(&[
        "CREATE TABLE kk (id INT PRIMARY KEY, b TEXT, c NUMERIC(5, 2), v VARCHAR(9))",
        "CREATE INDEX kb ON kk (b, v, lower(b), (id + 1), lower(v)) INCLUDE (c)",
    ]);
    let script = [
        sql(
            "SELECT attnum, attname, format_type(atttypid, atttypmod), attnotnull, \
             pg_get_indexdef(attrelid, attnum, true) \
             FROM pg_attribute WHERE attrelid = 'kb'::regclass ORDER BY attnum",
        )
        .returns(&[
            "1|b|text|f|b",
            "2|v|character varying(9)|f|v",
            "3|lower|text|f|lower(b)",
            "4|expr|integer|f|(id + 1)",
            "5|lower1|text|f|lower(v)",
            "6|c|numeric(5,2)|f|c",
        ]),
        sql("SELECT attname FROM pg_attribute WHERE attrelid = 'kk_pkey'::regclass")
            .returns(&["id"]),
        sql("SELECT pg_tablespace_location(1663)").returns(&[""]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2586. dbt sends its own `BEGIN` after the one of its driver.
#[test]
fn should_keep_the_transaction_when_begin_is_repeated() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE r (id INT)"]);
    let script = [
        sql("BEGIN").completes("BEGIN"),
        sql("INSERT INTO r VALUES (1)").completes("INSERT 0 1"),
        sql("BEGIN")
            .notifies("WARNING 25001: there is already a transaction in progress")
            .completes("BEGIN"),
        sql("BEGIN ISOLATION LEVEL REPEATABLE READ").fails("25001"),
        sql("BEGIN").fails("25P02"),
        sql("ROLLBACK").completes("ROLLBACK"),
        sql("SELECT count(*) FROM r").returns(&["0"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2474. The key queries of pgJDBC join up to ten relations by commas, in an
/// order that multiplies them.
#[test]
fn should_answer_the_key_queries_of_pgjdbc() {
    // Arrange
    let mut database = Database::with(&TWO_TABLES);
    let script = [
        sql(
            "SELECT pkc.relname, pka.attname, fkc.relname, fka.attname, pos.n, con.conname, \
             pkic.relname \
             FROM pg_catalog.pg_namespace pkn, pg_catalog.pg_class pkc, \
             pg_catalog.pg_attribute pka, pg_catalog.pg_namespace fkn, pg_catalog.pg_class fkc, \
             pg_catalog.pg_attribute fka, pg_catalog.pg_constraint con, \
             pg_catalog.generate_series(1, 32) pos(n), pg_catalog.pg_class pkic \
             WHERE pkn.oid = pkc.relnamespace AND pkc.oid = pka.attrelid \
             AND pka.attnum = con.confkey[pos.n] AND con.confrelid = pkc.oid \
             AND fkn.oid = fkc.relnamespace AND fkc.oid = fka.attrelid \
             AND fka.attnum = con.conkey[pos.n] AND con.conrelid = fkc.oid \
             AND con.contype = 'f' AND (pkic.relkind = 'i' OR pkic.relkind = 'I') \
             AND pkic.oid = con.conindid AND fkn.nspname = 'public' AND fkc.relname = 'c' \
             ORDER BY pkn.nspname, pkc.relname, con.conname, pos.n",
        )
        .returns(&["p|id|c|b|1|c_b_fkey|p_pkey"]),
        sql(
            "SELECT tmp.o[tmp.n - 1] & 1::smallint, tmp.n FROM (SELECT i.indoption AS o, \
             (information_schema._pg_expandarray(i.indkey)).n AS n FROM pg_index i \
             WHERE i.indexrelid = 'c_i'::regclass) tmp ORDER BY 2",
        )
        .returns(&["0|1", "1|2"]),
        sql("SELECT array_upper(current_schemas(false), 1), (current_schemas(false))[1]")
            .returns(&["1|public"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2473.
#[test]
fn should_answer_the_metadata_queries_of_npgsql() {
    // Arrange
    let mut database = Database::with(&TWO_TABLES);
    let script = [
        sql(
            "SELECT attname, EXISTS (SELECT * FROM pg_index WHERE pg_index.indrelid = cls.oid \
             AND pg_index.indisprimary AND attnum = ANY (indkey)), \
             EXISTS (SELECT * FROM pg_index WHERE pg_index.indrelid = cls.oid \
             AND pg_index.indisunique AND pg_index.indnkeyatts = 1 \
             AND attnum = pg_index.indkey[0]) \
             FROM pg_attribute AS attr JOIN pg_class AS cls ON cls.oid = attr.attrelid \
             WHERE relname = 'p' AND attnum > 0 ORDER BY attnum",
        )
        .returns(&["id|t|t", "n|f|t"]),
        sql(
            "SELECT u.usename, u.usesuper, d.datname FROM pg_database d \
             JOIN pg_user u ON d.datdba = u.usesysid WHERE d.datname = current_database()",
        )
        .returns(&["root|t|postgres"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}

/// Refs #2546.
#[test]
fn should_read_a_name_byte_with_pg_dump_subscript_semantics() {
    // Arrange
    let mut db = Database::with(&[]);
    let script = [
        sql("SELECT typname[0] AS first_byte FROM pg_catalog.pg_type WHERE oid = 23")
            .types(&[18])
            .returns(&["i"]),
        sql("SELECT ('áb'::name)[0], ('áb'::name)[1], ('áb'::name)[2], ('áb'::name)[-1], ('áb'::name)[3]")
            .returns(&[r"\303|\241|b|NULL|NULL"]),
        sql("SELECT ('abc'::name)[0:1]").fails("0A000"),
    ];

    // Act
    let differences = db.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
