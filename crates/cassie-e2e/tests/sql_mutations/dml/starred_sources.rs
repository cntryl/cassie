//! A `relation.*` in the derived table that a write reads stands for the
//! columns of that relation, as it does in a `SELECT` (#2460). The expected
//! values are those of PostgreSQL 18.6.

use cassie::types::Value;

use super::support_sql_fixture::{sql_fixture, SqlFixture};

/// `gi` declares an `id`, `g` does not, and the columns of `qc` need quotes.
const SETUP: [&str; 8] = [
    "CREATE TABLE held (id INT PRIMARY KEY, n TEXT)",
    "CREATE TABLE gi (id INT PRIMARY KEY, x TEXT, n INT)",
    "CREATE TABLE g (x TEXT, y INT)",
    "CREATE TABLE copied (c1 INT, c2 TEXT, c3 INT, c4 INT, c5 TEXT, c6 INT)",
    "INSERT INTO gi VALUES (1, 'a', 10), (2, 'b', 20)",
    "INSERT INTO g VALUES ('a', 1), ('b', 3)",
    "CREATE TABLE qc (\"My Col\" TEXT, \"Num\" INT, num INT)",
    "INSERT INTO qc VALUES ('q', 1, 3)",
];

const RESET: [&str; 3] = [
    "DELETE FROM held",
    "DELETE FROM copied",
    "INSERT INTO held VALUES (1, 'a'), (2, 'b'), (3, 'c')",
];

/// Writes that read a derived table with a `relation.*`, with the rows of
/// `held` that they leave.
const DELETES: [(&str, &str); 7] = [
    (
        "DELETE FROM held USING (SELECT gi.*, 'zz' AS f FROM gi) a WHERE held.n = a.f",
        "1|a,2|b,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT gi.*, 3 AS f FROM gi) a WHERE held.id = a.f",
        "1|a,2|b",
    ),
    (
        "DELETE FROM held USING (SELECT gi.*, 'zz' AS f FROM gi) a WHERE held.n = a.x",
        "3|c",
    ),
    (
        "DELETE FROM held USING (SELECT g.*, 'c' AS f FROM g) a WHERE held.n = a.f",
        "1|a,2|b",
    ),
    (
        "DELETE FROM held USING (SELECT g.*, 2 AS f FROM g) a WHERE held.id = a.y",
        "2|b",
    ),
    (
        "DELETE FROM held USING (SELECT gi.x, gi.* FROM gi) a \
         WHERE held.id = a.id AND a.n = 20",
        "1|a,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT gi.*, row_number() OVER (ORDER BY gi.id) AS rn \
         FROM gi) a WHERE held.id = a.rn AND a.rn > 1",
        "1|a,3|c",
    ),
];

const UPDATES: [(&str, &str); 10] = [
    (
        "UPDATE held SET n = a.f FROM (SELECT gi.*, 'new' AS f FROM gi) a WHERE held.id = a.id",
        "1|new,2|new,3|c",
    ),
    (
        "UPDATE held SET n = a.f FROM (SELECT gi.*, 'new' AS f FROM gi WHERE id = 1) a \
         WHERE held.id = 1",
        "1|new,2|b,3|c",
    ),
    (
        "UPDATE held SET n = a.f || a.y FROM (SELECT q.*, 'new' AS f FROM g q) a \
         WHERE held.id = a.y",
        "1|new1,2|b,3|new3",
    ),
    (
        "UPDATE held SET n = a.f FROM (SELECT z.* FROM (SELECT g.*, 'new' AS f FROM g) z) a \
         WHERE held.id = a.y",
        "1|new,2|b,3|new",
    ),
    (
        "UPDATE held SET n = a.f FROM (SELECT * FROM (SELECT gi.*, 'new' AS f FROM gi) z) a \
         WHERE held.id = a.id",
        "1|new,2|new,3|c",
    ),
    (
        "UPDATE held SET n = a.b || a.c FROM (SELECT q.*, 1 AS f FROM gi q(a, b, c)) a \
         WHERE held.id = a.a",
        "1|a10,2|b20,3|c",
    ),
    (
        "UPDATE held SET n = a.f || a.y || a.id \
         FROM (SELECT g.*, gi.*, 'new' AS f FROM g JOIN gi ON gi.x = g.x) a \
         WHERE held.id = a.y",
        "1|new11,2|b,3|new32",
    ),
    (
        "UPDATE held SET n = a.r || a.f FROM (SELECT g.*, 'new' AS f FROM g) a(q, r, f) \
         WHERE held.id = a.r",
        "1|1new,2|b,3|3new",
    ),
    (
        "UPDATE held SET n = a.\"My Col\" || a.num FROM (SELECT qc.*, 'new' AS f FROM qc) a \
         WHERE held.id = a.\"Num\"",
        "1|q3,2|b,3|c",
    ),
    (
        "WITH a AS (SELECT gi.*, 'new' AS f FROM gi) \
         UPDATE held SET n = a.f FROM a WHERE held.id = a.id",
        "1|new,2|new,3|c",
    ),
];

