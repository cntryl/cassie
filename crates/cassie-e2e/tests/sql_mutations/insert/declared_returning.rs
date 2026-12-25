//! A write that reads a data-changing `WITH` query takes the columns that its
//! `RETURNING` list declares, under the names of the column list (#2347). The
//! hidden row identity of a table without an `id` column is not among them. The
//! expected rows are those of `PostgreSQL` 18.6.

use cassie::types::Value;

use super::support_sql_fixture::{sql_fixture, SqlFixture};

const SETUP: &[&str] = &[
    "CREATE TABLE t (p TEXT, q TEXT)",
    "INSERT INTO t VALUES ('p', 'q')",
    "CREATE TABLE bin (p TEXT, q TEXT)",
    "CREATE TABLE n (id TEXT, q TEXT)",
    "INSERT INTO n VALUES ('i', 'n')",
    "CREATE TABLE g (x TEXT, y TEXT)",
    "INSERT INTO g VALUES ('a', 'b'), ('c', 'd')",
    "CREATE TABLE k (x TEXT, y TEXT)",
    "INSERT INTO k VALUES ('a', 'k')",
    "CREATE TABLE log (p TEXT, q TEXT)",
    "CREATE VIEW v AS SELECT * FROM k",
    "CREATE TABLE two (a TEXT, b TEXT)",
    "CREATE TABLE three (a TEXT, b TEXT, c TEXT)",
    "CREATE TABLE four (a TEXT, b TEXT, c TEXT, d TEXT)",
    "CREATE TABLE six (a TEXT, b TEXT, c TEXT, d TEXT, e TEXT, f TEXT)",
];

/// What each case begins with.
const RESET: &[&str] = &[
    "DELETE FROM two",
    "DELETE FROM three",
    "DELETE FROM four",
    "DELETE FROM six",
    "DELETE FROM bin",
    "INSERT INTO bin VALUES ('p', 'q')",
];

