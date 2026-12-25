//! A name in a subquery of a write belongs to the closest query whose `FROM`
//! has its relation. When that relation lacks the column, the statement is
//! refused; the row being written is not asked for it.

use cassie::types::Value;

use super::support_sql_fixture::{sql_fixture, SqlFixture};

const SETUP: &[&str] = &[
    "CREATE TABLE held (c1 TEXT, c2 TEXT)",
    "INSERT INTO held VALUES ('a', 'b')",
    "CREATE TABLE src (x TEXT, y INT)",
    "INSERT INTO src VALUES ('sx', 1)",
    "CREATE TABLE keyed (k INT PRIMARY KEY, c1 TEXT, c2 TEXT)",
    "INSERT INTO keyed VALUES (1, 'a', 'b')",
    "CREATE TABLE named (id TEXT PRIMARY KEY, c1 TEXT, c2 TEXT)",
    "INSERT INTO named VALUES ('n', 'a', 'b')",
];

/// The statements that are not refused with `state`, with what happened, and
/// `held`, `keyed` and `named` after all of them.
fn unlike(
    fixture: &SqlFixture,
    state: &str,
    statements: &[String],
) -> (Vec<String>, Vec<Vec<Value>>) {
    let other = statements
        .iter()
        .filter_map(|sql| match fixture.execute(sql) {
            Ok(_) => Some(format!("ran: {sql}")),
            Err(error) if error.sql_state() == state => None,
            Err(error) => Some(format!("{} {error}: {sql}", error.sql_state())),
        })
        .collect();
    let stored = ["held", "keyed", "named"]
        .iter()
        .flat_map(|table| fixture.rows(&format!("SELECT c1, c2 FROM {table}")))
        .collect();
    (other, stored)
}

fn as_seeded() -> Vec<Vec<Value>> {
    vec![vec![Value::String("a".into()), Value::String("b".into())]; 3]
}

/// Writes that assign the result of each query to both columns of `held`.
fn row_assignments(queries: &[&str]) -> Vec<String> {
    queries
        .iter()
        .map(|query| format!("UPDATE held SET (c1, c2) = ({query})"))
        .collect()
}

fn owned(statements: &[&str]) -> Vec<String> {
    statements.iter().map(|sql| (*sql).to_owned()).collect()
}

#[test]
fn should_refuse_a_column_that_a_relation_of_a_row_subquery_lacks() {
    // Arrange
    let fixture = sql_fixture("row-own-names", SETUP);
    let mut statements = row_assignments(&[
        "SELECT z.c2, 'n' FROM (SELECT x FROM src) z",
        "SELECT z.c2, 'n' FROM src z WHERE EXISTS (SELECT 1)",
        "SELECT src.c2, 'n' FROM src WHERE EXISTS (SELECT 1)",
        "SELECT z.c2, 'n' FROM (VALUES ('v')) z(x) WHERE EXISTS (SELECT 1)",
        "SELECT z.c2, 'n' FROM generate_series(1, 1) z WHERE EXISTS (SELECT 1)",
        r#"SELECT "Z".c2, 'n' FROM (SELECT x FROM src) "Z""#,
        "WITH z AS (SELECT x FROM src) SELECT z.c2, 'n' FROM z",
        "WITH q AS (SELECT x FROM src) SELECT z.c2, 'n' FROM q z",
        "SELECT z.c2, 'n' FROM src s JOIN (SELECT x FROM src) z ON true",
        "SELECT z.x, 'n' FROM (SELECT x FROM src) z WHERE z.c2 = 'b'",
        "SELECT z.x, 'n' FROM (SELECT x FROM src) z ORDER BY z.c2",
        "SELECT max(z.x), 'n' FROM (SELECT x FROM src) z GROUP BY z.c2",
        "SELECT max(z.x), 'n' FROM (SELECT x FROM src) z HAVING max(z.c2) = 'b'",
        "SELECT max(z.c2), held.c1 FROM (SELECT x FROM src) z",
        "SELECT held.c2, 'n' FROM (SELECT x FROM src) held",
        "SELECT held.c2, 'n' FROM src held WHERE EXISTS (SELECT 1)",
        "SELECT (SELECT z.c2 FROM src q), 'n' FROM (SELECT x FROM src) z",
        "SELECT (SELECT z.c2 FROM src q), 'n' FROM (SELECT x FROM src WHERE false) z",
        "SELECT (SELECT held.c2 FROM src q), 'n' FROM (SELECT x FROM src) held",
        "SELECT (SELECT held.c2 FROM (SELECT x FROM src) held), 'n' FROM src z",
        "SELECT x, 'n' FROM src z WHERE EXISTS (SELECT 1 FROM src q WHERE z.c2 = 'b')",
    ]);
    statements.extend(owned(&[
        "UPDATE held SET (c1, c2) = (SELECT z.c2, 'n' FROM (SELECT x FROM src) z) WHERE false",
        "WITH z AS (SELECT x FROM src) UPDATE held SET (c1, c2) = (SELECT z.c2, 'n' FROM z WHERE EXISTS (SELECT 1))",
        "UPDATE held AS h SET (c1, c2) = (SELECT h.c2, 'n' FROM (SELECT x FROM src) h)",
        "UPDATE held SET (c1, c2) = (SELECT (SELECT held.c2 FROM src q), k.c1 FROM (SELECT x FROM src WHERE x IN (SELECT x FROM src)) held) FROM keyed k",
    ]));

    // Act
    let (other, stored) = unlike(&fixture, "42703", &statements);

    // Assert
    assert_eq!(other, Vec::<String>::new());
    assert_eq!(stored, as_seeded());
}

