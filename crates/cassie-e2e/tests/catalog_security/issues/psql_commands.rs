//! Open issues about the queries behind the commands of psql 18, taken from
//! `psql -E`: each command answers and lists what the database holds.

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

const LIST_DATABASES: &str = r#"SELECT d.datname as "Name", pg_catalog.pg_get_userbyid(d.datdba) as "Owner", pg_catalog.pg_encoding_to_char(d.encoding) as "Encoding", CASE d.datlocprovider WHEN 'b' THEN 'builtin' WHEN 'c' THEN 'libc' WHEN 'i' THEN 'icu' END AS "Locale Provider", d.datcollate as "Collate", d.datctype as "Ctype", d.datlocale as "Locale", d.daticurules as "ICU Rules", CASE WHEN pg_catalog.array_length(d.datacl, 1) = 0 THEN '(none)' ELSE pg_catalog.array_to_string(d.datacl, E'\n') END AS "Access privileges", CASE WHEN pg_catalog.has_database_privilege(d.datname, 'CONNECT') OR pg_catalog.pg_has_role('pg_read_all_stats', 'USAGE') THEN pg_catalog.pg_size_pretty(pg_catalog.pg_database_size(d.datname)) ELSE 'No Access' END as "Size", t.spcname as "Tablespace", pg_catalog.shobj_description(d.oid, 'pg_database') as "Description" FROM pg_catalog.pg_database d JOIN pg_catalog.pg_tablespace t on d.dattablespace = t.oid ORDER BY 1"#;

const LIST_TABLESPACES: &str = r#"SELECT spcname AS "Name", pg_catalog.pg_get_userbyid(spcowner) AS "Owner", pg_catalog.pg_tablespace_location(oid) AS "Location" FROM pg_catalog.pg_tablespace ORDER BY 1"#;

const LIST_TYPES: &str = r#"SELECT n.nspname as "Schema", pg_catalog.format_type(t.oid, NULL) AS "Name", t.typname AS "Internal name", CASE WHEN t.typrelid != 0 THEN CAST('tuple' AS pg_catalog.text) WHEN t.typlen < 0 THEN CAST('var' AS pg_catalog.text) ELSE CAST(t.typlen AS pg_catalog.text) END AS "Size", pg_catalog.array_to_string(ARRAY(SELECT e.enumlabel FROM pg_catalog.pg_enum e WHERE e.enumtypid = t.oid ORDER BY e.enumsortorder), E'\n') AS "Elements", pg_catalog.pg_get_userbyid(t.typowner) AS "Owner", CASE WHEN pg_catalog.array_length(t.typacl, 1) = 0 THEN '(none)' ELSE pg_catalog.array_to_string(t.typacl, E'\n') END AS "Access privileges", pg_catalog.obj_description(t.oid, 'pg_type') as "Description" FROM pg_catalog.pg_type t LEFT JOIN pg_catalog.pg_namespace n ON n.oid = t.typnamespace WHERE (t.typrelid = 0 OR (SELECT c.relkind = 'c' FROM pg_catalog.pg_class c WHERE c.oid = t.typrelid)) AND NOT EXISTS(SELECT 1 FROM pg_catalog.pg_type el WHERE el.oid = t.typelem AND el.typarray = t.oid) AND n.nspname <> 'pg_catalog' AND n.nspname <> 'information_schema' AND pg_catalog.pg_type_is_visible(t.oid) ORDER BY 1, 2"#;

const LIST_DOMAINS: &str = r#"SELECT n.nspname as "Schema", t.typname as "Name", pg_catalog.format_type(t.typbasetype, t.typtypmod) as "Type", (SELECT c.collname FROM pg_catalog.pg_collation c, pg_catalog.pg_type bt WHERE c.oid = t.typcollation AND bt.oid = t.typbasetype AND t.typcollation <> bt.typcollation) as "Collation", CASE WHEN t.typnotnull THEN 'not null' END as "Nullable", t.typdefault as "Default", pg_catalog.array_to_string(ARRAY(SELECT pg_catalog.pg_get_constraintdef(r.oid, true) FROM pg_catalog.pg_constraint r WHERE t.oid = r.contypid AND r.contype = 'c' ORDER BY r.conname), ' ') as "Check", CASE WHEN pg_catalog.array_length(t.typacl, 1) = 0 THEN '(none)' ELSE pg_catalog.array_to_string(t.typacl, E'\n') END AS "Access privileges", d.description as "Description" FROM pg_catalog.pg_type t LEFT JOIN pg_catalog.pg_namespace n ON n.oid = t.typnamespace LEFT JOIN pg_catalog.pg_description d ON d.classoid = t.tableoid AND d.objoid = t.oid AND d.objsubid = 0 WHERE t.typtype = 'd' AND n.nspname <> 'pg_catalog' AND n.nspname <> 'information_schema' AND pg_catalog.pg_type_is_visible(t.oid) ORDER BY 1, 2"#;

