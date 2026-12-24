//! `name` columns as text arguments, as catalog queries of clients use them,
//! and other statements that clients send about the catalog. The expected rows
//! are those of PostgreSQL 18.6.

use crate::support_pgwire as wire;
use crate::support_wire_sessions::{with_wire_fixture, Rows};

/// `INTRO_LOOKUP_TYPES` of asyncpg 0.32, which it sends for a result type that
/// it has no codec for, such as `smallint[]`.
const TYPE_INTROSPECTION: &str = r"
WITH RECURSIVE typeinfo_tree(
    oid, ns, name, kind, basetype, elemtype, elemdelim,
    range_subtype, attrtypoids, attrnames, depth)
AS (
    SELECT
        ti.oid, ti.ns, ti.name, ti.kind, ti.basetype,
        ti.elemtype, ti.elemdelim, ti.range_subtype,
        ti.attrtypoids, ti.attrnames, 0
    FROM
            (
        SELECT
            t.oid                           AS oid,
            ns.nspname                      AS ns,
            t.typname                       AS name,
            t.typtype                       AS kind,
            (CASE WHEN t.typtype = 'd' THEN
                (WITH RECURSIVE typebases(oid, depth) AS (
                    SELECT
                        t2.typbasetype      AS oid,
                        0                   AS depth
                    FROM
                        pg_type t2
                    WHERE
                        t2.oid = t.oid

                    UNION ALL

                    SELECT
                        t2.typbasetype      AS oid,
                        tb.depth + 1        AS depth
                    FROM
                        pg_type t2,
                        typebases tb
                    WHERE
                       tb.oid = t2.oid
                       AND t2.typbasetype != 0
               ) SELECT oid FROM typebases ORDER BY depth DESC LIMIT 1)

               ELSE NULL
            END)                            AS basetype,
            t.typelem                       AS elemtype,
            elem_t.typdelim                 AS elemdelim,
            COALESCE(
                range_t.rngsubtype,
                multirange_t.rngsubtype)    AS range_subtype,
            (CASE WHEN t.typtype = 'c' THEN
                (SELECT
                    array_agg(ia.atttypid ORDER BY ia.attnum)
                FROM
                    pg_attribute ia
                    INNER JOIN pg_class c
                        ON (ia.attrelid = c.oid)
                WHERE
                    ia.attnum > 0 AND NOT ia.attisdropped
                    AND c.reltype = t.oid)

                ELSE NULL
            END)                            AS attrtypoids,
            (CASE WHEN t.typtype = 'c' THEN
                (SELECT
                    array_agg(ia.attname::text ORDER BY ia.attnum)
                FROM
                    pg_attribute ia
                    INNER JOIN pg_class c
                        ON (ia.attrelid = c.oid)
                WHERE
                    ia.attnum > 0 AND NOT ia.attisdropped
                    AND c.reltype = t.oid)

                ELSE NULL
            END)                            AS attrnames
        FROM
            pg_catalog.pg_type AS t
            INNER JOIN pg_catalog.pg_namespace ns ON (
                ns.oid = t.typnamespace)
            LEFT JOIN pg_type elem_t ON (
                t.typlen = -1 AND
                t.typelem != 0 AND
                t.typelem = elem_t.oid
            )
            LEFT JOIN pg_range range_t ON (
                t.oid = range_t.rngtypid
            )
            LEFT JOIN pg_range multirange_t ON (
                t.oid = multirange_t.rngmultitypid
            )
    )
 AS ti
    WHERE
        ti.oid = any($1::oid[])

    UNION ALL

    SELECT
        ti.oid, ti.ns, ti.name, ti.kind, ti.basetype,
        ti.elemtype, ti.elemdelim, ti.range_subtype,
        ti.attrtypoids, ti.attrnames, tt.depth + 1
    FROM
            (
        SELECT
            t.oid                           AS oid,
            ns.nspname                      AS ns,
            t.typname                       AS name,
            t.typtype                       AS kind,
            (CASE WHEN t.typtype = 'd' THEN
                (WITH RECURSIVE typebases(oid, depth) AS (
                    SELECT
                        t2.typbasetype      AS oid,
                        0                   AS depth
                    FROM
                        pg_type t2
                    WHERE
                        t2.oid = t.oid

                    UNION ALL

                    SELECT
                        t2.typbasetype      AS oid,
                        tb.depth + 1        AS depth
                    FROM
                        pg_type t2,
                        typebases tb
                    WHERE
                       tb.oid = t2.oid
                       AND t2.typbasetype != 0
               ) SELECT oid FROM typebases ORDER BY depth DESC LIMIT 1)

               ELSE NULL
            END)                            AS basetype,
            t.typelem                       AS elemtype,
            elem_t.typdelim                 AS elemdelim,
            COALESCE(
                range_t.rngsubtype,
                multirange_t.rngsubtype)    AS range_subtype,
            (CASE WHEN t.typtype = 'c' THEN
                (SELECT
                    array_agg(ia.atttypid ORDER BY ia.attnum)
                FROM
                    pg_attribute ia
                    INNER JOIN pg_class c
                        ON (ia.attrelid = c.oid)
                WHERE
                    ia.attnum > 0 AND NOT ia.attisdropped
                    AND c.reltype = t.oid)

                ELSE NULL
            END)                            AS attrtypoids,
            (CASE WHEN t.typtype = 'c' THEN
                (SELECT
                    array_agg(ia.attname::text ORDER BY ia.attnum)
                FROM
                    pg_attribute ia
                    INNER JOIN pg_class c
                        ON (ia.attrelid = c.oid)
                WHERE
                    ia.attnum > 0 AND NOT ia.attisdropped
                    AND c.reltype = t.oid)

                ELSE NULL
            END)                            AS attrnames
        FROM
            pg_catalog.pg_type AS t
            INNER JOIN pg_catalog.pg_namespace ns ON (
                ns.oid = t.typnamespace)
            LEFT JOIN pg_type elem_t ON (
                t.typlen = -1 AND
                t.typelem != 0 AND
                t.typelem = elem_t.oid
            )
            LEFT JOIN pg_range range_t ON (
                t.oid = range_t.rngtypid
            )
            LEFT JOIN pg_range multirange_t ON (
                t.oid = multirange_t.rngmultitypid
            )
    )
 ti,
        typeinfo_tree tt
    WHERE
        (tt.elemtype IS NOT NULL AND ti.oid = tt.elemtype)
        OR (tt.attrtypoids IS NOT NULL AND ti.oid = any(tt.attrtypoids))
        OR (tt.range_subtype IS NOT NULL AND ti.oid = tt.range_subtype)
        OR (tt.basetype IS NOT NULL AND ti.oid = tt.basetype)
)