const MERGES: [(&str, &str); 2] = [
    (
        "MERGE INTO held USING (SELECT gi.*, 'new' AS f FROM gi) a ON held.id = a.id \
         WHEN MATCHED THEN UPDATE SET n = a.f",
        "1|new,2|new,3|c",
    ),
    (
        "MERGE INTO held USING (SELECT g.*, 'new' AS f FROM g) a ON held.id = a.y + 1 \
         WHEN MATCHED THEN DELETE \
         WHEN NOT MATCHED THEN INSERT VALUES (a.y + 6, a.f)",
        "1|a,3|c,9|new",
    ),
];

const LATERALS: [(&str, &str); 1] = [(
    "UPDATE held SET n = b.f FROM gi a, \
     LATERAL (SELECT g.*, 'new' || a.n AS f FROM g WHERE g.x = a.x) b WHERE held.id = b.y",
    "1|new10,2|b,3|new20",
)];

/// Writes whose source repeats a column name, with what `RETURNING` hands to
/// the `INSERT`.
const REPEATED: [(&str, &str); 7] = [
    (
        "WITH d AS (UPDATE held SET n = 'new' FROM (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s(i) WHERE held.id = s.i RETURNING s.*) INSERT INTO copied SELECT * FROM d",
        "1|a|10|2|b|20",
    ),
    (
        "WITH s AS (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id), d AS (DELETE FROM held USING s a WHERE held.n = 'c' RETURNING a.*) INSERT INTO copied SELECT * FROM d",
        "1|a|10|2|b|20",
    ),
    (
        "WITH d AS (UPDATE held SET n = 'new' \
         FROM (SELECT gi.*, h.id, h.x FROM gi JOIN gi h ON gi.id < h.id) s(p, q, r, o, m) \
         WHERE held.id = s.p RETURNING s.*) \
         INSERT INTO copied (c1, c2, c3, c4, c5) SELECT * FROM d",
        "1|a|10|2|b|NULL",
    ),
    (
        "WITH d AS (UPDATE held SET n = 'new' \
         FROM (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s \
         WHERE held.id = 1 RETURNING s.*) INSERT INTO copied SELECT * FROM d",
        "1|a|10|2|b|20",
    ),
    (
        "WITH d AS (DELETE FROM held \
         USING (SELECT gi.n, h.n, h.x FROM gi JOIN gi h ON gi.id < h.id) s \
         WHERE held.n = 'c' RETURNING *) \
         INSERT INTO copied (c1, c2, c3, c4, c5) SELECT * FROM d",
        "3|c|10|20|b|NULL",
    ),
    (
        "WITH s AS (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id), \
         d AS (DELETE FROM held USING s WHERE held.n = 'c' RETURNING s.*) \
         INSERT INTO copied SELECT * FROM d",
        "1|a|10|2|b|20",
    ),
    (
        "WITH d AS (MERGE INTO held USING (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s \
         ON held.id = 1 WHEN MATCHED THEN UPDATE SET n = 'new' RETURNING s.*) \
         INSERT INTO copied SELECT * FROM d",
        "1|a|10|2|b|20",
    ),
];