#[test]
fn should_refuse_a_column_of_an_own_relation_beside_another_source() {
    // Arrange
    let fixture = sql_fixture("row-own-names-joined", SETUP);
    let statements = owned(&[
        "UPDATE held SET (c1, c2) = (SELECT z.c2, 'n' FROM (SELECT x FROM src) z) FROM src",
        "UPDATE held SET (c1, c2) = (SELECT z.y, 'n' FROM (SELECT x FROM src) z) FROM src",
        "UPDATE held SET (c1, c2) = (SELECT src.y, 'n' FROM (SELECT x FROM src) src) FROM src",
        "MERGE INTO keyed USING src ON keyed.k = src.y WHEN MATCHED THEN UPDATE SET (c1, c2) = (SELECT z.c2, 'n' FROM (SELECT x FROM src) z)",
        "MERGE INTO keyed USING src ON keyed.k = src.y WHEN MATCHED THEN UPDATE SET (c1, c2) = (SELECT z.y, 'n' FROM (SELECT x FROM src) z)",
        "MERGE INTO keyed USING src ON keyed.k = src.y WHEN MATCHED THEN UPDATE SET (c1, c2) = (WITH z AS (SELECT x FROM src) SELECT z.c2, 'n' FROM z)",
        "MERGE INTO keyed USING src ON keyed.k = src.y WHEN MATCHED THEN UPDATE SET (c1, c2) = (SELECT (SELECT keyed.c2 FROM src q), 'n' FROM (SELECT x FROM src) keyed)",
        "INSERT INTO keyed VALUES (1, 'e', 'f') ON CONFLICT (k) DO UPDATE SET (c1, c2) = (SELECT z.c2, 'n' FROM (SELECT x FROM src) z)",
        "INSERT INTO keyed VALUES (1, 'e', 'f') ON CONFLICT (k) DO UPDATE SET (c1, c2) = (WITH z AS (SELECT x FROM src) SELECT z.c2, 'n' FROM z)",
        "INSERT INTO keyed VALUES (1, 'e', 'f') ON CONFLICT (k) DO UPDATE SET (c1, c2) = (SELECT excluded.c2, 'n' FROM (SELECT x FROM src) excluded)",
        "INSERT INTO keyed VALUES (1, 'e', 'f') ON CONFLICT (k) DO UPDATE SET (c1, c2) = (SELECT (SELECT excluded.c2 FROM src q), 'n' FROM (SELECT x FROM src) excluded)",
    ]);

    // Act
    let (other, stored) = unlike(&fixture, "42703", &statements);

    // Assert
    assert_eq!(other, Vec::<String>::new());
    assert_eq!(stored, as_seeded());
}

