//! A write stores the declared columns of `*`, never the hidden row identity of
//! a table without an `id` column (#2347). The expected rows are those of
//! `PostgreSQL` 18.6.

use cassie::types::Value;

use super::support_sql_fixture::{sql_fixture, SqlFixture};

type Cells = Vec<Option<String>>;

const SETUP: &[&str] = &[
    "CREATE TABLE g (x TEXT, y TEXT)",
    "INSERT INTO g VALUES ('a', 'b')",
    "CREATE TABLE k (x TEXT, w TEXT)",
    "INSERT INTO k VALUES ('a', 'k')",
    "CREATE TABLE narrow (x TEXT)",
    "CREATE TABLE same (x TEXT, y TEXT)",
    "CREATE TABLE wide (x TEXT, y TEXT, z TEXT)",
    "CREATE VIEW v AS SELECT * FROM g",
    "CREATE MATERIALIZED VIEW starred AS SELECT * FROM g",
    "CREATE MATERIALIZED VIEW listed AS SELECT x, y FROM g",
    "CREATE TABLE named (id TEXT, w TEXT)",
    "INSERT INTO named VALUES ('a', 'b')",
];

/// Queries that give the one row `a, b`.
const SOURCES: &[&str] = &[
    "SELECT * FROM g",
    "SELECT g.* FROM g",
    "SELECT * FROM g q",
    "SELECT q.* FROM g q",
    "SELECT * FROM g q(p, r)",
    "TABLE g",
    "SELECT * FROM g WHERE x = 'a' ORDER BY y LIMIT 1",
    "SELECT * FROM g WHERE EXISTS (SELECT 1 FROM k WHERE k.x = g.x) ORDER BY 2",
    "SELECT DISTINCT * FROM g",
    "SELECT * FROM (SELECT * FROM g) s",
    "SELECT s.* FROM (SELECT g.* FROM g) s",
    "WITH w AS (SELECT * FROM g) SELECT * FROM w",
    "WITH w AS MATERIALIZED (SELECT * FROM g) SELECT * FROM w",
    "WITH w AS (SELECT * FROM g), u AS (SELECT * FROM w) SELECT u.* FROM u",
    "SELECT * FROM g UNION SELECT * FROM g",
    "SELECT * FROM g UNION SELECT 'a', 'b'",
    "SELECT * FROM v",
    "SELECT q.* FROM v q",
    "SELECT * FROM starred",
    "SELECT * FROM listed",
    "SELECT q.* FROM listed q",
    "SELECT DISTINCT * FROM listed",
    "SELECT * FROM g WHERE to_jsonb(g) IS NOT NULL",
    "SELECT * FROM v ORDER BY v::text",
    "SELECT * FROM listed WHERE listed::text = '(a,b)'",
];

/// Set operations of three and four parts that give the one row `b, a`. Only
/// the last part has a row, and its columns have other names or another order.
const LAST_PARTS: &[&str] = &[
    "SELECT x, y FROM g WHERE x = 'q' UNION ALL SELECT x, y FROM g WHERE x = 'r' \
     UNION ALL SELECT y AS k, x AS l FROM g",
    "SELECT x, y FROM g WHERE x = 'q' UNION SELECT x, y FROM g WHERE x = 'r' \
     UNION SELECT y, x FROM g",
    "SELECT x, y FROM g EXCEPT SELECT x, y FROM g UNION ALL SELECT y, x FROM g",
    "SELECT x, y FROM g INTERSECT SELECT y, x FROM g UNION SELECT y AS k, x AS l FROM g",
    "SELECT x, y FROM g WHERE x = 'q' UNION ALL SELECT x, y FROM g WHERE x = 'r' \
     UNION ALL SELECT x, y FROM g WHERE x = 's' UNION ALL SELECT y AS k, x AS l FROM g",
    "SELECT * FROM g WHERE x = 'q' UNION ALL SELECT * FROM g WHERE x = 'r' \
     UNION ALL SELECT y AS k, x AS l FROM g",
    "SELECT * FROM named WHERE id = 'q' UNION ALL SELECT id, w FROM named WHERE id = 'r' \
     UNION ALL SELECT w AS k, id AS l FROM named",
];

fn fixture(label: &str) -> SqlFixture {
    sql_fixture(&format!("declared_stars_{label}"), SETUP)
}