/// Writes that read the declared `id` of a join through a column list, or by its
/// name, beside the hidden row identity of `g` (#2483).
const DECLARED_IDS: [(&str, &str); 12] = [
    (
        "UPDATE held SET n = a.p FROM (SELECT * FROM g JOIN gi USING (x)) a(p, q, r, s) WHERE held.id = 3 AND a.r = 2",
        "1|a,2|b,3|b",
    ),
    (
        "UPDATE held SET n = 'new' FROM (SELECT * FROM g JOIN gi USING (x)) a(p, q, r, s) WHERE held.id = a.r",
        "1|new,2|new,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT * FROM g JOIN gi USING (x)) a(p, q, r, s) WHERE held.id = a.r AND a.r > 1",
        "1|a,3|c",
    ),
    (
        "MERGE INTO held USING (SELECT * FROM g JOIN gi USING (x)) a(p, q, r, s) ON held.id = a.r WHEN MATCHED THEN UPDATE SET n = 'new'",
        "1|new,2|new,3|c",
    ),
    (
        "WITH c AS (SELECT * FROM g JOIN gi USING (x)) UPDATE held SET n = 'new' FROM c a(p, q, r, s) WHERE held.id = a.r",
        "1|new,2|new,3|c",
    ),
    (
        "INSERT INTO held SELECT a.r + 7, a.p FROM (SELECT * FROM g JOIN gi USING (x)) a(p, q, r, s)",
        "1|a,2|b,3|c,8|a,9|b",
    ),
    (
        "UPDATE held SET n = 'new' FROM (SELECT * FROM gi JOIN g USING (x)) a(p, q, r, s) WHERE held.id = a.q",
        "1|new,2|new,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT * FROM gi JOIN g USING (x)) a(p, q, r, s) WHERE held.id = a.q",
        "3|c",
    ),
    (
        "UPDATE held SET n = 'new' FROM (SELECT * FROM g JOIN gi ON gi.x = g.x) a(p, q, r, s, t) WHERE held.id = a.r",
        "1|new,2|new,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT * FROM gi JOIN g ON gi.x = g.x) a(p, q, r, s, t) WHERE held.id = a.p",
        "3|c",
    ),
    (
        "UPDATE held SET n = 'new' FROM (SELECT * FROM g JOIN gi ON gi.x = g.x) a WHERE held.id = a.id",
        "1|new,2|new,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT * FROM gi JOIN g ON gi.x = g.x) a WHERE held.id = a.id",
        "3|c",
    ),
];

/// Writes from a derived table with `t.*` and from a listed `USING` join (#2414).
const REPORTED: [(&str, &str); 6] = [
    (
        "UPDATE held SET n = 'new' FROM (SELECT t.* FROM g t) s WHERE held.n = s.x",
        "1|new,2|new,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT t.* FROM g t) s WHERE held.id = s.y",
        "2|b",
    ),
    (
        "MERGE INTO held USING (SELECT t.* FROM g t) s ON held.id = s.y WHEN MATCHED THEN UPDATE SET n = s.x || '!'",
        "1|a!,2|b,3|b!",
    ),
    (
        "UPDATE held SET n = 'new' FROM (SELECT * FROM g JOIN g k USING (x)) s(x, c1, c2) WHERE held.n = s.x AND s.c1 = 3",
        "1|a,2|new,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT * FROM g JOIN g k USING (x)) s(x, c1, c2) WHERE held.id = s.c2",
        "2|b",
    ),
    (
        "MERGE INTO held USING (SELECT * FROM g JOIN g k USING (x)) s(x, c1, c2) ON held.n = s.x WHEN MATCHED AND s.c1 = 3 THEN DELETE",
        "1|a,3|c",
    ),
];