SELECT DISTINCT
    *,
    basetype::regtype::text AS basetype_name,
    elemtype::regtype::text AS elemtype_name,
    range_subtype::regtype::text AS range_subtype_name
FROM
    typeinfo_tree
ORDER BY
    depth DESC";

fn row(values: &[&str]) -> Vec<Option<String>> {
    values
        .iter()
        .map(|value| Some((*value).to_owned()))
        .collect()
}

#[test]
fn should_accept_a_name_column_for_every_text_argument() {
    // Arrange
    let statements = [
        ("SELECT n ~ 'b', n !~ 'b', n ~* 'B' FROM named", "t f t"),
        ("SELECT 'abc' ~ n, v ~ n, n ~ v FROM named", "t t t"),
        ("SELECT n LIKE 'a%', n SIMILAR TO 'a%' FROM named", "t t"),
        (
            "SELECT regexp_like(n, 'b'), regexp_count(n, 'b'), regexp_replace(n, 'b', 'x') \
             FROM named",
            "t 1 axc",
        ),
        (
            "SELECT split_part(n, 'b', 2), replace(n, 'b', 'x'), strpos(n, 'c') FROM named",
            "c axc 3",
        ),
        (
            "SELECT left(n, 1), right(n, 1), reverse(n), ascii(n) FROM named",
            "a c cba 97",
        ),
        (
            "SELECT translate(n, 'a', 'z'), string_agg(n, ',') FROM named GROUP BY n",
            "zbc abc",
        ),
    ];

    // Act
    let actual = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session
            .rows("CREATE TABLE named (id INT PRIMARY KEY, n NAME, v VARCHAR(8))")
            .await;
        session
            .rows("INSERT INTO named VALUES (1, 'abc', 'abc')")
            .await;
        let mut actual = Vec::new();
        for (sql, _) in statements {
            actual.push((sql, session.rows(sql).await));
        }
        actual
    });

    // Assert
    let expected = statements.map(|(sql, values)| {
        let values: Vec<_> = values.split(' ').collect();
        (sql, vec![row(&values)])
    });
    assert_eq!(actual, expected);
}

