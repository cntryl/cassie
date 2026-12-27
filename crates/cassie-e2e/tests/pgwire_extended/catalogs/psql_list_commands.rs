//! The list commands of psql 18 (#2135). The statements are the ones that
//! `psql -E` prints for a server that reports version 16, as Cassie does. The
//! expected rows follow PostgreSQL 18.6 on the same objects, with `root` as the
//! owner and without the objects that only PostgreSQL has.

use crate::support_wire_sessions::{with_wire_fixture, Rows};

const SETUP: &[&str] = &[
    "CREATE TABLE items (id INT PRIMARY KEY, name TEXT NOT NULL, qty INT DEFAULT 7 CHECK (qty >= 0))",
    "CREATE VIEW item_names AS SELECT name FROM items",
    "CREATE DOMAIN positive AS INT DEFAULT 1 CHECK (VALUE > 0)",
    "CREATE FUNCTION double_it(n INT) RETURNS INT AS 'n * 2'",
    "CREATE EXTENSION vector",
    "GRANT SELECT ON TABLE items TO catalog_reader",
];

const LIST_FUNCTIONS: &str = r#"SELECT n.nspname as "Schema",
  p.proname as "Name",
  pg_catalog.pg_get_function_result(p.oid) as "Result data type",
  pg_catalog.pg_get_function_arguments(p.oid) as "Argument data types",
 CASE p.prokind
  WHEN 'a' THEN 'agg'
  WHEN 'w' THEN 'window'
  WHEN 'p' THEN 'proc'
  ELSE 'func'
 END as "Type"
FROM pg_catalog.pg_proc p
     LEFT JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
WHERE pg_catalog.pg_function_is_visible(p.oid)
      AND n.nspname <> 'pg_catalog'
      AND n.nspname <> 'information_schema'
ORDER BY 1, 2, 4"#;

const LIST_ROLES: &str = r"SELECT r.rolname, r.rolsuper, r.rolinherit,
  r.rolcreaterole, r.rolcreatedb, r.rolcanlogin,
  r.rolconnlimit, r.rolvaliduntil
, r.rolreplication
, r.rolbypassrls
FROM pg_catalog.pg_roles r
WHERE r.rolname !~ '^pg_'
ORDER BY 1";

const LIST_DATABASES: &str = r#"SELECT
  d.datname as "Name",
  pg_catalog.pg_get_userbyid(d.datdba) as "Owner",
  pg_catalog.pg_encoding_to_char(d.encoding) as "Encoding",
  CASE d.datlocprovider WHEN 'b' THEN 'builtin' WHEN 'c' THEN 'libc' WHEN 'i' THEN 'icu' END AS "Locale Provider",
  d.datcollate as "Collate",
  d.datctype as "Ctype",
  d.daticulocale as "Locale",
  d.daticurules as "ICU Rules",
  CASE WHEN pg_catalog.array_length(d.datacl, 1) = 0 THEN '(none)' ELSE pg_catalog.array_to_string(d.datacl, E'\n') END AS "Access privileges"
FROM pg_catalog.pg_database d
ORDER BY 1"#;

const LIST_TABLES: &str = r#"SELECT n.nspname as "Schema",
  c.relname as "Name",
  CASE c.relkind WHEN 'r' THEN 'table' WHEN 'v' THEN 'view' WHEN 'm' THEN 'materialized view' WHEN 'i' THEN 'index' WHEN 'S' THEN 'sequence' WHEN 't' THEN 'TOAST table' WHEN 'f' THEN 'foreign table' WHEN 'p' THEN 'partitioned table' WHEN 'I' THEN 'partitioned index' END as "Type",
  pg_catalog.pg_get_userbyid(c.relowner) as "Owner",
  CASE c.relpersistence WHEN 'p' THEN 'permanent' WHEN 't' THEN 'temporary' WHEN 'u' THEN 'unlogged' END as "Persistence",
  am.amname as "Access method",
  pg_catalog.pg_size_pretty(pg_catalog.pg_table_size(c.oid)) as "Size",
  pg_catalog.obj_description(c.oid, 'pg_class') as "Description"