const LIST_FUNCTIONS: &str = r#"SELECT n.nspname as "Schema", p.proname as "Name", pg_catalog.pg_get_function_result(p.oid) as "Result data type", pg_catalog.pg_get_function_arguments(p.oid) as "Argument data types", CASE p.prokind WHEN 'a' THEN 'agg' WHEN 'w' THEN 'window' WHEN 'p' THEN 'proc' ELSE 'func' END as "Type", CASE WHEN p.provolatile = 'i' THEN 'immutable' WHEN p.provolatile = 's' THEN 'stable' WHEN p.provolatile = 'v' THEN 'volatile' END as "Volatility", CASE WHEN p.proparallel = 'r' THEN 'restricted' WHEN p.proparallel = 's' THEN 'safe' WHEN p.proparallel = 'u' THEN 'unsafe' END as "Parallel", pg_catalog.pg_get_userbyid(p.proowner) as "Owner", CASE WHEN prosecdef THEN 'definer' ELSE 'invoker' END AS "Security", CASE WHEN p.proleakproof THEN 'yes' ELSE 'no' END as "Leakproof?", CASE WHEN pg_catalog.array_length(p.proacl, 1) = 0 THEN '(none)' ELSE pg_catalog.array_to_string(p.proacl, E'\n') END AS "Access privileges", l.lanname as "Language", CASE WHEN l.lanname IN ('internal', 'c') THEN p.prosrc END as "Internal name", pg_catalog.obj_description(p.oid, 'pg_proc') as "Description" FROM pg_catalog.pg_proc p LEFT JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace LEFT JOIN pg_catalog.pg_language l ON l.oid = p.prolang WHERE pg_catalog.pg_function_is_visible(p.oid) AND n.nspname <> 'pg_catalog' AND n.nspname <> 'information_schema' ORDER BY 1, 2, 4"#;

const LIST_ROLES: &str = r"SELECT r.rolname, r.rolsuper, r.rolinherit, r.rolcreaterole, r.rolcreatedb, r.rolcanlogin, r.rolconnlimit, r.rolvaliduntil, pg_catalog.shobj_description(r.oid, 'pg_authid') AS description, r.rolreplication, r.rolbypassrls FROM pg_catalog.pg_roles r WHERE r.rolname !~ '^pg_' ORDER BY 1";