/// A `WITH` list, the query over it, and the one row that it gives.
type Copied = (&'static str, &'static str, &'static str);

/// Lists that name the columns of a data-changing query.
const LISTED: &[Copied] = &[
    (
        "d(a, b) AS (UPDATE t SET q = 'z' RETURNING *)",
        "SELECT * FROM d",
        "p z",
    ),
    (
        "d(a, b) AS (UPDATE t SET q = 'z' RETURNING t.*)",
        "SELECT d.* FROM d",
        "p z",
    ),
    (
        "d(a, b) AS (UPDATE t SET q = 'z' RETURNING *)",
        "SELECT a, b FROM d",
        "p z",
    ),
    (
        "d(a, b) AS (UPDATE t SET q = 'z' RETURNING *)",
        "SELECT * FROM (SELECT * FROM d) s",
        "p z",
    ),
    (
        "d(a, b) AS (UPDATE t SET q = 'z' RETURNING *), w AS (SELECT * FROM d)",
        "SELECT * FROM w",
        "p z",
    ),
    (
        "d(a) AS (UPDATE t SET q = 'z' RETURNING *)",
        "SELECT * FROM d",
        "p z",
    ),
    (
        "d(a) AS (UPDATE t SET q = 'z' RETURNING p, q)",
        "SELECT a, q FROM d",
        "p z",
    ),
    (
        "d(id, b) AS (UPDATE t SET q = 'z' RETURNING *)",
        "SELECT * FROM d",
        "p z",
    ),
    (
        "d(b) AS (UPDATE n SET q = 'z' RETURNING *)",
        "SELECT * FROM d",
        "i z",
    ),
    (
        "d(a, b) AS (DELETE FROM bin RETURNING *)",
        "SELECT * FROM d",
        "p q",
    ),
    (
        "d(a, b) AS (INSERT INTO log VALUES ('l', 'm') RETURNING *)",
        "SELECT * FROM d",
        "l m",
    ),
];

/// Data-changing queries that return the columns of the relation they join.
const JOINED: &[Copied] = &[
    (
        "m AS (UPDATE g SET y = g.y FROM v s WHERE g.x = s.x RETURNING *)",
        "SELECT * FROM m",
        "a b a k",
    ),
    (
        "m AS (UPDATE g SET y = g.y FROM v s WHERE g.x = s.x RETURNING g.*, s.*)",
        "SELECT m.* FROM m",
        "a b a k",
    ),
    (
        "m(c, d, e, f) AS (UPDATE g SET y = g.y FROM v s WHERE g.x = s.x RETURNING *)",
        "SELECT f, e, d, c FROM m",
        "k a b a",
    ),
    (
        "m AS (UPDATE g SET y = g.y FROM v AS s(e, f) WHERE g.x = s.e RETURNING *)",
        "SELECT * FROM m",
        "a b a k",
    ),
    (
        "w AS (SELECT * FROM k), \
         m AS (UPDATE g SET y = g.y FROM w s WHERE g.x = s.x RETURNING *)",
        "SELECT * FROM m",
        "a b a k",
    ),
    (
        "w AS (UPDATE k SET y = 'k' RETURNING *), \
         m AS (UPDATE g SET y = g.y FROM w s WHERE g.x = s.x RETURNING *)",
        "SELECT * FROM m",
        "a b a k",
    ),
    (
        "w(x, z) AS (UPDATE k SET y = 'k' RETURNING *), \
         m AS (UPDATE g SET y = g.y FROM w s WHERE g.x = s.x RETURNING *)",
        "SELECT * FROM m",
        "a b a k",
    ),
    (
        "m AS (UPDATE n SET q = 'n' FROM v s WHERE s.x = 'a' RETURNING *)",
        "SELECT * FROM m",
        "i n a k",
    ),
    (
        "m AS (DELETE FROM bin USING v s WHERE s.x = 'a' RETURNING *)",
        "SELECT * FROM m",
        "p q a k",
    ),
    (
        "m AS (MERGE INTO g USING v s ON g.x = s.x \
         WHEN MATCHED THEN UPDATE SET y = g.y RETURNING *)",
        "SELECT * FROM m",
        "a k a b",
    ),
    (
        "m AS (MERGE INTO n USING v s ON s.x = 'a' \
         WHEN MATCHED THEN UPDATE SET q = 'n' RETURNING *)",
        "SELECT * FROM m",
        "a k i n",
    ),
    // The view passes a hidden `id` on, and `n` declares a column of that name.
    (
        "m AS (UPDATE n SET q = 'n' FROM v s WHERE s.x = 'a' RETURNING s.*, n.*)",
        "SELECT id, q, x, y FROM m",
        "i n a k",
    ),
    (
        "m AS (UPDATE n SET q = 'n' FROM v s WHERE s.x = 'a' RETURNING s.*, n.*)",
        "SELECT z.* FROM m z WHERE z.id = 'i' ORDER BY id",
        "a k i n",
    ),
    (
        "m AS (UPDATE n SET q = 'n' FROM v s WHERE s.x = 'a' RETURNING s.*, n.*)",
        "SELECT * FROM m z(e, f, g, h) WHERE g = 'i'",
        "a k i n",
    ),
    // The query calls a column of its own like the hidden identity of a table.
    (
        "m AS (UPDATE t SET q = 'z' FROM v s WHERE s.x = 'a' RETURNING s.*, t.p AS _id, t.q)",
        "SELECT _id, q, x, y FROM m",
        "p z a k",
    ),
    (
        "m AS (UPDATE t SET q = 'z' FROM k s WHERE s.x = 'a' RETURNING s.*, t.p AS _id, t.q)",
        "SELECT * FROM m",
        "a k p z",
    ),
    (
        "m AS (UPDATE t SET q = 'z' FROM k s WHERE s.x = 'a' RETURNING s.*, t.p AS _id, t.q)",
        "SELECT _id, q, x, y FROM m",
        "p z a k",
    ),
    // The list of the joined relation calls a declared column `id`.
    (
        "m AS (UPDATE t SET q = 'z' FROM k AS s(id) WHERE s.id = 'a' RETURNING s.*, t.*)",
        "SELECT * FROM m",
        "a k p z",
    ),
    (
        "m AS (UPDATE t SET q = 'z' FROM v AS s(e, id) WHERE s.e = 'a' RETURNING *)",
        "SELECT * FROM m",
        "p z a k",
    ),
    (
        "m(c, d, e, f) AS (DELETE FROM bin USING k AS s(id) WHERE s.id = 'a' RETURNING *)",
        "SELECT * FROM m",
        "p q a k",
    ),
    (
        "m AS (UPDATE t SET q = 'z' FROM k AS s(id) WHERE s.id = 'a' RETURNING s.*, t.*)",
        "SELECT id, y, p, q FROM m",
        "a k p z",
    ),
    (
        "m AS (UPDATE t SET q = 'z' FROM k AS s(e, \"ID\") WHERE s.e = 'a' RETURNING s.*, t.*)",
        "SELECT * FROM m",
        "a k p z",
    ),
    (
        "m AS (MERGE INTO t USING k AS s(id) ON s.id = 'a' \
         WHEN MATCHED THEN UPDATE SET q = 'z' RETURNING s.*, t.*)",
        "SELECT * FROM m",
        "a k p z",
    ),
    // The list of the write itself calls one so, beside the hidden one of `*`.
    (
        "m AS (UPDATE t SET q = 'z' RETURNING p AS id, *, 'l' AS o)",
        "SELECT * FROM m",
        "p p z l",
    ),
    (
        "m AS (UPDATE t SET q = 'z' RETURNING 'k' AS id, t.*, 'l' AS o)",
        "SELECT o, q, p, id FROM m",
        "l z p k",
    ),
    (
        "m AS (UPDATE t SET q = 'z' RETURNING p AS \"ID\", *, 'l' AS o)",
        "SELECT * FROM m",
        "p p z l",
    ),
    (
        "m AS (DELETE FROM bin RETURNING 'l' AS o, p AS id, *)",
        "SELECT * FROM m WHERE id = 'p'",
        "l p p q",
    ),
    // The list calls a declared column by the name of the identity.
    (
        "m AS (UPDATE t SET q = 'z' FROM v s WHERE s.x = 'a' RETURNING s.*, q AS _id, p)",
        "SELECT * FROM m",
        "a k z p",
    ),
    (
        "m AS (UPDATE t SET q = 'z' FROM v s WHERE s.x = 'a' RETURNING s.*, q AS _id, p)",
        "SELECT * FROM m AS r(c, d, e, f)",
        "a k z p",
    ),
    (
        "m AS (UPDATE t SET q = 'z' RETURNING p AS id, q AS _id, 'k' AS o, 'l' AS u)",
        "SELECT r.* FROM (SELECT * FROM m) r",
        "p z k l",
    ),
];

/// Writes that read a data-changing query with a column list in another place
/// than the source of an `INSERT`, and the rows of `two` after them.
const READERS: &[(&str, &str)] = &[
    (
        "WITH d(a, b) AS (UPDATE t SET q = 'z' RETURNING *) \
         UPDATE two SET b = d.b FROM d WHERE two.a = d.a",
        "p z, x old",
    ),
    (
        "WITH d(a, b) AS (UPDATE t SET q = 'z' RETURNING *) \
         UPDATE two SET b = (SELECT d.b FROM d WHERE d.a = two.a)",
        "p z, x -",
    ),
    (
        "WITH d(a, b) AS (UPDATE t SET q = 'z' RETURNING *) \
         UPDATE two SET (a, b) = (SELECT * FROM d) WHERE a = 'x'",
        "p old, p z",
    ),
    (
        "WITH d AS (UPDATE t SET q = 'z' RETURNING *) \
         UPDATE two SET (a, b) = (SELECT * FROM d) WHERE a = 'x'",
        "p old, p z",
    ),
    (
        "WITH d AS (UPDATE t SET q = 'z' RETURNING *), w AS (SELECT * FROM d) \
         UPDATE two SET (a, b) = (SELECT * FROM w) WHERE a = 'x'",
        "p old, p z",
    ),
    (
        "WITH m AS (UPDATE n SET q = 'n' FROM v s WHERE s.x = 'a' RETURNING s.*, n.*) \
         UPDATE two SET (a, b) = (SELECT x, id FROM m) WHERE a = 'x'",
        "a i, p old",
    ),
    (
        "WITH m AS (UPDATE n SET q = 'n' FROM v s WHERE s.x = 'a' RETURNING s.*, n.id) \
         UPDATE two SET (a, b) = (SELECT g, e FROM m z(e, f, g)) WHERE a = 'x'",
        "i a, p old",
    ),
    (
        "WITH d(a, b) AS (UPDATE t SET q = 'z' RETURNING *) \
         MERGE INTO two USING d ON two.a = d.a WHEN MATCHED THEN UPDATE SET b = d.b",
        "p z, x old",
    ),
    (
        "WITH d(a, b) AS (UPDATE t SET q = 'z' RETURNING *) \
         INSERT INTO two VALUES ((SELECT a FROM d), (SELECT b FROM d))",
        "p old, p z, x old",
    ),
    (
        "WITH d(a, b) AS (UPDATE t SET q = 'z' RETURNING *) \
         DELETE FROM two USING d WHERE two.a <> d.a",
        "p old",
    ),
];

/// Writes in which a reader of a data-changing query gives its columns a list.
const LISTED_READERS: &[(&str, &str)] = &[
    (
        "WITH m AS (UPDATE t SET q = 'z' FROM v s WHERE s.x = 'a' RETURNING s.*) \
         UPDATE two SET (a, b) = (SELECT z.f, z.e FROM m z(e, f)) WHERE a = 'x'",
        "k a, p old",
    ),
    (
        "WITH m AS (UPDATE t SET q = 'z' FROM v s WHERE s.x = 'a' RETURNING s.*) \
         UPDATE two SET b = (SELECT max(z.e) FROM m z(e, f)) WHERE a = 'x'",
        "p old, x a",
    ),
    (
        "WITH m AS (UPDATE t SET q = 'z' FROM v s WHERE s.x = 'a' RETURNING s.*) \
         UPDATE two SET b = z.f FROM m z(e, f) WHERE two.a = 'x'",
        "p old, x k",
    ),
    (
        "WITH m AS (UPDATE t SET q = 'z' FROM v s WHERE s.x = 'a' RETURNING s.*) \
         MERGE INTO two USING m z(e, f) ON two.a = 'x' \
         WHEN MATCHED THEN UPDATE SET b = z.e",
        "p old, x a",
    ),
    // The view passes a hidden `id` on, and `n` declares a column of that name.
    (
        "WITH m AS (UPDATE n SET q = 'n' FROM v s WHERE s.x = 'a' RETURNING s.*, n.*) \
         UPDATE two SET b = z.g FROM m z(e, f, g, h) WHERE two.a = 'x'",
        "p old, x i",
    ),
    (
        "WITH m AS (UPDATE n SET q = 'n' FROM v s WHERE s.x = 'a' RETURNING n.*, s.*) \
         UPDATE two SET b = z.e FROM m z(e, f, g, h) WHERE two.a = 'x'",
        "p old, x i",
    ),
    (
        "WITH m AS (UPDATE n SET q = 'n' FROM v s WHERE s.x = 'a' RETURNING s.*, n.*) \
         MERGE INTO two USING m z(e, f, g, h) ON two.a = 'x' \
         WHEN MATCHED THEN UPDATE SET b = z.g",
        "p old, x i",
    ),
    (
        "WITH m AS (UPDATE n SET q = 'n' FROM v s WHERE s.x = 'a' RETURNING s.*, n.*) \
         UPDATE two SET b = (SELECT z.g FROM m z(e, f, g, h)) WHERE a = 'x'",
        "p old, x i",
    ),
    (
        "INSERT INTO two VALUES \
         ((SELECT z.g FROM (SELECT s.*, n.* FROM v s, n) z(e, f, g, h)), 'new')",
        "i new, p old, x old",
    ),
    (
        "WITH d AS (UPDATE t SET q = 'z' RETURNING *) \
         DELETE FROM two WHERE a IN (SELECT z.e FROM d z(e, f))",
        "x old",
    ),
    (
        "WITH d AS (UPDATE t SET q = 'z' RETURNING *) \
         INSERT INTO two SELECT p, q FROM d WHERE p IN (SELECT z.e FROM d z(e, f))",
        "p old, p z, x old",
    ),
    (
        "WITH d AS (UPDATE t SET q = 'z' RETURNING *) \
         INSERT INTO two VALUES ((SELECT max(z.e) FROM d z(e, f)), 'new')",
        "p new, p old, x old",
    ),
    (
        "WITH w AS MATERIALIZED (SELECT * FROM v) \
         INSERT INTO two SELECT x, y FROM w WHERE x IN (SELECT z.e FROM w z(e, f))",
        "a k, p old, x old",
    ),
    // The whole row has the column that the list calls `id`.
    (
        "WITH d AS (UPDATE t SET q = 'z' FROM k AS s(id) WHERE s.id = 'a' RETURNING s.*) \
         INSERT INTO two SELECT d::text, 'new' FROM d",
        "(a,k) new, p old, x old",
    ),
    // The `id` of the `RETURNING` list is not the one that `*` hides.
    (
        "WITH d AS (UPDATE t SET q = 'z' RETURNING p AS id, *) \
         INSERT INTO two SELECT id, q FROM d",
        "p old, p z, x old",
    ),
    (
        "WITH d AS (INSERT INTO log VALUES ('n', 'm') RETURNING q AS id, *) \
         INSERT INTO two SELECT id, p FROM d",
        "m n, p old, x old",
    ),
    (
        "WITH d AS (UPDATE t SET q = 'z' RETURNING p AS id, *) \
         UPDATE two SET b = d.q FROM d WHERE two.a = d.id",
        "p z, x old",
    ),
    (
        "WITH d AS (UPDATE t SET q = 'z' RETURNING p AS id, *) \
         DELETE FROM two USING d WHERE two.a = d.id",
        "x old",
    ),
    // A quoted alias keeps its capitals.
    (
        "WITH d AS (UPDATE t SET q = 'z' RETURNING 'k' AS \"Ax\", q AS o) \
         INSERT INTO two VALUES ((SELECT max(\"Ax\") FROM d), 'new')",
        "k new, p old, x old",
    ),
    (
        "WITH d AS (UPDATE t SET q = 'z' RETURNING concat(p, 'k') AS \"ID\", q AS o) \
         INSERT INTO two SELECT \"ID\", o FROM d",
        "p old, pk z, x old",
    ),
];

/// The rows as text, their values set apart by spaces and `-` for a null.
fn read(fixture: &SqlFixture, sql: &str) -> String {
    let cell = |value: &Value| match value {
        Value::Null => "-".to_owned(),
        Value::String(text) => text.clone(),
        other => format!("{other:?}"),
    };
    let rows = fixture.rows(sql);
    let rows = rows.iter().map(|row| {
        let cells = row.iter().map(cell).collect::<Vec<_>>();
        cells.join(" ")
    });
    rows.collect::<Vec<_>>().join(", ")
}

fn begin(fixture: &SqlFixture) {
    for statement in RESET {
        fixture.execute(statement).expect(statement);
    }
}

type Outcome = Result<String, String>;

/// What each of `cases` stores in `table`, which has the columns `columns`.
fn stored(
    fixture: &SqlFixture,
    cases: &[Copied],
    (table, columns): (&str, &str),
) -> Vec<(String, Outcome)> {
    let mut outcomes = Vec::new();
    for (list, query, _) in cases {
        begin(fixture);
        let write = format!("WITH {list} INSERT INTO {table} {query}");
        let outcome = fixture
            .execute(&write)
            .map(|_| read(fixture, &format!("SELECT {columns} FROM {table}")))
            .map_err(|error| error.to_string());
        outcomes.push((write, outcome));
    }
    outcomes
}

/// The rows of `cases` in `table`, followed by a null for each further column.
fn expected(cases: &[Copied], table: &str, nulls: &str) -> Vec<(String, Outcome)> {
    let write = |(list, query, row): &Copied| {
        let write = format!("WITH {list} INSERT INTO {table} {query}");
        (write, Ok(format!("{row}{nulls}")))
    };
    cases.iter().map(write).collect()
}

#[test]
fn should_keep_the_unlisted_returning_column_in_a_short_with_list() {
    // Arrange
    let fixture = sql_fixture("declared_returning_short_list", SETUP);

    // Act
    let rows =
        fixture.rows("WITH d(a) AS (UPDATE t SET q = 'z' RETURNING p, q) SELECT q, a FROM d");

    // Assert
    assert_eq!(
        rows,
        [[Value::String("z".into()), Value::String("p".into())]]
    );
}

#[test]
fn should_name_the_returned_columns_by_the_list_of_the_with_query() {
    // Arrange
    let fixture = sql_fixture("declared_returning_listed", SETUP);

    // Act
    let actual = stored(&fixture, LISTED, ("two", "a, b"));

    // Assert
    assert_eq!(actual, expected(LISTED, "two", ""));
}

#[test]
fn should_name_the_returned_columns_by_the_list_for_a_wider_table() {
    // Arrange
    let fixture = sql_fixture("declared_returning_listed_wide", SETUP);

    // Act
    let actual = stored(&fixture, LISTED, ("three", "a, b, c"));

    // Assert
    assert_eq!(actual, expected(LISTED, "three", " -"));
}

#[test]
fn should_copy_the_declared_columns_of_a_view_that_a_write_joins() {
    // Arrange
    let fixture = sql_fixture("declared_returning_joined", SETUP);

    // Act
    let actual = stored(&fixture, JOINED, ("four", "a, b, c, d"));

    // Assert
    assert_eq!(actual, expected(JOINED, "four", ""));
}

#[test]
fn should_copy_the_declared_columns_of_a_joined_view_into_a_wider_table() {
    // Arrange
    let fixture = sql_fixture("declared_returning_joined_wide", SETUP);

    // Act
    let actual = stored(&fixture, JOINED, ("six", "a, b, c, d, e, f"));

    // Assert
    assert_eq!(actual, expected(JOINED, "six", " - -"));
}

/// What each of `writes` leaves in `two`, which has two rows before.
fn written<'a>(fixture: &SqlFixture, writes: &[(&'a str, &str)]) -> Vec<(&'a str, Outcome)> {
    let mut outcomes = Vec::new();
    for (write, _) in writes {
        begin(fixture);
        fixture
            .execute("INSERT INTO two VALUES ('p', 'old'), ('x', 'old')")
            .expect("rows to change");
        let outcome = fixture
            .execute(write)
            .map(|_| read(fixture, "SELECT a, b FROM two ORDER BY a, b"))
            .map_err(|error| error.to_string());
        outcomes.push((*write, outcome));
    }
    outcomes
}