FROM pg_catalog.pg_class c
     LEFT JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
     LEFT JOIN pg_catalog.pg_am am ON am.oid = c.relam
WHERE c.relkind IN ('r','p','')
      AND n.nspname <> 'pg_catalog'
      AND n.nspname !~ '^pg_toast'
      AND n.nspname <> 'information_schema'
  AND pg_catalog.pg_table_is_visible(c.oid)
ORDER BY 1,2"#;

const LIST_INDEXES: &str = r#"SELECT n.nspname as "Schema",
  c.relname as "Name",
  CASE c.relkind WHEN 'r' THEN 'table' WHEN 'v' THEN 'view' WHEN 'm' THEN 'materialized view' WHEN 'i' THEN 'index' WHEN 'S' THEN 'sequence' WHEN 't' THEN 'TOAST table' WHEN 'f' THEN 'foreign table' WHEN 'p' THEN 'partitioned table' WHEN 'I' THEN 'partitioned index' END as "Type",
  pg_catalog.pg_get_userbyid(c.relowner) as "Owner",
  c2.relname as "Table",
  CASE c.relpersistence WHEN 'p' THEN 'permanent' WHEN 't' THEN 'temporary' WHEN 'u' THEN 'unlogged' END as "Persistence",
  am.amname as "Access method",
  pg_catalog.pg_size_pretty(pg_catalog.pg_table_size(c.oid)) as "Size",
  pg_catalog.obj_description(c.oid, 'pg_class') as "Description"
FROM pg_catalog.pg_class c
     LEFT JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
     LEFT JOIN pg_catalog.pg_am am ON am.oid = c.relam
     LEFT JOIN pg_catalog.pg_index i ON i.indexrelid = c.oid
     LEFT JOIN pg_catalog.pg_class c2 ON i.indrelid = c2.oid
WHERE c.relkind IN ('i','I','')
      AND n.nspname <> 'pg_catalog'
      AND n.nspname !~ '^pg_toast'
      AND n.nspname <> 'information_schema'
  AND pg_catalog.pg_table_is_visible(c.oid)
ORDER BY 1,2"#;

const LIST_PRIVILEGES: &str = r#"SELECT n.nspname as "Schema",
  c.relname as "Name",
  CASE c.relkind WHEN 'r' THEN 'table' WHEN 'v' THEN 'view' WHEN 'm' THEN 'materialized view' WHEN 'S' THEN 'sequence' WHEN 'f' THEN 'foreign table' WHEN 'p' THEN 'partitioned table' END as "Type",
  CASE WHEN pg_catalog.array_length(c.relacl, 1) = 0 THEN '(none)' ELSE pg_catalog.array_to_string(c.relacl, E'\n') END AS "Access privileges",
  pg_catalog.array_to_string(ARRAY(
    SELECT attname || E':\n  ' || pg_catalog.array_to_string(attacl, E'\n  ')
    FROM pg_catalog.pg_attribute a
    WHERE attrelid = c.oid AND NOT attisdropped AND attacl IS NOT NULL
  ), E'\n') AS "Column privileges",
  pg_catalog.array_to_string(ARRAY(
    SELECT polname
    || CASE WHEN NOT polpermissive THEN
       E' (RESTRICTIVE)'
       ELSE '' END
    || CASE WHEN polcmd != '*' THEN
           E' (' || polcmd::pg_catalog.text || E'):'
       ELSE E':'
       END
    || CASE WHEN polqual IS NOT NULL THEN
           E'\n  (u): ' || pg_catalog.pg_get_expr(polqual, polrelid)
       ELSE E''
       END
    || CASE WHEN polwithcheck IS NOT NULL THEN
           E'\n  (c): ' || pg_catalog.pg_get_expr(polwithcheck, polrelid)
       ELSE E''
       END    || CASE WHEN polroles <> '{0}' THEN
           E'\n  to: ' || pg_catalog.array_to_string(
               ARRAY(
                   SELECT rolname
                   FROM pg_catalog.pg_roles
                   WHERE oid = ANY (polroles)
                   ORDER BY 1
               ), E', ')
       ELSE E''
       END
    FROM pg_catalog.pg_policy pol
    WHERE polrelid = c.oid), E'\n')
    AS "Policies"