/// Runs `query` as `root` and returns the text values of one column.
fn listed(fixture: &SqlFixture, query: &str, column: usize) -> Vec<String> {
    let result = fixture
        .execute_as_root(query)
        .unwrap_or_else(|error| panic!("{query}: {error}"));
    result
        .rows()
        .iter()
        .filter_map(|row| match &row[column] {
            Value::String(text) => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn has(listed: &[String], name: &str) -> bool {
    listed.iter().any(|found| found == name)
}

/// Refs #2352.
#[test]
fn should_list_databases_as_well_as_tablespaces_as_psql_asks() {
    // Arrange
    let fixture = sql_fixture("psql-databases", &[]);
    // As in a server, this registers the default database.
    fixture.cassie.startup().expect("startup");

    // Act
    let databases = listed(&fixture, LIST_DATABASES, 0);
    let tablespaces = listed(&fixture, LIST_TABLESPACES, 0);

    // Assert
    assert!(has(&databases, "postgres"), "{databases:?}");
    assert_eq!(tablespaces, ["pg_default", "pg_global"]);
}

/// Refs #2419.
#[test]
fn should_list_types_as_well_as_domains_as_psql_asks() {
    // Arrange
    let fixture = sql_fixture(
        "psql-types",
        &[
            "CREATE TYPE mood AS ENUM ('a', 'b')",
            "CREATE DOMAIN posint AS INT CHECK (VALUE > 0)",
        ],
    );

    // Act
    let types = listed(&fixture, LIST_TYPES, 1);
    let domains = listed(&fixture, LIST_DOMAINS, 1);

    // Assert
    assert!(has(&types, "mood"), "{types:?}");
    assert!(has(&domains, "posint"), "{domains:?}");
}

/// Refs #2419.
#[test]
fn should_list_functions_as_well_as_roles_as_psql_asks() {
    // Arrange
    let fixture = sql_fixture(
        "psql-functions",
        &["CREATE FUNCTION inc(x INT) RETURNS INT AS 'x + 1'"],
    );
    fixture
        .execute_as_root("CREATE ROLE psql_reader")
        .expect("create role");

    // Act
    let functions = listed(&fixture, LIST_FUNCTIONS, 1);
    let roles = listed(&fixture, LIST_ROLES, 0);

    // Assert
    assert!(has(&functions, "inc"), "{functions:?}");
    assert!(has(&roles, "psql_reader"), "{roles:?}");
}

/// Refs #2353. The indexes that `\d cn` lists.
#[test]
fn should_list_every_unique_constraint_of_a_table_as_psql_asks() {
    // Arrange
    let fixture = sql_fixture(
        "psql-describe-constraints",
        &[
            r#"CREATE TABLE cn ("User Name" TEXT, a INT, b INT, UNIQUE ("User Name"), PRIMARY KEY (a, b), UNIQUE (a))"#,
        ],
    );
    let query = "SELECT c2.relname, i.indisprimary, i.indisunique, i.indisclustered, i.indisvalid, pg_catalog.pg_get_indexdef(i.indexrelid, 0, true), pg_catalog.pg_get_constraintdef(con.oid, true), contype, condeferrable, condeferred, i.indisreplident, c2.reltablespace, con.conperiod FROM pg_catalog.pg_class c, pg_catalog.pg_class c2, pg_catalog.pg_index i LEFT JOIN pg_catalog.pg_constraint con ON (conrelid = i.indrelid AND conindid = i.indexrelid AND contype IN ('p','u','x')) WHERE c.oid = 'cn'::regclass AND c.oid = i.indrelid AND i.indexrelid = c2.oid ORDER BY i.indisprimary DESC, c2.relname";

    // Act
    let mut indexes = listed(&fixture, query, 0);
    indexes.sort();

    // Assert
    assert_eq!(indexes, ["cn_User Name_key", "cn_a_key", "cn_pkey"]);
}

/// Refs #2469. The Type column of `\d p`.
#[test]
fn should_name_the_column_types_of_a_table_as_psql_asks() {
    // Arrange
    let fixture = sql_fixture(
        "psql-describe-types",
        &["CREATE TABLE p (id INT PRIMARY KEY, price NUMERIC(10,2), created TIMESTAMPTZ, tags TEXT[])"],
    );
    let query = "SELECT a.attname, pg_catalog.format_type(a.atttypid, a.atttypmod) FROM pg_catalog.pg_attribute a WHERE a.attrelid = 'p'::regclass AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum";

    // Act
    let types = listed(&fixture, query, 1);

    // Assert
    assert_eq!(
        types,
        [
            "integer",
            "numeric(10,2)",
            "timestamp with time zone",
            "text[]"
        ]
    );
}

/// Refs #2473. The queries of `\d kk_pkey`.
#[test]
fn should_describe_an_index_as_psql_asks() {
    // Arrange
    let fixture = sql_fixture(
        "psql-describe-index",
        &["CREATE TABLE kk (id INT CONSTRAINT kk_pkey PRIMARY KEY)"],
    );
    let columns = "SELECT a.attname, pg_catalog.format_type(a.atttypid, a.atttypmod), CASE WHEN a.attnum <= (SELECT i.indnkeyatts FROM pg_catalog.pg_index i WHERE i.indexrelid = 'kk_pkey'::regclass) THEN 'yes' ELSE 'no' END AS is_key, pg_catalog.pg_get_indexdef(a.attrelid, a.attnum, TRUE) AS indexdef FROM pg_catalog.pg_attribute a WHERE a.attrelid = 'kk_pkey'::regclass AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum";
    let index = "SELECT c2.relname, i.indisunique, i.indisprimary, i.indisclustered, i.indisvalid, (NOT i.indimmediate) AND EXISTS (SELECT 1 FROM pg_catalog.pg_constraint WHERE conrelid = i.indrelid AND conindid = i.indexrelid AND contype IN ('p','u','x') AND condeferrable) AS condeferrable, i.indisreplident, i.indnullsnotdistinct, a.amname, pg_catalog.pg_get_expr(i.indpred, i.indrelid, true) FROM pg_catalog.pg_index i, pg_catalog.pg_class c, pg_catalog.pg_class c2, pg_catalog.pg_am a WHERE i.indexrelid = c.oid AND c.oid = 'kk_pkey'::regclass AND c.relam = a.oid AND i.indrelid = c2.oid";

    // Act
    let named = listed(&fixture, columns, 0);
    let tables = listed(&fixture, index, 0);

    // Assert
    assert_eq!(named, ["id"]);
    assert_eq!(tables, ["kk"]);
}