/// The rows that each of `writes` names.
fn left<'a>(writes: &[(&'a str, &str)]) -> Vec<(&'a str, Outcome)> {
    let left = writes
        .iter()
        .map(|(write, rows)| (*write, Ok((*rows).to_owned())));
    left.collect()
}

#[test]
fn should_give_every_write_the_columns_that_the_list_names() {
    // Arrange
    let fixture = sql_fixture("declared_returning_readers", SETUP);

    // Act
    let actual = written(&fixture, READERS);

    // Assert
    assert_eq!(actual, left(READERS));
}

#[test]
fn should_name_the_declared_columns_by_the_list_of_a_reader() {
    // Arrange
    let fixture = sql_fixture("declared_returning_listed_readers", SETUP);

    // Act
    let actual = written(&fixture, LISTED_READERS);

    // Assert
    assert_eq!(actual, left(LISTED_READERS));
}

#[test]
fn should_read_the_returned_columns_under_two_lists_of_names() {
    // Arrange
    let fixture = sql_fixture("declared_returning_two_lists", SETUP);
    let queries = [
        "WITH e(c, d, f, h) AS (UPDATE n SET q = 'z' FROM k AS s(id) WHERE s.id = 'a' \
         RETURNING *) SELECT * FROM e",
        "WITH e(c, d, f, h) AS (UPDATE t SET q = 'z' FROM k AS s(id) WHERE s.id = 'a' \
         RETURNING *) SELECT * FROM e",
    ];

    // Act
    let rows = queries.map(|query| read(&fixture, query));

    // Assert
    assert_eq!(rows, ["i z a k", "p z a k"]);
}