FROM pg_catalog.pg_class c
     LEFT JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
WHERE c.relkind IN ('r','v','m','S','f','p')
      AND n.nspname <> 'pg_catalog'
      AND n.nspname <> 'information_schema'
  AND pg_catalog.pg_table_is_visible(c.oid)
ORDER BY 1, 2"#;

const LIST_TYPES: &str = r#"SELECT n.nspname as "Schema",
  pg_catalog.format_type(t.oid, NULL) AS "Name",
  pg_catalog.obj_description(t.oid, 'pg_type') as "Description"
FROM pg_catalog.pg_type t
     LEFT JOIN pg_catalog.pg_namespace n ON n.oid = t.typnamespace
WHERE (t.typrelid = 0 OR (SELECT c.relkind = 'c' FROM pg_catalog.pg_class c WHERE c.oid = t.typrelid))
  AND NOT EXISTS(SELECT 1 FROM pg_catalog.pg_type el WHERE el.oid = t.typelem AND el.typarray = t.oid)
      AND n.nspname <> 'pg_catalog'
      AND n.nspname <> 'information_schema'
  AND pg_catalog.pg_type_is_visible(t.oid)
ORDER BY 1, 2"#;

const LIST_EXTENSIONS: &str = r#"SELECT e.extname AS "Name", e.extversion AS "Version", ae.default_version AS "Default version",n.nspname AS "Schema", d.description AS "Description"
FROM pg_catalog.pg_extension e LEFT JOIN pg_catalog.pg_namespace n ON n.oid = e.extnamespace LEFT JOIN pg_catalog.pg_description d ON d.objoid = e.oid AND d.classoid = 'pg_catalog.pg_extension'::pg_catalog.regclass LEFT JOIN pg_catalog.pg_available_extensions() ae(name, default_version, comment) ON ae.name = e.extname
ORDER BY 1"#;

const LIST_DOMAINS: &str = r#"SELECT n.nspname as "Schema",
       t.typname as "Name",
       pg_catalog.format_type(t.typbasetype, t.typtypmod) as "Type",
       (SELECT c.collname FROM pg_catalog.pg_collation c, pg_catalog.pg_type bt
        WHERE c.oid = t.typcollation AND bt.oid = t.typbasetype AND t.typcollation <> bt.typcollation) as "Collation",
       CASE WHEN t.typnotnull THEN 'not null' END as "Nullable",
       t.typdefault as "Default",
       pg_catalog.array_to_string(ARRAY(
         SELECT pg_catalog.pg_get_constraintdef(r.oid, true) FROM pg_catalog.pg_constraint r WHERE t.oid = r.contypid AND r.contype = 'c' ORDER BY r.conname
       ), ' ') as "Check"
FROM pg_catalog.pg_type t
     LEFT JOIN pg_catalog.pg_namespace n ON n.oid = t.typnamespace
WHERE t.typtype = 'd'
      AND n.nspname <> 'pg_catalog'
      AND n.nspname <> 'information_schema'
  AND pg_catalog.pg_type_is_visible(t.oid)
ORDER BY 1, 2"#;

const LIST_CONVERSIONS: &str = r#"SELECT n.nspname AS "Schema",
       c.conname AS "Name",
       pg_catalog.pg_encoding_to_char(c.conforencoding) AS "Source",
       pg_catalog.pg_encoding_to_char(c.contoencoding) AS "Destination",
       CASE WHEN c.condefault THEN 'yes'
       ELSE 'no' END AS "Default?"
FROM pg_catalog.pg_conversion c
     JOIN pg_catalog.pg_namespace n ON n.oid = c.connamespace