fn cells(row: &[Value]) -> Cells {
    row.iter()
        .map(|value| match value {
            Value::Null => None,
            Value::String(text) => Some(text.clone()),
            other => Some(format!("{other:?}")),
        })
        .collect()
}

fn read(fixture: &SqlFixture, sql: &str) -> Vec<Cells> {
    fixture.rows(sql).iter().map(|row| cells(row)).collect()
}

/// A row written as its values, `-` for a null.
fn row(text: &str) -> Cells {
    text.split(' ')
        .map(|cell| (cell != "-").then(|| cell.to_owned()))
        .collect()
}

type Copied<'a> = (&'a str, Result<Vec<Cells>, String>);

/// What the copy of each of `sources` leaves in `table`, which is emptied
/// before, as `rows` reads it.
fn copies<'a>(
    fixture: &SqlFixture,
    sources: &[&'a str],
    table: &str,
    rows: &str,
) -> Vec<Copied<'a>> {
    sources
        .iter()
        .map(|source| {
            let _ = fixture.rows(&format!("DELETE FROM {table}"));
            let outcome = fixture
                .execute(&format!("INSERT INTO {table} {source}"))
                .map(|_| read(fixture, rows))
                .map_err(|error| error.to_string());
            (*source, outcome)
        })
        .collect()
}

/// Every one of `sources` copied as `copied`.
fn all<'a>(sources: &[&'a str], copied: &str) -> Vec<Copied<'a>> {
    sources
        .iter()
        .map(|source| (*source, Ok(vec![row(copied)])))
        .collect()
}

#[test]
fn should_copy_the_declared_columns_into_a_table_of_the_same_width() {
    // Arrange
    let fixture = fixture("same");

    // Act
    let actual = copies(&fixture, SOURCES, "same", "SELECT x, y FROM same");

    // Assert
    assert_eq!(actual, all(SOURCES, "a b"));
}

#[test]
fn should_copy_the_declared_columns_into_the_first_columns_of_a_wider_table() {
    // Arrange
    let fixture = fixture("wide");

    // Act
    let actual = copies(&fixture, SOURCES, "wide", "SELECT x, y, z FROM wide");

    // Assert
    assert_eq!(actual, all(SOURCES, "a b -"));
}

#[test]
fn should_give_a_column_list_the_declared_columns() {
    // Arrange
    let fixture = fixture("listed");

    // Act
    fixture
        .execute("INSERT INTO wide (y, x) SELECT * FROM g")
        .expect("a list of two columns");
    fixture
        .execute("INSERT INTO wide (z, y) SELECT q.* FROM g q")
        .expect("another list of two columns");
    let too_long = fixture.execute("INSERT INTO wide (y, x, z) SELECT * FROM g");
    let too_narrow = fixture.execute("INSERT INTO narrow SELECT * FROM g");

    // Assert
    assert!(too_long.is_err(), "{too_long:?}");
    assert!(too_narrow.is_err(), "{too_narrow:?}");
    assert_eq!(
        read(&fixture, "SELECT x, y, z FROM wide ORDER BY z NULLS FIRST"),
        [row("b a -"), row("- b a")]
    );
}

#[test]
fn should_copy_the_declared_columns_of_joined_tables() {
    // Arrange
    let fixture = fixture("joined");
    for table in [
        "CREATE TABLE four (a TEXT, b TEXT, c TEXT, d TEXT, e TEXT)",
        "CREATE TABLE o (id TEXT, v TEXT)",
        "INSERT INTO o VALUES ('a', 'o')",
    ] {
        fixture.execute(table).expect(table);
    }
    let joins = [
        ("SELECT * FROM g JOIN k USING (x)", "a b k - -"),
        ("SELECT * FROM g JOIN k ON g.x = k.x", "a b a k -"),
        ("SELECT g.*, k.* FROM g CROSS JOIN k", "a b a k -"),
        ("SELECT * FROM g JOIN o ON o.id = g.x", "a b a o -"),
        ("SELECT * FROM o JOIN g ON o.id = g.x", "a o a b -"),
        ("SELECT * FROM listed JOIN k USING (x)", "a b k - -"),
        ("SELECT * FROM v JOIN k USING (x)", "a b k - -"),
    ];

    // Act
    let sources = joins.map(|(source, _)| source);
    let actual = copies(&fixture, &sources, "four", "SELECT a, b, c, d, e FROM four");

    // Assert
    assert_eq!(
        actual,
        joins.map(|(source, copied)| (source, Ok(vec![row(copied)])))
    );
}