/// The same in lists that name only some columns, and through further derived
/// tables and `WITH` queries.
const PASSED_ON_IDS: [(&str, &str); 10] = [
    (
        "DELETE FROM held USING (SELECT * FROM g JOIN gi USING (x)) a(p) WHERE held.id = a.id AND a.id > 1",
        "1|a,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT * FROM g JOIN gi USING (x)) a(p, q, r) WHERE held.id = a.r AND a.r > 1",
        "1|a,3|c",
    ),
    (
        "UPDATE held SET n = a.t FROM (SELECT *, 'new' AS f FROM g JOIN gi USING (x)) a(p, q, r, s, t) WHERE held.id = a.r",
        "1|new,2|new,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT * FROM g LEFT JOIN gi USING (x)) a(p, q, r, s) WHERE held.id = a.r AND a.r > 1",
        "1|a,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT * FROM g JOIN g h USING (x) JOIN gi USING (x)) a(p, q, m, r, s) WHERE held.id = a.r AND a.r > 1",
        "1|a,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT * FROM (SELECT * FROM g JOIN gi USING (x)) i) a(p, q, r, s) WHERE held.id = a.r AND a.r > 1",
        "1|a,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT i.* FROM (SELECT * FROM g JOIN gi USING (x)) i) a(p, q, r, s) WHERE held.id = a.r AND a.r > 1",
        "1|a,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT i.* FROM (SELECT * FROM g JOIN gi USING (x)) i(p, q, r, s)) a WHERE held.id = a.r AND a.r > 1",
        "1|a,3|c",
    ),
    (
        "WITH w AS (SELECT * FROM g JOIN gi USING (x)) DELETE FROM held USING (SELECT * FROM w) a(p, q, r, s) WHERE held.id = a.r AND a.r > 1",
        "1|a,3|c",
    ),
    (
        "WITH w AS (SELECT * FROM g JOIN gi USING (x)) DELETE FROM held USING w a(p) WHERE held.id = a.id AND a.id > 1",
        "1|a,3|c",
    ),
];

/// Writes over a source that repeats a name which they do not use.
const UNUSED_REPEATS: [(&str, &str); 8] = [
    (
        "DELETE FROM held USING (SELECT gi.*, gi.* FROM gi) a(l0) WHERE held.id = a.l0",
        "3|c",
    ),
    (
        "UPDATE held SET n = a.q || '!' FROM (SELECT p.*, q.* FROM gi p JOIN gi q ON p.id = q.id) a(i, q) WHERE held.id = a.i",
        "1|a!,2|b!,3|c",
    ),
    (
        "MERGE INTO held USING (SELECT gi.*, gi.* FROM gi) a(l0) ON held.id = a.l0 WHEN MATCHED THEN DELETE",
        "3|c",
    ),
    (
        "DELETE FROM held USING (SELECT id, x, x FROM gi) a(l0) WHERE held.id = a.l0 AND a.l0 = 2",
        "1|a,3|c",
    ),
    (
        "WITH s AS (SELECT gi.*, gi.* FROM gi) DELETE FROM held USING s a WHERE held.n = 'c'",
        "1|a,2|b",
    ),
    (
        "DELETE FROM held USING gi a(x) WHERE held.id * 10 = a.n",
        "3|c",
    ),
    (
        "UPDATE held SET n = b.x || '!' FROM gi a(x) JOIN gi b ON a.n = b.n WHERE held.id = b.id",
        "1|a!,2|b!,3|c",
    ),
    (
        "DELETE FROM held USING (VALUES (1, 2), (3, 4)) v(column2) WHERE held.n = 'b'",
        "1|a,3|c",
    ),
];

/// Subqueries that have a column of their own under a name which the source of
/// the write has twice.
const INNER_NAMES: [(&str, &str); 7] = [
    (
        "DELETE FROM held USING (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s WHERE EXISTS (SELECT 1 FROM g WHERE x = held.n AND y = 1)",
        "2|b,3|c",
    ),
    (
        "WITH c AS (SELECT 'b' AS x) DELETE FROM held USING (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s WHERE EXISTS (SELECT 1 FROM c WHERE x = held.n)",
        "1|a,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s WHERE EXISTS (SELECT 1 FROM g WHERE y = 3 AND EXISTS (SELECT 1 FROM qc WHERE x = held.n))",
        "1|a,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s WHERE EXISTS (WITH c AS (SELECT 'c' AS x) SELECT 1 FROM c WHERE x = held.n)",
        "1|a,2|b",
    ),
    (
        "DELETE FROM held USING (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s WHERE EXISTS (SELECT 1 FROM g, LATERAL (SELECT x AS z FROM qc) q WHERE q.z = held.n AND y = 3)",
        "1|a,3|c",
    ),
    (
        "MERGE INTO held USING (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s ON held.id = 9 WHEN NOT MATCHED THEN INSERT VALUES (7, (SELECT max(x) FROM g))",
        "1|a,2|b,3|c,7|b",
    ),
    (
        "UPDATE held SET n = (SELECT max(x) || 'p' FROM g) FROM (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s WHERE held.id = 3",
        "1|a,2|b,3|bp",
    ),
];