WHERE true
  AND n.nspname <> 'pg_catalog'
  AND n.nspname <> 'information_schema'
  AND pg_catalog.pg_conversion_is_visible(c.oid)
ORDER BY 1, 2"#;

const TABLE_COLUMNS: &str = r"SELECT a.attname,
  pg_catalog.format_type(a.atttypid, a.atttypmod),
  (SELECT pg_catalog.pg_get_expr(d.adbin, d.adrelid, true)
   FROM pg_catalog.pg_attrdef d
   WHERE d.adrelid = a.attrelid AND d.adnum = a.attnum AND a.atthasdef),
  a.attnotnull,
  (SELECT c.collname FROM pg_catalog.pg_collation c, pg_catalog.pg_type t
   WHERE c.oid = a.attcollation AND t.oid = a.atttypid AND a.attcollation <> t.typcollation) AS attcollation,
  a.attidentity,
  a.attgenerated,
  a.attstorage,
  a.attcompression AS attcompression,
  CASE WHEN a.attstattarget=-1 THEN NULL ELSE a.attstattarget END AS attstattarget,
  pg_catalog.col_description(a.attrelid, a.attnum)
FROM pg_catalog.pg_attribute a
WHERE a.attrelid = '{oid}' AND a.attnum > 0 AND NOT a.attisdropped
ORDER BY a.attnum";

const TABLE_NOT_NULL: &str = r"SELECT c.conname, a.attname, c.connoinherit,
  c.conislocal, c.coninhcount <> 0,
  c.convalidated
FROM pg_catalog.pg_constraint c JOIN
  pg_catalog.pg_attribute a ON
    (a.attrelid = c.conrelid AND a.attnum = c.conkey[1])
WHERE c.contype = 'n' AND
  c.conrelid = '{oid}'::pg_catalog.regclass
ORDER BY a.attnum";