#[test]
fn should_fill_a_wider_table_from_a_star_that_names_its_relation() {
    // Arrange
    let fixture = fixture("qualified");
    fixture
        .execute("CREATE TABLE four (a TEXT, b TEXT, c TEXT, d TEXT)")
        .expect("a wider table");
    let sources = [
        ("SELECT n.* FROM g n", "a b - -"),
        ("SELECT m.* FROM starred m", "a b - -"),
        ("SELECT m.* FROM listed m", "a b - -"),
        ("SELECT k.*, g.x FROM g JOIN k ON true", "a k a -"),
        ("SELECT * FROM g JOIN g m USING (x)", "a b b -"),
        (
            "SELECT i::text, k.* FROM generate_series(1, 1) i, k",
            "1 a k -",
        ),
        ("SELECT * FROM (VALUES ('q', 'r')) v, k", "q r a k"),
        ("SELECT v.* FROM (VALUES ('q', 'r')) v, k", "q r - -"),
    ];

    // Act
    let returned = sources.map(|(source, _)| {
        let write = format!("INSERT INTO four {source} RETURNING a, b, c, d");
        (source, read(&fixture, &write))
    });

    // Assert
    assert_eq!(
        returned,
        sources.map(|(source, copied)| (source, vec![row(copied)]))
    );
}

#[test]
fn should_fill_a_declared_id_by_position() {
    // Arrange
    let fixture = fixture("target_id");
    fixture
        .execute("CREATE TABLE t (id TEXT PRIMARY KEY, v TEXT, w TEXT)")
        .expect("a target that declares id");

    // Act
    let copied = fixture.execute("INSERT INTO t SELECT * FROM g");

    // Assert
    copied.expect("copy");
    assert_eq!(read(&fixture, "SELECT id, v, w FROM t"), [row("a b -")]);
}

/// The columns that a user declared or named are kept, whatever their name.
#[test]
fn should_keep_an_id_column_that_is_declared_or_selected() {
    // Arrange
    let fixture = fixture("declared_id");
    for statement in [
        "CREATE TABLE o (id TEXT, v TEXT)",
        "INSERT INTO o VALUES ('i', 'o')",
        "CREATE TABLE upper (\"ID\" TEXT, v TEXT)",
        "INSERT INTO upper VALUES ('u', 'v')",
        "CREATE TABLE renamed (a TEXT, b TEXT)",
        "INSERT INTO renamed VALUES ('r', 's')",
    ] {
        fixture.execute(statement).expect(statement);
    }
    let declared = [
        ("SELECT * FROM o", "i o -"),
        ("SELECT o.* FROM o", "i o -"),
        ("SELECT * FROM (SELECT * FROM o) s", "i o -"),
        ("WITH w AS (SELECT * FROM o) SELECT * FROM w", "i o -"),
        ("SELECT * FROM upper", "u v -"),
        ("SELECT q.* FROM upper q", "u v -"),
        ("SELECT * FROM (SELECT a AS id, b FROM renamed) s", "r s -"),
        ("SELECT * FROM (SELECT * FROM renamed) s(id, n)", "r s -"),
        ("SELECT * FROM renamed q(id, n)", "r s -"),
    ];

    // Act
    let sources = declared.map(|(source, _)| source);
    let actual = copies(&fixture, &sources, "wide", "SELECT x, y, z FROM wide");
    let _ = fixture.rows("DELETE FROM wide");
    let named = fixture.execute("INSERT INTO wide SELECT id, x FROM g");

    // Assert
    assert_eq!(
        actual,
        declared.map(|(source, copied)| (source, Ok(vec![row(copied)])))
    );
    named.expect("a query that names the row identity");
    assert_eq!(
        fixture.rows("SELECT x, y FROM wide"),
        fixture.rows("SELECT id, x FROM g")
    );
}