#[test]
fn should_refuse_the_hidden_row_id_in_a_row_subquery_with_a_query_inside() {
    // Arrange
    let fixture = sql_fixture("row-own-names-identity", SETUP);
    let mut statements = row_assignments(&[
        "SELECT z.id, 'n' FROM (SELECT x FROM src) z",
        "SELECT z._id, 'n' FROM (SELECT x FROM src) z",
        "SELECT id, 'n' FROM (SELECT x FROM src) z",
        "SELECT _id, 'n' FROM (SELECT x FROM src) z",
        "SELECT max(id), 'n' FROM (SELECT x FROM src) z",
        "SELECT z.x, 'n' FROM (SELECT x FROM src) z WHERE id IS NOT NULL",
        "WITH z AS (SELECT x FROM src) SELECT id, 'n' FROM z",
    ]);
    statements.extend(owned(&[
        "UPDATE held SET (c1, c2) = (SELECT id, 'n' FROM (SELECT x FROM src) z) FROM src",
        "UPDATE held SET (c1, c2) = (SELECT id, k.c1 FROM (SELECT x FROM src WHERE x IN (SELECT x FROM src)) z) FROM keyed k",
        "UPDATE named SET (c1, c2) = (SELECT z.id, 'n' FROM (SELECT x FROM src) z)",
        "UPDATE named SET (c1, c2) = (SELECT _id, 'n' FROM (SELECT x FROM src) z)",
        "MERGE INTO keyed USING src ON keyed.k = src.y WHEN MATCHED THEN UPDATE SET (c1, c2) = (SELECT id, 'n' FROM (SELECT x FROM src) z)",
        "MERGE INTO keyed USING src ON keyed.k = src.y WHEN MATCHED THEN UPDATE SET (c1, c2) = (SELECT z.id, 'n' FROM (SELECT x FROM src) z)",
        "INSERT INTO keyed VALUES (1, 'e', 'f') ON CONFLICT (k) DO UPDATE SET (c1, c2) = (SELECT id, 'n' FROM (SELECT x FROM src) z)",
        "INSERT INTO keyed VALUES (1, 'e', 'f') ON CONFLICT (k) DO UPDATE SET (c1, c2) = (SELECT _id, 'n' FROM (SELECT x FROM src) z)",
        "INSERT INTO keyed VALUES (1, 'e', 'f') ON CONFLICT (k) DO UPDATE SET (c1, c2) = (SELECT z.id, 'n' FROM (SELECT x FROM src) z)",
    ]));

    // Act
    let (other, stored) = unlike(&fixture, "42703", &statements);

    // Assert
    assert_eq!(other, Vec::<String>::new());
    assert_eq!(stored, as_seeded());
}

#[test]
fn should_refuse_an_ambiguous_column_of_a_row_subquery() {
    // Arrange
    let fixture = sql_fixture("row-own-names-ambiguous", SETUP);
    let mut statements = row_assignments(&[
        "SELECT c1, 'n' FROM (SELECT x AS c1, x AS c1 FROM src) z",
        "SELECT z.c1, 'n' FROM (SELECT x AS c1, x AS c1 FROM src) z",
        "SELECT c1, 'n' FROM (SELECT x AS c1 FROM src) z, (SELECT x AS c1 FROM src) w",
    ]);
    statements.extend(owned(&[
        "WITH d AS (UPDATE named SET c1 = 'm' FROM (SELECT id FROM named) s WHERE s.id = named.id RETURNING *) UPDATE held SET (c1, c2) = (SELECT id, 'n' FROM d)",
        "WITH d AS (UPDATE named SET c1 = 'm' FROM (SELECT id FROM named) s WHERE s.id = named.id RETURNING s.*, named.id) UPDATE held SET (c1, c2) = (SELECT z.id, 'n' FROM d z)",
        "UPDATE held SET c1 = (SELECT c1 FROM (SELECT x AS c1 FROM src) z, (SELECT x AS c1 FROM src) w)",
        "MERGE INTO keyed USING src ON keyed.k = src.y WHEN MATCHED THEN UPDATE SET (c1, c2) = (SELECT z.c1, 'n' FROM (SELECT x AS c1, x AS c1 FROM src) z)",
        "INSERT INTO keyed VALUES (1, 'e', 'f') ON CONFLICT (k) DO UPDATE SET (c1, c2) = (SELECT z.c1, 'n' FROM (SELECT x AS c1, x AS c1 FROM src) z)",
    ]));

    // Act
    let (other, stored) = unlike(&fixture, "42702", &statements);

    // Assert
    assert_eq!(other, Vec::<String>::new());
    assert_eq!(stored, as_seeded());
}