/// Writes that name a column which their source has twice.
const AMBIGUOUS: [&str; 5] = [
    "UPDATE held SET n = s.x FROM (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s",
    "UPDATE held SET n = 'v' FROM (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s \
     WHERE x = 'a'",
    "DELETE FROM held USING (SELECT gi.x, h.x FROM gi JOIN gi h ON gi.id < h.id) s \
     WHERE s.x = 'b'",
    "DELETE FROM held USING (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s RETURNING s.x",
    "MERGE INTO held USING (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s \
     ON held.id = s.id WHEN MATCHED THEN DELETE",
];

/// The same in a subquery, none of whose own relations has the name, and below
/// a table with a partial column list.
const AMBIGUOUS_INSIDE: [&str; 12] = [
    "DELETE FROM held USING (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s WHERE EXISTS (SELECT 1 FROM qc WHERE x = held.n)",
    "UPDATE held SET n = (SELECT x || 'p' FROM qc) FROM (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s WHERE held.id = 3",
    "UPDATE held SET (id, n) = (SELECT 9, x FROM qc) FROM (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s WHERE held.id = 3",
    "MERGE INTO held USING (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s ON held.id = 9 WHEN NOT MATCHED THEN INSERT VALUES (7, (SELECT x FROM qc))",
    "MERGE INTO held USING (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s ON held.id = 1 WHEN MATCHED AND EXISTS (SELECT 1 FROM qc WHERE x = 'a') THEN DELETE",
    "DELETE FROM held USING (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s WHERE held.id = 1 RETURNING (SELECT x FROM qc)",
    "WITH s AS (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) DELETE FROM held USING s WHERE EXISTS (SELECT 1 FROM qc WHERE x = held.n)",
    "DELETE FROM held USING (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s WHERE EXISTS (SELECT 1 FROM (SELECT x AS z FROM qc) q)",
    "DELETE FROM held USING (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s WHERE EXISTS (SELECT 1 FROM g, (SELECT x AS z FROM qc) q WHERE q.z = held.n)",
    "DELETE FROM held USING (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s WHERE EXISTS (SELECT 1 FROM qc WHERE num = 0 UNION ALL SELECT 2 FROM qc WHERE x = held.n)",
    "DELETE FROM held USING (SELECT gi.*, h.* FROM gi JOIN gi h ON gi.id < h.id) s WHERE EXISTS (WITH c AS (SELECT x AS z FROM qc) SELECT 1 FROM c)",
    "DELETE FROM held USING (SELECT p.*, q.* FROM qc p(c0) JOIN qc q(c1) ON p.c0 = q.c1) s WHERE held.id = s.\"Num\"",
];

/// Writes over a `*` of `qc` under a column list that names only its first
/// column. The other columns keep their names, quotes or not.
const PARTLY_LISTED: [(&str, &str); 8] = [
    (
        "DELETE FROM held USING (SELECT p.* FROM qc p(c0)) s WHERE held.id = s.\"Num\"",
        "2|b,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT * FROM qc p(c0)) s WHERE s.\"Num\" = 1 AND held.id = s.num",
        "1|a,2|b",
    ),
    (
        "DELETE FROM held USING (SELECT p.* FROM qc p(c0)) s WHERE held.id IN (SELECT s.\"Num\")",
        "2|b,3|c",
    ),
    (
        "UPDATE held SET n = s.c0 FROM (SELECT p.* FROM qc p(c0)) s WHERE held.id = s.\"Num\"",
        "1|q,2|b,3|c",
    ),
    (
        "UPDATE held SET id = s.\"Num\" + 8 FROM (SELECT p.* FROM qc p(c0)) s WHERE held.id = 3",
        "1|a,2|b,9|c",
    ),
    (
        "MERGE INTO held USING (SELECT p.* FROM qc p(c0)) s ON held.id = s.\"Num\" \
         WHEN MATCHED THEN DELETE",
        "2|b,3|c",
    ),
    (
        "MERGE INTO held USING (SELECT p.* FROM qc p(c0)) s ON held.id = s.num \
         WHEN MATCHED THEN UPDATE SET id = s.\"Num\" + 8",
        "1|a,2|b,9|c",
    ),
    (
        "MERGE INTO held USING (SELECT p.* FROM qc p(c0)) s ON held.id = s.\"Num\" + 8 \
         WHEN NOT MATCHED THEN INSERT VALUES (s.\"Num\" + 8, s.c0)",
        "1|a,2|b,3|c,9|q",
    ),
];