#[test]
fn should_refuse_an_id_that_the_returned_columns_do_not_declare() {
    // Arrange
    let fixture = sql_fixture("declared_returning_undeclared_id", SETUP);
    let writes = [
        "WITH d AS (UPDATE t SET q = 'z' FROM v s WHERE s.x = 'a' RETURNING s.*) \
         INSERT INTO two SELECT id, x FROM d",
        "WITH d AS (UPDATE t SET q = 'z' FROM v s WHERE s.x = 'a' RETURNING s.*) \
         INSERT INTO two SELECT e.id, e.x FROM d e",
        "WITH d AS (UPDATE t SET q = 'z' FROM v s WHERE s.x = 'a' RETURNING s.*) \
         INSERT INTO two SELECT _id, x FROM d",
        "WITH d AS (UPDATE t SET q = 'z' FROM v s WHERE s.x = 'a' RETURNING s.*) \
         INSERT INTO two SELECT e._id, e.x FROM d e",
        "WITH d AS (UPDATE t SET q = 'z' FROM v s WHERE s.x = 'a' RETURNING s.*) \
         INSERT INTO two VALUES ((SELECT max(_id) FROM d), 'l')",
        "WITH d AS (UPDATE t SET q = 'z' FROM (SELECT * FROM k) s WHERE s.x = 'a' \
         RETURNING s.*, t.*) INSERT INTO two SELECT _id, x FROM d",
        "WITH d AS (UPDATE t SET q = 'z' FROM v s WHERE s.x = 'a' RETURNING s.*, q AS _id) \
         INSERT INTO two SELECT id, x FROM d",
        "WITH d AS (UPDATE t SET q = 'z' FROM v s WHERE s.x = 'a' RETURNING s.*, q AS _id) \
         INSERT INTO two SELECT e.id, e.x FROM d e",
        "WITH d AS (UPDATE t SET q = 'z' RETURNING *) INSERT INTO two SELECT id, p FROM d",
        "WITH d AS (UPDATE t SET q = 'z' RETURNING *) INSERT INTO two SELECT d.id, p FROM d",
        "WITH d(a, b) AS (UPDATE t SET q = 'z' RETURNING *) INSERT INTO two SELECT id, a FROM d",
    ];

    // Act
    let refused = writes.map(|write| (write, fixture.execute(write).is_err()));

    // Assert
    assert_eq!(refused, writes.map(|write| (write, true)));
    assert_eq!(read(&fixture, "SELECT a, b FROM two"), "");
}