#[test]
fn should_refuse_a_relation_that_neither_a_row_subquery_nor_the_write_has() {
    // Arrange
    let fixture = sql_fixture("row-own-names-missing", SETUP);
    let statements = owned(&[
        "UPDATE held SET (c1, c2) = (SELECT w.c2, 'n' FROM (SELECT x FROM src) z)",
        "UPDATE held AS h SET (c1, c2) = (SELECT held.c2, 'n' FROM (SELECT x FROM src) z)",
        "UPDATE held SET (c1, c2) = (SELECT w.c2, k.c1 FROM (SELECT x FROM src) z) FROM keyed k",
        "MERGE INTO keyed USING src ON keyed.k = src.y WHEN MATCHED THEN UPDATE SET (c1, c2) = (SELECT w.c2, 'n' FROM (SELECT x FROM src) z)",
    ]);

    // Act
    let (other, stored) = unlike(&fixture, "42P01", &statements);

    // Assert
    assert_eq!(other, Vec::<String>::new());
    assert_eq!(stored, as_seeded());
}

#[test]
fn should_refuse_a_column_of_an_own_relation_in_every_other_subquery_of_a_write() {
    // Arrange
    let fixture = sql_fixture("own-names-in-writes", SETUP);
    let statements = owned(&[
        "UPDATE held SET c1 = (SELECT held.c2 FROM (SELECT x FROM src) held)",
        "UPDATE held SET c1 = (SELECT held.c2 FROM src held)",
        "UPDATE held SET c1 = (SELECT held.c1 || z.c2 FROM (SELECT x FROM src) z)",
        "UPDATE held SET c1 = (SELECT (SELECT held.c2 FROM src q) FROM (SELECT x FROM src) held)",
        "UPDATE held SET c1 = 'n' WHERE EXISTS (SELECT 1 FROM src held WHERE held.c2 = 'b')",
        "DELETE FROM held WHERE EXISTS (SELECT 1 FROM src held WHERE held.c2 = 'b')",
        "MERGE INTO keyed USING src ON keyed.k = src.y WHEN MATCHED THEN UPDATE SET c1 = (SELECT keyed.c2 FROM (SELECT x FROM src) keyed)",
        "MERGE INTO keyed USING src ON keyed.k = src.y WHEN MATCHED THEN UPDATE SET c1 = (SELECT keyed.c1 || z.c2 FROM (SELECT x FROM src) z)",
        "INSERT INTO keyed VALUES (1, 'e', 'f') ON CONFLICT (k) DO UPDATE SET c1 = (SELECT excluded.c2 FROM (SELECT x FROM src) excluded)",
        "INSERT INTO keyed VALUES (1, 'e', 'f') ON CONFLICT (k) DO UPDATE SET c1 = (SELECT keyed.c1 || z.c2 FROM (SELECT x FROM src) z)",
    ]);

    // Act
    let (other, stored) = unlike(&fixture, "42703", &statements);

    // Assert
    assert_eq!(other, Vec::<String>::new());
    assert_eq!(stored, as_seeded());
}