#[test]
fn should_copy_the_declared_columns_that_a_write_returns() {
    // Arrange
    let writes = [
        "WITH d AS (DELETE FROM g RETURNING *) INSERT INTO wide SELECT * FROM d",
        "WITH d AS (DELETE FROM g RETURNING *) INSERT INTO wide SELECT q.* FROM d q",
        "WITH i AS (INSERT INTO same SELECT * FROM g RETURNING *) \
         INSERT INTO wide SELECT * FROM i",
        "WITH u AS (UPDATE g SET y = 'b' RETURNING *) \
         INSERT INTO wide SELECT * FROM (SELECT * FROM u) s",
        "WITH w AS MATERIALIZED (SELECT * FROM g), \
         i AS (INSERT INTO wide SELECT * FROM w RETURNING x) \
         SELECT i.x, w.y FROM i CROSS JOIN w",
    ];

    // Act
    let actual = writes.map(|write| {
        let fixture = fixture("returned");
        let outcome = fixture
            .execute(write)
            .map(|_| read(&fixture, "SELECT x, y, z FROM wide"))
            .map_err(|error| error.to_string());
        (write, outcome)
    });

    // Assert
    assert_eq!(actual, writes.map(|write| (write, Ok(vec![row("a b -")]))));
}

#[test]
fn should_keep_a_row_identity_out_of_a_stored_whole_row() {
    // Arrange
    let fixture = fixture("whole_row");
    fixture
        .execute("CREATE TABLE j (doc TEXT)")
        .expect("documents");

    // Act
    for source in ["SELECT g.* FROM g", "SELECT * FROM g"] {
        fixture
            .execute(&format!(
                "INSERT INTO j SELECT to_jsonb(q)::text FROM ({source}) q"
            ))
            .expect(source);
    }

    // Assert
    let document = Some(r#"{"x": "a", "y": "b"}"#.to_owned());
    assert_eq!(
        read(&fixture, "SELECT doc FROM j"),
        [vec![document.clone()], vec![document]]
    );
}

#[test]
fn should_copy_the_declared_columns_beside_a_whole_row_of_the_same_table() {
    // Arrange
    let fixture = fixture("beside_whole_row");
    let sources = [
        "SELECT *, g::text FROM g",
        "SELECT *, v::text FROM v",
        "SELECT *, listed::text FROM listed",
        "SELECT * FROM (SELECT *, g::text FROM g) s",
        "WITH w AS (SELECT *, g::text FROM g) SELECT * FROM w",
    ];

    // Act
    let actual = copies(&fixture, &sources, "wide", "SELECT x, y, z FROM wide");

    // Assert
    assert_eq!(actual, all(&sources, "a b (a,b)"));
}

#[test]
fn should_show_the_columns_of_a_materialized_view_beside_its_whole_row() {
    // Arrange
    let fixture = fixture("read_beside_whole_row");
    let queries = [
        "SELECT *, listed::text FROM listed",
        "SELECT *, 'l' FROM listed WHERE listed::text = '(a,b)'",
        "SELECT *, 'l' FROM listed ORDER BY listed::text",
    ];

    // Act
    let actual = queries.map(|query| read(&fixture, query));

    // Assert
    let expected = ["a b (a,b)", "a b l", "a b l"];
    assert_eq!(actual, expected.map(|cells| vec![row(cells)]));
}

#[test]
fn should_copy_a_nested_set_operation_whose_last_part_alone_has_a_row() {
    // Arrange
    let fixture = fixture("last_part");
    let readers = [
        "SELECT * FROM w",
        "SELECT * FROM (SELECT * FROM w) o",
        "SELECT * FROM w ORDER BY 1 LIMIT 1",
    ];
    let sources = LAST_PARTS
        .iter()
        .flat_map(|parts| readers.map(|reader| format!("WITH w AS ({parts}) {reader}")))
        .collect::<Vec<_>>();
    let sources = sources.iter().map(String::as_str).collect::<Vec<_>>();

    // Act
    let actual = copies(&fixture, &sources, "same", "SELECT x, y FROM same");

    // Assert
    assert_eq!(actual, all(&sources, "b a"));
}

#[test]
fn should_declare_a_relation_over_a_nested_set_operation_whose_last_part_alone_has_a_row() {
    // Arrange
    let fixture = fixture("declared_last_part");
    let relations = ["TABLE", "MATERIALIZED VIEW"];

    // Act
    let stored = LAST_PARTS
        .iter()
        .flat_map(|parts| relations.map(|relation| (*parts, relation)))
        .map(|(parts, relation)| {
            let query = format!("CREATE {relation} made AS WITH w AS ({parts}) SELECT * FROM w");
            fixture.execute(&query).expect(&query);
            let rows = read(&fixture, "SELECT * FROM made");
            let drop = format!("DROP {relation} made");
            fixture.execute(&drop).expect(&drop);
            // A client is also shown the identity of the new table.
            rows.iter()
                .map(|cells| cells[cells.len() - 2..].to_vec())
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(stored, vec![vec![row("b a")]; 2 * LAST_PARTS.len()]);
}

#[test]
fn should_copy_the_same_columns_when_a_parameter_leaves_the_first_parts_empty() {
    // Arrange
    let fixture = fixture("empty_by_parameter");
    fixture
        .execute(
            "PREPARE stored (TEXT) AS WITH w AS (SELECT x, y FROM g WHERE x = $1 \
             UNION ALL SELECT x, y FROM g WHERE x = 'r' UNION ALL SELECT y AS k, x AS l FROM g) \
             INSERT INTO same SELECT * FROM w",
        )
        .expect("prepare");

    // Act
    let copied = ["a", "q"].map(|name| {
        let _ = fixture.rows("DELETE FROM same");
        let execute = format!("EXECUTE stored('{name}')");
        fixture.execute(&execute).expect(&execute);
        read(&fixture, "SELECT x, y FROM same ORDER BY x")
    });

    // Assert
    assert_eq!(copied, [vec![row("a b"), row("b a")], vec![row("b a")]]);
}

#[test]
fn should_copy_a_column_that_the_query_names_as_the_identity() {
    // Arrange
    let fixture = fixture("named_identity");
    let sources = [
        "SELECT * FROM (SELECT x AS id, y AS _id FROM g) s",
        "SELECT s.* FROM (SELECT x AS id, y AS _id FROM g) s",
        "WITH w AS (SELECT x AS id, y AS _id FROM g) SELECT * FROM w",
        "WITH w AS MATERIALIZED (SELECT x AS id, y AS _id FROM g) SELECT u.* FROM w u",
        "WITH w AS (SELECT x AS id, y AS _id FROM g), u AS (SELECT * FROM w) SELECT * FROM u",
        "SELECT * FROM (SELECT x AS id FROM g) i JOIN (SELECT y AS _id FROM g) j ON true",
        "SELECT * FROM (SELECT x AS id, y AS _id FROM g) s UNION SELECT 'a', 'b'",
    ];

    // Act
    let actual = copies(&fixture, &sources, "wide", "SELECT x, y, z FROM wide");

    // Assert
    assert_eq!(actual, all(&sources, "a b -"));
}

#[test]
fn should_keep_a_row_identity_out_of_the_stored_row_of_a_view() {
    // Arrange
    let fixture = fixture("view_row");
    for statement in [
        "CREATE VIEW vv AS SELECT * FROM v",
        "CREATE TABLE docs (doc TEXT)",
    ] {
        fixture.execute(statement).expect(statement);
    }
    let sources = [
        "SELECT q::text FROM v q",
        "SELECT v::text FROM v",
        "SELECT q::text FROM vv q",
        "SELECT q::text FROM v q JOIN k ON k.x = q.x",
        "SELECT '(' || q.x || ',b)' FROM v q WHERE q = ROW('a'::text, 'b'::text)",
    ];

    // Act
    let actual = copies(&fixture, &sources, "docs", "SELECT doc FROM docs");

    // Assert
    assert_eq!(actual, all(&sources, "(a,b)"));
}

#[test]
fn should_keep_a_row_identity_out_of_a_document_of_a_view() {
    // Arrange
    let fixture = fixture("view_document");
    let statements = [
        "CREATE TABLE changed (n INT PRIMARY KEY, doc TEXT, note TEXT)",
        "INSERT INTO changed VALUES (1, 'old', 'old')",
        "CREATE TABLE copied AS SELECT to_jsonb(q)::text AS doc FROM v q",
        "CREATE MATERIALIZED VIEW kept AS SELECT to_jsonb(q)::text AS doc FROM v q",
        "UPDATE changed SET (doc, note) = (SELECT to_jsonb(q)::text, 'new' FROM v q)",
    ];

    // Act
    for statement in statements {
        fixture.execute(statement).expect(statement);
    }

    // Assert
    let document = Some(r#"{"x": "a", "y": "b"}"#.to_owned());
    for relation in ["copied", "kept", "changed"] {
        assert_eq!(
            read(&fixture, &format!("SELECT doc FROM {relation}")),
            [vec![document.clone()]],
            "{relation}"
        );
    }
}