const TABLE_OTHERS: &[&str] = &[
    r"SELECT c.relchecks, c.relkind, c.relhasindex, c.relhasrules, c.relhastriggers, c.relrowsecurity, c.relforcerowsecurity, false AS relhasoids, c.relispartition, pg_catalog.array_to_string(c.reloptions || array(select 'toast.' || x from pg_catalog.unnest(tc.reloptions) x), ', ')
, c.reltablespace, CASE WHEN c.reloftype = 0 THEN '' ELSE c.reloftype::pg_catalog.regtype::pg_catalog.text END, c.relpersistence, c.relreplident, am.amname
FROM pg_catalog.pg_class c
 LEFT JOIN pg_catalog.pg_class tc ON (c.reltoastrelid = tc.oid)
LEFT JOIN pg_catalog.pg_am am ON (c.relam = am.oid)
WHERE c.oid = '{oid}'",
    r"SELECT c2.relname, i.indisprimary, i.indisunique, i.indisclustered, i.indisvalid, pg_catalog.pg_get_indexdef(i.indexrelid, 0, true),
  pg_catalog.pg_get_constraintdef(con.oid, true), contype, condeferrable, condeferred, i.indisreplident, c2.reltablespace, false AS conperiod
FROM pg_catalog.pg_class c, pg_catalog.pg_class c2, pg_catalog.pg_index i
  LEFT JOIN pg_catalog.pg_constraint con ON (conrelid = i.indrelid AND conindid = i.indexrelid AND contype IN ('p','u','x'))
WHERE c.oid = '{oid}' AND c.oid = i.indrelid AND i.indexrelid = c2.oid
ORDER BY i.indisprimary DESC, c2.relname",
    r"SELECT r.conname, pg_catalog.pg_get_constraintdef(r.oid, true)
FROM pg_catalog.pg_constraint r
WHERE r.conrelid = '{oid}' AND r.contype = 'c'
ORDER BY 1",
    r"SELECT true as sametable, conname,
  pg_catalog.pg_get_constraintdef(r.oid, true) as condef,
  conrelid::pg_catalog.regclass AS ontable
FROM pg_catalog.pg_constraint r
WHERE r.conrelid = '{oid}' AND r.contype = 'f'
     AND conparentid = 0
ORDER BY conname",
    r"SELECT conname, conrelid::pg_catalog.regclass AS ontable,
       pg_catalog.pg_get_constraintdef(oid, true) AS condef
  FROM pg_catalog.pg_constraint c
 WHERE confrelid IN (SELECT pg_catalog.pg_partition_ancestors('{oid}')
                     UNION ALL VALUES ('{oid}'::pg_catalog.regclass))
       AND contype = 'f' AND conparentid = 0
ORDER BY conname",
    r"SELECT pol.polname, pol.polpermissive,
  CASE WHEN pol.polroles = '{0}' THEN NULL ELSE pg_catalog.array_to_string(array(select rolname from pg_catalog.pg_roles where oid = any (pol.polroles) order by 1),',') END,
  pg_catalog.pg_get_expr(pol.polqual, pol.polrelid),
  pg_catalog.pg_get_expr(pol.polwithcheck, pol.polrelid),
  CASE pol.polcmd
    WHEN 'r' THEN 'SELECT'
    WHEN 'a' THEN 'INSERT'
    WHEN 'w' THEN 'UPDATE'
    WHEN 'd' THEN 'DELETE'
    END AS cmd
FROM pg_catalog.pg_policy pol
WHERE pol.polrelid = '{oid}' ORDER BY 1",
    r"SELECT oid, stxrelid::pg_catalog.regclass, stxnamespace::pg_catalog.regnamespace::pg_catalog.text AS nsp, stxname,
pg_catalog.pg_get_statisticsobjdef_columns(oid) AS columns,
  'd' = any(stxkind) AS ndist_enabled,
  'f' = any(stxkind) AS deps_enabled,
  'm' = any(stxkind) AS mcv_enabled,
stxstattarget
FROM pg_catalog.pg_statistic_ext
WHERE stxrelid = '{oid}'
ORDER BY nsp, stxname",
    r"SELECT pubname
     , NULL
     , NULL
FROM pg_catalog.pg_publication p
     JOIN pg_catalog.pg_publication_namespace pn ON p.oid = pn.pnpubid
     JOIN pg_catalog.pg_class pc ON pc.relnamespace = pn.pnnspid
WHERE pc.oid ='{oid}' and pg_catalog.pg_relation_is_publishable('{oid}')
UNION
SELECT pubname
     , pg_get_expr(pr.prqual, c.oid)
     , (CASE WHEN pr.prattrs IS NOT NULL THEN
         (SELECT string_agg(attname, ', ')
           FROM pg_catalog.generate_series(0, pg_catalog.array_upper(pr.prattrs::pg_catalog.int2[], 1)) s,
                pg_catalog.pg_attribute
          WHERE attrelid = pr.prrelid AND attnum = prattrs[s])
        ELSE NULL END) FROM pg_catalog.pg_publication p
     JOIN pg_catalog.pg_publication_rel pr ON p.oid = pr.prpubid
     JOIN pg_catalog.pg_class c ON c.oid = pr.prrelid
WHERE pr.prrelid = '{oid}'
UNION
SELECT pubname
     , NULL
     , NULL
FROM pg_catalog.pg_publication p
WHERE p.puballtables AND pg_catalog.pg_relation_is_publishable('{oid}')
ORDER BY 1",
    r"SELECT c.oid::pg_catalog.regclass
FROM pg_catalog.pg_class c, pg_catalog.pg_inherits i
WHERE c.oid = i.inhparent AND i.inhrelid = '{oid}'
  AND c.relkind != 'p' AND c.relkind != 'I'
ORDER BY inhseqno",
    r"SELECT c.oid::pg_catalog.regclass, c.relkind, inhdetachpending, pg_catalog.pg_get_expr(c.relpartbound, c.oid)
FROM pg_catalog.pg_class c, pg_catalog.pg_inherits i
WHERE c.oid = i.inhrelid AND i.inhparent = '{oid}'
ORDER BY pg_catalog.pg_get_expr(c.relpartbound, c.oid) = 'DEFAULT', c.oid::pg_catalog.regclass::pg_catalog.text",
];