#[test]
fn should_keep_reading_the_written_row_beside_the_relations_of_a_row_subquery() {
    // Arrange
    let cases = [
        (
            "UPDATE held SET (c1, c2) = (SELECT held.c2, z.x FROM (SELECT x FROM src) z) RETURNING c1, c2",
            ["b", "sx"],
        ),
        (
            "UPDATE held SET (c1, c2) = (SELECT c2, z.x FROM (SELECT x FROM src) z) RETURNING c1, c2",
            ["b", "sx"],
        ),
        (
            "UPDATE held AS h SET (c1, c2) = (SELECT h.c2, z.x FROM (SELECT x FROM src) z) RETURNING c1, c2",
            ["b", "sx"],
        ),
        (
            "UPDATE held SET (c1, c2) = (SELECT public.held.c2, held.x FROM (SELECT x FROM src) held) RETURNING c1, c2",
            ["b", "sx"],
        ),
        (
            "UPDATE held SET (c1, c2) = (SELECT (SELECT held.c2 FROM src q), z.x FROM (SELECT x FROM src) z) RETURNING c1, c2",
            ["b", "sx"],
        ),
        (
            "UPDATE held SET (c1, c2) = (SELECT (SELECT z.x FROM src q), c2 FROM (SELECT x FROM src) z) RETURNING c1, c2",
            ["sx", "b"],
        ),
        (
            "UPDATE held SET (c1, c2) = (SELECT held.c1, held.c2 FROM (SELECT 'x' AS c1, 'y' AS c2) held) RETURNING c1, c2",
            ["x", "y"],
        ),
        (
            "UPDATE held SET (c1, c2) = (SELECT z.x AS id, 'n' FROM (SELECT x FROM src) z ORDER BY id) RETURNING c1, c2",
            ["sx", "n"],
        ),
        (
            "UPDATE held SET (c1, c2) = (SELECT z.x AS c1, 'n' FROM (SELECT x, x AS c1 FROM src) z, (SELECT x AS c1 FROM src) w ORDER BY c1) RETURNING c1, c2",
            ["sx", "n"],
        ),
        (
            "UPDATE held SET (c1, c2) = (SELECT src.y, z.x FROM (SELECT x FROM src) z) FROM src RETURNING c1, c2",
            ["1", "sx"],
        ),
        (
            "UPDATE held SET (c1, c2) = (SELECT id, z.x FROM (SELECT x FROM src) z) FROM named RETURNING held.c1, held.c2",
            ["n", "sx"],
        ),
        (
            "UPDATE named SET (c1, c2) = (SELECT id, z.x FROM (SELECT x FROM src) z) RETURNING c1, c2",
            ["n", "sx"],
        ),
        (
            "UPDATE held SET (c1, c2) = (SELECT x, c2 FROM (SELECT x FROM src) z JOIN (SELECT x, y FROM src) w USING (x)) RETURNING c1, c2",
            ["sx", "b"],
        ),
        (
            "UPDATE held SET (c1, c2) = (SELECT DISTINCT ON (x) x AS c1, c2 FROM (SELECT x FROM src) z ORDER BY x) RETURNING c1, c2",
            ["sx", "b"],
        ),
        (
            "UPDATE held SET (c1, c2) = (SELECT held.c2, count(*) FROM (SELECT x FROM src) z GROUP BY held.c2) RETURNING c1, c2",
            ["b", "1"],
        ),
        (
            "MERGE INTO keyed USING src ON keyed.k = src.y WHEN MATCHED THEN UPDATE SET (c1, c2) = (SELECT keyed.c2, src.y FROM (SELECT x FROM src) z) RETURNING c1, c2",
            ["b", "1"],
        ),
        (
            "INSERT INTO keyed VALUES (1, 'e', 'f') ON CONFLICT (k) DO UPDATE SET (c1, c2) = (SELECT keyed.c2, excluded.c2 FROM (SELECT x FROM src) z) RETURNING c1, c2",
            ["b", "f"],
        ),
    ];

    // Act
    let returned = cases.map(|(sql, _)| {
        let fixture = sql_fixture("row-own-names-controls", SETUP);
        (sql, fixture.rows(sql))
    });

    // Assert
    let expected = cases.map(|(sql, [first, second])| {
        let row = vec![Value::String(first.into()), Value::String(second.into())];
        (sql, vec![row])
    });
    assert_eq!(returned, expected);
}