#[test]
fn should_accept_an_untyped_pattern_for_a_name_column() {
    // Arrange
    let sql = "SELECT nspname FROM pg_catalog.pg_namespace WHERE nspname ~ $1";
    let expected = vec![row(&["information_schema"])];

    // Act
    let actual = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session.extended_rows(sql, &["^information_s"]).await
    });

    // Assert
    assert_eq!(actual, expected);
}

/// The statements that psql 18 sends for `\dn` and `\dt`.
#[test]
fn should_answer_the_list_commands_of_psql() {
    // Arrange
    let schemas = "SELECT n.nspname AS \"Name\",\n  \
         pg_catalog.pg_get_userbyid(n.nspowner) AS \"Owner\"\n\
         FROM pg_catalog.pg_namespace n\n\
         WHERE n.nspname !~ '^pg_' AND n.nspname <> 'information_schema'\nORDER BY 1;";
    let tables = "SELECT n.nspname as \"Schema\",\n  c.relname as \"Name\",\n  \
         CASE c.relkind WHEN 'r' THEN 'table' WHEN 'v' THEN 'view' \
         WHEN 'm' THEN 'materialized view' WHEN 'i' THEN 'index' WHEN 'S' THEN 'sequence' \
         WHEN 't' THEN 'TOAST table' WHEN 'f' THEN 'foreign table' \
         WHEN 'p' THEN 'partitioned table' WHEN 'I' THEN 'partitioned index' END as \"Type\",\n  \
         pg_catalog.pg_get_userbyid(c.relowner) as \"Owner\"\n\
         FROM pg_catalog.pg_class c\n     \
         LEFT JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace\n     \
         LEFT JOIN pg_catalog.pg_am am ON am.oid = c.relam\n\
         WHERE c.relkind IN ('r','p','')\n      AND n.nspname <> 'pg_catalog'\n      \
         AND n.nspname !~ '^pg_toast'\n      AND n.nspname <> 'information_schema'\n  \
         AND pg_catalog.pg_table_is_visible(c.oid)\nORDER BY 1,2;";
    let expected = (
        vec![
            row(&["app", "root"]),
            row(&["cassie_graph", "root"]),
            row(&["public", "root"]),
        ],
        vec![row(&["public", "items", "table", "root"])],
    );

    // Act
    let actual = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session.rows("CREATE SCHEMA app").await;
        session
            .rows("CREATE TABLE items (id INT PRIMARY KEY)")
            .await;
        (session.rows(schemas).await, session.rows(tables).await)
    });

    // Assert
    assert_eq!(actual, expected);
}

/// A row of cells; an empty cell is `NULL`.
fn cells(text: &str) -> Vec<Option<String>> {
    text.split('|')
        .map(|value| (!value.is_empty()).then(|| value.to_owned()))
        .collect()
}

#[test]
fn should_answer_the_type_introspection_of_asyncpg_for_an_array() {
    // Arrange
    let array_of_smallint = "{1005}";

    // Act
    let types = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session
            .extended_rows(TYPE_INTROSPECTION, &[array_of_smallint])
            .await
    });

    // Assert
    assert_eq!(
        types,
        vec![
            cells("21|pg_catalog|int2|b||0|||||1||-|"),
            cells("1005|pg_catalog|_int2|b||21|,||||0||smallint|"),
        ]
    );
}

#[test]
fn should_answer_the_type_introspection_of_asyncpg_for_a_domain() {
    // Arrange
    let domain = "CREATE DOMAIN positive AS INT CHECK (VALUE > 0)";

    // Act
    let (oid, types) = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session.rows(domain).await;
        let found = session
            .rows("SELECT oid FROM pg_catalog.pg_type WHERE typname = 'positive'")
            .await;
        let oid = found[0][0].clone().expect("the domain has an OID");
        let types = session
            .extended_rows(TYPE_INTROSPECTION, &[&format!("{{{oid}}}")])
            .await;
        (oid, types)
    });

    // Assert
    assert_eq!(
        types,
        vec![
            cells("23|pg_catalog|int4|b||0|||||1||-|"),
            cells(&format!("{oid}|public|positive|d|23|0|||||0|integer|-|")),
        ]
    );
}