/// Runs `statements` as the administrator of a database that holds one object
/// of every kind the list commands show.
fn answers(statements: Vec<String>) -> Vec<Rows> {
    with_wire_fixture(|fixture| async move {
        let mut admin = fixture.connect().await;
        admin.create_login_role("catalog_reader").await;
        for sql in SETUP {
            admin.rows(sql).await;
        }
        let mut answers = Vec::new();
        for sql in &statements {
            answers.push(admin.rows(sql).await);
        }
        answers
    })
}

fn answer(statement: &str) -> Rows {
    answers(vec![statement.to_owned()]).remove(0)
}

/// Rows as the wire prints them; `None` is SQL `NULL`.
fn rows(expected: &[&[Option<&str>]]) -> Rows {
    expected
        .iter()
        .map(|row| row.iter().map(|cell| cell.map(str::to_owned)).collect())
        .collect()
}

#[test]
fn should_list_functions_with_their_signatures() {
    // Arrange
    let statement = LIST_FUNCTIONS;

    // Act
    let listed = answer(statement);

    // Assert
    let function = [
        Some("public"),
        Some("double_it"),
        Some("integer"),
        Some("n integer"),
        Some("func"),
    ];
    assert_eq!(listed, rows(&[&function]));
}

#[test]
fn should_list_roles_with_their_attributes() {
    // Arrange
    let statement = LIST_ROLES;

    // Act
    let listed = answer(statement);

    // Assert
    let attributes = |name, admin, bypass| {
        [
            Some(name),
            Some(admin),
            Some("t"),
            Some(admin),
            Some(admin),
            Some("t"),
            Some("-1"),
            None,
            Some("f"),
            Some(bypass),
        ]
    };
    assert_eq!(
        listed,
        rows(&[
            &attributes("catalog_reader", "f", "f"),
            &attributes("root", "t", "t"),
        ])
    );
}

#[test]
fn should_list_databases_with_their_locale() {
    // Arrange
    let statement = LIST_DATABASES;

    // Act
    let listed = answer(statement);

    // Assert
    let database = [
        Some("postgres"),
        Some("root"),
        Some("UTF8"),
        Some("libc"),
        Some("C"),
        Some("C"),
        None,
        None,
        None,
    ];
    assert_eq!(listed, rows(&[&database]));
}

#[test]
fn should_describe_a_table_in_detail() {
    // Arrange
    let oid = answer("SELECT oid FROM pg_class WHERE relname = 'items'")[0][0]
        .clone()
        .expect("table oid");
    let statements = [TABLE_COLUMNS, TABLE_NOT_NULL]
        .iter()
        .chain(TABLE_OTHERS)
        .map(|sql| sql.replace("{oid}", &oid))
        .collect();

    // Act
    let described = answers(statements);

    // Assert
    let column = |name, data_type, default, not_null, storage| {
        [
            Some(name),
            Some(data_type),
            default,
            Some(not_null),
            None,
            Some(""),
            Some(""),
            Some(storage),
            Some(""),
            None,
            None,
        ]
    };
    let not_null = |constraint, name| {
        [
            Some(constraint),
            Some(name),
            Some("f"),
            Some("t"),
            Some("f"),
            Some("t"),
        ]
    };
    assert_eq!(
        (&described[0], &described[1]),
        (
            &rows(&[
                &column("id", "integer", None, "t", "p"),
                &column("name", "text", None, "t", "x"),
                &column("qty", "integer", Some("7"), "f", "p"),
            ]),
            &rows(&[
                &not_null("items_id_not_null", "id"),
                &not_null("items_name_not_null", "name"),
            ]),
        )
    );
}

#[test]
fn should_list_tables_with_their_details() {
    // Arrange
    let statement = LIST_TABLES;

    // Act
    let listed = answer(statement);

    // Assert
    let table = [
        Some("public"),
        Some("items"),
        Some("table"),
        Some("root"),
        Some("permanent"),
        Some("heap"),
        Some("0 bytes"),
        None,
    ];
    assert_eq!(listed, rows(&[&table]));
}