/// The same over the table itself.
const PARTLY_LISTED_TABLES: [(&str, &str); 4] = [
    (
        "DELETE FROM held USING qc p(c0) WHERE held.id = p.\"Num\"",
        "2|b,3|c",
    ),
    (
        "UPDATE held SET n = p.c0 FROM qc p(c0) WHERE held.id = p.\"Num\"",
        "1|q,2|b,3|c",
    ),
    (
        "MERGE INTO held USING qc p(c0) ON held.id = p.\"Num\" WHEN MATCHED THEN DELETE",
        "2|b,3|c",
    ),
    (
        "INSERT INTO held SELECT p.\"Num\" + 8, p.c0 FROM qc p(c0)",
        "1|a,2|b,3|c,9|q",
    ),
];

/// Writes over a `*` of `g`, whose hidden row id is no column of the source: a
/// plain `id` is that of the target.
const PLAIN_IDS: [(&str, &str); 10] = [
    (
        "DELETE FROM held USING (SELECT g.* FROM g) a WHERE id = 1",
        "2|b,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT * FROM g) a WHERE id = 1",
        "2|b,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT g.*, 1 AS f FROM g) a WHERE id = a.y",
        "2|b",
    ),
    (
        "UPDATE held SET n = 'v' || id FROM (SELECT 'f' AS f, g.* FROM g) a WHERE id = a.y",
        "1|v1,2|b,3|v3",
    ),
    (
        "UPDATE held SET n = 'v' FROM (SELECT q.* FROM (SELECT g.* FROM g) q) a WHERE id = a.y",
        "1|v,2|b,3|v",
    ),
    (
        "DELETE FROM held USING (SELECT g.* FROM g UNION ALL SELECT g.* FROM g) a WHERE id = a.y",
        "2|b",
    ),
    (
        "DELETE FROM held USING (SELECT g.*, gi.n FROM g LEFT JOIN gi ON gi.x = g.x) a \
         WHERE id = a.y AND a.n = 20",
        "1|a,2|b",
    ),
    (
        "DELETE FROM held USING (SELECT g.* FROM g) a, (SELECT g.* FROM g) b \
         WHERE id = a.y AND a.y < b.y",
        "2|b,3|c",
    ),
    (
        "MERGE INTO held USING (SELECT g.* FROM g) a ON id = a.y WHEN MATCHED THEN DELETE",
        "2|b",
    ),
    (
        "DELETE FROM held USING (SELECT g.*, 2 AS id FROM g) a WHERE held.id = a.id",
        "1|a,3|c",
    ),
];

/// Writes that read the hidden row id of `g` through such a source.
const HIDDEN_IDS: [&str; 3] = [
    "DELETE FROM held USING (SELECT g.* FROM g) a WHERE held.id::text <> a.id",
    "UPDATE held SET n = a.id FROM (SELECT g.* FROM g) a WHERE held.id = a.y",
    "DELETE FROM held USING (SELECT g.*, 1 AS f FROM g) a WHERE held.id = 1 RETURNING a.id",
];

pub(super) fn text(rows: &[Vec<Value>]) -> String {
    let cell = |value: &Value| match value {
        Value::Null => "NULL".to_owned(),
        Value::Int64(value) => value.to_string(),
        Value::String(value) => value.clone(),
        other => panic!("unexpected cell {other:?}"),
    };
    rows.iter()
        .map(|row| row.iter().map(cell).collect::<Vec<_>>().join("|"))
        .collect::<Vec<_>>()
        .join(",")
}

/// What `read` finds after `write`, or the error of the write.
fn outcome(fixture: &SqlFixture, write: &str, read: &str) -> String {
    for statement in RESET {
        fixture.execute(statement).expect(statement);
    }
    match fixture.execute(write) {
        Ok(_) => text(&fixture.rows(read)),
        Err(error) => error.to_string(),
    }
}