#[test]
fn should_describe_pg_range_with_the_columns_of_postgresql() {
    // Arrange
    let sql = "SELECT * FROM pg_catalog.pg_range";

    // Act
    let frames =
        with_wire_fixture(|fixture| async move { fixture.connect().await.frames(sql).await });

    // Assert
    let (_, description) = frames
        .iter()
        .find(|(tag, _)| *tag == b'T')
        .expect("row description");
    let columns = wire::parse_row_description(description)
        .into_iter()
        .map(|column| (column.name, column.type_oid))
        .collect::<Vec<_>>();
    let expected = [
        ("rngtypid", 26),
        ("rngsubtype", 26),
        ("rngmultitypid", 26),
        ("rngcollation", 26),
        ("rngsubopc", 26),
        ("rngcanonical", 24),
        ("rngsubdiff", 24),
    ]
    .map(|(name, type_oid)| (name.to_owned(), type_oid));
    assert_eq!(columns, expected);
    assert_eq!(wire::data_rows(&frames), Rows::new());
}

/// asyncpg finds the base type of a domain this way.
#[test]
fn should_correlate_a_recursive_cte_with_the_row_around_it() {
    // Arrange
    let in_anchor = "SELECT c.id, (WITH RECURSIVE up(node, depth) AS (\
         SELECT s.parent, 0 FROM chain s WHERE s.id = c.id \
         UNION ALL \
         SELECT s.parent, up.depth + 1 FROM chain s, up \
         WHERE up.node = s.id AND s.parent <> 0) \
         SELECT node FROM up ORDER BY depth DESC LIMIT 1) FROM chain c ORDER BY 1";
    let in_recursive_term = "SELECT c.id, (WITH RECURSIVE steps(n) AS (\
         SELECT 0 UNION ALL SELECT n + 1 FROM steps WHERE n < c.id) \
         SELECT max(n) FROM steps) FROM chain c ORDER BY 1";

    // Act
    let (roots, counts) = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session
            .rows("CREATE TABLE chain (id INT PRIMARY KEY, parent INT)")
            .await;
        session
            .rows("INSERT INTO chain VALUES (1, 0), (2, 1), (3, 2)")
            .await;
        (
            session.rows(in_anchor).await,
            session.rows(in_recursive_term).await,
        )
    });

    // Assert
    assert_eq!(roots, vec![cells("1|0"), cells("2|1"), cells("3|1")]);
    assert_eq!(counts, vec![cells("1|1"), cells("2|2"), cells("3|3")]);
}

#[test]
fn should_take_a_schema_name_argument_as_it_is_spelled() {
    // Arrange
    let setup = [
        "CREATE SCHEMA \"MySchema\"",
        "CREATE SCHEMA \"My Schema\"",
        "CREATE SCHEMA \"a.b\"",
        "CREATE SCHEMA \"q\"\"t\"",
        "CREATE SCHEMA \"1st\"",
        "GRANT USAGE ON SCHEMA \"My Schema\" TO schema_reader",
    ];
    let listed = "SELECT nspname, has_schema_privilege(nspname, 'USAGE') \
         FROM pg_catalog.pg_namespace \
         WHERE nspname IN ('MySchema', 'My Schema', 'a.b', 'q\"t', '1st') ORDER BY 1";
    let granted = "SELECT has_schema_privilege('schema_reader', 'My Schema', 'USAGE'), \
         has_schema_privilege('schema_reader', 'MySchema', 'USAGE')";

    // Act
    let (usable, grants) = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session.create_login_role("schema_reader").await;
        for sql in setup {
            session.rows(sql).await;
        }
        (session.rows(listed).await, session.rows(granted).await)
    });

    // Assert
    assert_eq!(
        usable,
        ["1st|t", "My Schema|t", "MySchema|t", "a.b|t", "q\"t|t"].map(cells)
    );
    assert_eq!(grants, vec![cells("t|f")]);
}

#[test]
fn should_not_read_a_schema_name_argument_as_an_identifier() {
    // Arrange
    let statements = [
        "SELECT has_schema_privilege('\"MySchema\"', 'USAGE')",
        "SELECT has_schema_privilege('myschema', 'USAGE')",
        "SELECT has_schema_privilege('PUBLIC', 'USAGE')",
    ];

    // Act
    let states = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session.rows("CREATE SCHEMA \"MySchema\"").await;
        let mut states = Vec::new();
        for sql in statements {
            states.push(wire::error_code(&session.frames(sql).await));
        }
        states
    });

    // Assert
    assert_eq!(states, vec![Some("3F000".to_owned()); 3]);
}