#[test]
fn should_list_indexes_with_their_details() {
    // Arrange
    let statement = LIST_INDEXES;

    // Act
    let listed = answer(statement);

    // Assert
    let index = [
        Some("public"),
        Some("items_pkey"),
        Some("index"),
        Some("root"),
        Some("items"),
        Some("permanent"),
        Some("btree"),
        Some("0 bytes"),
        None,
    ];
    assert_eq!(listed, rows(&[&index]));
}

/// The declared result type of a catalog function does not depend on how its
/// argument is typed, so a function that takes the result resolves (#2135).
#[test]
fn should_print_the_result_of_a_size_function() {
    // Arrange
    let statements = [
        "SELECT pg_size_pretty(pg_table_size('pg_class'))",
        "SELECT pg_size_pretty(pg_table_size(oid)) FROM pg_class WHERE relname = 'items'",
        "SELECT pg_size_pretty((SELECT pg_table_size('items')))",
    ]
    .map(str::to_owned);

    // Act
    let sizes = answers(statements.into());

    // Assert
    assert_eq!(sizes, vec![rows(&[&[Some("0 bytes")]]); 3]);
}

/// A `reg*` result is an object identifier wherever one is expected.
#[test]
fn should_describe_the_object_that_a_lookup_function_names() {
    // Arrange
    let statements = [
        "COMMENT ON TABLE items IS 'kept'",
        "COMMENT ON COLUMN items.name IS 'label'",
        "COMMENT ON SCHEMA public IS 'home'",
        "SELECT obj_description(to_regclass('items'), 'pg_class'), \
         col_description(to_regclass('items'), 2), \
         obj_description(to_regnamespace('public'), 'pg_namespace')",
    ]
    .map(str::to_owned);

    // Act
    let described = answers(statements.into()).pop();

    // Assert
    let comments = [Some("kept"), Some("label"), Some("home")];
    assert_eq!(described, Some(rows(&[&comments])));
}

#[test]
fn should_list_access_privileges() {
    // Arrange
    let statement = LIST_PRIVILEGES;

    // Act
    let listed = answer(statement);

    // Assert
    let relation = |name, kind, privileges| {
        [
            Some("public"),
            Some(name),
            Some(kind),
            privileges,
            Some(""),
            Some(""),
        ]
    };
    assert_eq!(
        listed,
        rows(&[
            &relation("item_names", "view", None),
            &relation("items", "table", Some("catalog_reader=r/root")),
        ])
    );
}

#[test]
fn should_list_data_types() {
    // Arrange
    let statement = LIST_TYPES;

    // Act
    let listed = answer(statement);

    // Assert
    let data_type = |name| [Some("public"), Some(name), None];
    assert_eq!(
        listed,
        rows(&[&data_type("positive"), &data_type("vector")])
    );
}

#[test]
fn should_list_installed_extensions() {
    // Arrange
    let statement = LIST_EXTENSIONS;

    // Act
    let listed = answer(statement);

    // Assert
    let extension = [
        Some("vector"),
        Some("0.8.7"),
        Some("0.8.7"),
        Some("public"),
        None,
    ];
    assert_eq!(listed, rows(&[&extension]));
}

#[test]
fn should_list_domains_with_their_default() {
    // Arrange
    let statement = LIST_DOMAINS;

    // Act
    let listed = answer(statement);

    // Assert
    let domain = [
        Some("public"),
        Some("positive"),
        Some("integer"),
        None,
        None,
        Some("1"),
        Some("CHECK (VALUE > 0)"),
    ];
    assert_eq!(listed, rows(&[&domain]));
}

#[test]
fn should_list_no_conversions() {
    // Arrange
    let statement = LIST_CONVERSIONS;

    // Act
    let listed = answer(statement);

    // Assert
    assert_eq!(listed, Rows::new());
}