fn outcomes<'sql>(
    label: &str,
    read: &str,
    writes: &[(&'sql str, &str)],
) -> Vec<(&'sql str, String)> {
    let fixture = sql_fixture(label, &SETUP);
    writes
        .iter()
        .map(|(write, _)| (*write, outcome(&fixture, write, read)))
        .collect()
}

/// Whether each write is refused as ambiguous, and the rows it leaves.
fn refusals<'sql>(label: &str, writes: &[&'sql str]) -> Vec<(&'sql str, bool, String)> {
    let fixture = sql_fixture(label, &SETUP);
    let refusal = |write: &&'sql str| {
        for statement in RESET {
            fixture.execute(statement).expect(statement);
        }
        let ambiguous = fixture
            .execute(write)
            .is_err_and(|error| error.to_string().contains("ambiguous"));
        (*write, ambiguous, text(&fixture.rows(HELD)))
    };
    writes.iter().map(refusal).collect()
}

fn expected<'sql>(writes: &[(&'sql str, &str)]) -> Vec<(&'sql str, String)> {
    writes
        .iter()
        .map(|(write, rows)| (*write, (*rows).to_owned()))
        .collect()
}

const HELD: &str = "SELECT id, n FROM held ORDER BY id";

#[test]
fn should_delete_the_rows_that_match_a_starred_derived_table() {
    // Arrange
    let expected = expected(&DELETES);

    // Act
    let found = outcomes("starred-source-delete", HELD, &DELETES);

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_store_the_named_column_of_a_starred_derived_table() {
    // Arrange
    let expected = expected(&UPDATES);

    // Act
    let found = outcomes("starred-source-update", HELD, &UPDATES);

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_merge_the_named_column_of_a_starred_derived_table() {
    // Arrange
    let expected = expected(&MERGES);

    // Act
    let found = outcomes("starred-source-merge", HELD, &MERGES);

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_write_from_a_starred_lateral_table() {
    // Arrange
    let expected = expected(&LATERALS);

    // Act
    let found = outcomes("starred-source-lateral", HELD, &LATERALS);

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_write_by_the_declared_id_of_a_join() {
    // Arrange
    let expected = expected(&DECLARED_IDS);

    // Act
    let found = outcomes("starred-source-declared-id", HELD, &DECLARED_IDS);

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_write_by_a_declared_id_that_a_derived_table_passes_on() {
    // Arrange
    let expected = expected(&PASSED_ON_IDS);

    // Act
    let found = outcomes("starred-source-passed-on", HELD, &PASSED_ON_IDS);

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_write_from_a_source_that_repeats_an_unused_name() {
    // Arrange
    let expected = expected(&UNUSED_REPEATS);

    // Act
    let found = outcomes("starred-source-unused", HELD, &UNUSED_REPEATS);

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_read_the_own_column_of_a_subquery_before_a_repeated_one() {
    // Arrange
    let expected = expected(&INNER_NAMES);

    // Act
    let found = outcomes("starred-source-inner", HELD, &INNER_NAMES);

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_write_from_a_starred_source_with_every_statement() {
    // Arrange
    let expected = expected(&REPORTED);

    // Act
    let found = outcomes("starred-source-reported", HELD, &REPORTED);

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_return_each_column_of_a_source_that_repeats_a_name() {
    // Arrange
    let expected = expected(&REPEATED);

    // Act
    let found = outcomes(
        "starred-source-returning",
        "SELECT * FROM (SELECT c1, c2, c3, c4, c5, c6 FROM copied) c",
        &REPEATED,
    );

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_refuse_a_name_that_the_source_has_twice() {
    // Arrange
    let expected = AMBIGUOUS.map(|write| (write, true, "1|a,2|b,3|c".to_owned()));

    // Act
    let found = refusals("starred-source-ambiguous", &AMBIGUOUS);

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_refuse_a_name_in_a_subquery_that_the_source_has_twice() {
    // Arrange
    let expected = AMBIGUOUS_INSIDE.map(|write| (write, true, "1|a,2|b,3|c".to_owned()));

    // Act
    let found = refusals("starred-source-ambiguous-inside", &AMBIGUOUS_INSIDE);

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_write_from_a_starred_source_below_a_partial_column_list() {
    // Arrange
    let expected = expected(&PARTLY_LISTED);

    // Act
    let found = outcomes("starred-source-partial-list", HELD, &PARTLY_LISTED);

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_write_from_a_table_with_a_partial_column_list() {
    // Arrange
    let expected = expected(&PARTLY_LISTED_TABLES);

    // Act
    let found = outcomes("partly-listed-table", HELD, &PARTLY_LISTED_TABLES);

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_read_a_plain_id_as_that_of_the_target_beside_a_starred_source() {
    // Arrange
    let expected = expected(&PLAIN_IDS);

    // Act
    let found = outcomes("starred-source-plain-id", HELD, &PLAIN_IDS);

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_return_no_hidden_row_id_of_a_starred_source() {
    // Arrange
    let writes = [(
        "WITH d AS (DELETE FROM held USING (SELECT g.* FROM g) a WHERE held.id = 1 AND a.y = 1 \
         RETURNING *) INSERT INTO copied (c1, c2, c5, c6) SELECT * FROM d",
        "1|a|a|1",
    )];
    let expected = expected(&writes);

    // Act
    let found = outcomes(
        "starred-source-returned-id",
        "SELECT c1, c2, c5, c6 FROM copied",
        &writes,
    );

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_refuse_the_hidden_row_id_of_a_starred_source() {
    // Arrange
    let fixture = sql_fixture("starred-source-hidden-id", &SETUP);
    for statement in RESET {
        fixture.execute(statement).expect(statement);
    }

    // Act
    let refused = HIDDEN_IDS.map(|write| (write, fixture.execute(write).is_err()));

    // Assert
    assert_eq!(refused, HIDDEN_IDS.map(|write| (write, true)));
    assert_eq!(text(&fixture.rows(HELD)), "1|a,2|b,3|c");
}

/// Writes over a source with the hidden row id of one table and a declared
/// `id` of another, each with what `HELD` returns after it.
const BOTH_IDS: [(&str, &str); 9] = [
    (
        "DELETE FROM held USING (SELECT 2 AS t, g.*, u.* FROM g, unnest(ARRAY[2]) u(id)) a \
         WHERE held.id = a.t",
        "1|a,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT 2 AS t, v.*, g.* FROM g, (VALUES (2)) v(id)) a \
         WHERE held.id = a.t",
        "1|a,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT 2 AS t, g.*, u.* FROM g, generate_series(1, 2) u(id)) a \
         WHERE held.id = 1",
        "2|b,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT 2 AS t, q.*, r.* FROM (SELECT g.* FROM g) q, \
         (SELECT k.* FROM held k) r) a WHERE held.id = a.t",
        "1|a,3|c",
    ),
    (
        "WITH w AS (SELECT g.* FROM g), z AS (SELECT k.* FROM held k) \
         DELETE FROM held USING (SELECT 2 AS t, w.*, z.* FROM w, z) a WHERE held.id = a.t",
        "1|a,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT g.*, u.* FROM g, unnest(ARRAY[2]) u(id)) a \
         WHERE held.id = a.id",
        "1|a,3|c",
    ),
    (
        "DELETE FROM held USING (SELECT v.*, g.* FROM g, (VALUES (3)) v(id)) a \
         WHERE held.id = a.id",
        "1|a,2|b",
    ),
    (
        "UPDATE held SET n = 'v' || a.id FROM (SELECT g.*, v.* FROM g, (VALUES (3)) v(id)) a \
         WHERE held.id = 1",
        "1|v3,2|b,3|c",
    ),
    (
        "MERGE INTO held USING (SELECT g.*, v.* FROM g, (VALUES (2)) v(id) WHERE g.y = 1) a \
         ON held.id = a.id WHEN MATCHED THEN UPDATE SET n = 'm'",
        "1|a,2|m,3|c",
    ),
];

#[test]
fn should_write_from_a_source_with_a_hidden_id_beside_a_declared_id() {
    // Arrange
    let expected = expected(&BOTH_IDS);

    // Act
    let found = outcomes("starred-source-both-ids", HELD, &BOTH_IDS);

    // Assert
    assert_eq!(found, expected);
}
