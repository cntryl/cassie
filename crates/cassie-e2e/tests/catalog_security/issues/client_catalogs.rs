//! Open issues about the catalog queries of clients and tools: each test shows
//! the right answers.

use crate::support_sql_script::{sql, Database};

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
             WHERE table_name = 'kk'",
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
