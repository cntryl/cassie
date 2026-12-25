//! `ARRAY[...]` in a write with an element whose type the binder does not know for
//! certain: a subquery, or a column of a derived table or a `WITH` query (#2448).
//! All expected values are those of `PostgreSQL` 18.6.

use super::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

fn targets(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE s (k INT, t TEXT, v NUMERIC, f FLOAT8)",
            "INSERT INTO s VALUES (1, 'ab', 2.50, 1.5)",
            "CREATE TABLE l (n INT PRIMARY KEY, z INT)",
            "INSERT INTO l VALUES (3, 0)",
            "CREATE TABLE w (n INT PRIMARY KEY, z INT, t TEXT, c3 CHAR(3), ta TEXT[], \
             va VARCHAR(9)[], na NUMERIC[])",
        ],
    )
}

/// The text of `column` in the last row of `w`, which starts with one row, or the
/// state of the error of `write`.
fn stored(fixture: &SqlFixture, write: &str, column: &str) -> String {
    for sql in [
        "DELETE FROM w",
        "INSERT INTO w (n, t, c3) VALUES (1, 'q', 'z')",
    ] {
        fixture.execute(sql).expect("start with one row");
    }
    if let Err(error) = fixture.execute(write) {
        return format!("error {}", error.sql_state());
    }
    let query = format!("SELECT {column}::text FROM w ORDER BY n DESC LIMIT 1");
    match &fixture.rows(&query)[0][0] {
        Value::String(text) => text.clone(),
        other => format!("{other:?}"),
    }
}

/// What each write stores in the columns `ta` and `va`, which `{c}` stands for.
fn stored_as_text<const N: usize>(
    fixture: &SqlFixture,
    writes: [(&'static str, &'static str); N],
) -> [(&'static str, [String; 2]); N] {
    writes.map(|(write, _)| {
        let columns = ["ta", "va"];
        (
            write,
            columns.map(|column| stored(fixture, &write.replace("{c}", column), column)),
        )
    })
}

fn expected<const N: usize>(
    writes: [(&'static str, &'static str); N],
) -> [(&'static str, [String; 2]); N] {
    writes.map(|(write, value)| (write, [value.to_owned(), value.to_owned()]))
}

#[test]
fn should_store_a_char_value_without_its_blanks_beside_a_text_of_a_query() {
    // Arrange
    let fixture = targets("array-uncertain-char");
    let writes = [
        (
            "UPDATE w SET {c} = ARRAY[(SELECT max(t) FROM s), c3] WHERE n = 1",
            "{ab,z}",
        ),
        (
            "UPDATE w SET {c} = ARRAY[c3, (SELECT max(t) FROM s)] WHERE n = 1",
            "{z,ab}",
        ),
        (
            "UPDATE w SET {c} = ARRAY[q.t, w.c3] FROM (SELECT k, t FROM s) q WHERE q.k = w.n",
            "{ab,z}",
        ),
        (
            "WITH q AS (SELECT k, t FROM s) \
             UPDATE w SET {c} = ARRAY[w.c3, q.t] FROM q WHERE q.k = w.n",
            "{z,ab}",
        ),
        (
            "MERGE INTO w USING (SELECT k, t FROM s) q ON q.k = w.n \
             WHEN MATCHED THEN UPDATE SET {c} = ARRAY[q.t, w.c3]",
            "{ab,z}",
        ),
        (
            "UPDATE w SET ({c}, z) = (SELECT ARRAY[(SELECT max(t) FROM s), c3], 1) WHERE n = 1",
            "{ab,z}",
        ),
        (
            "WITH q AS (UPDATE w SET {c} = ARRAY[(SELECT max(t) FROM s), c3] WHERE n = 1 \
             RETURNING n) UPDATE l SET z = q.n FROM q",
            "{ab,z}",
        ),
    ];

    // Act
    let found = stored_as_text(&fixture, writes);

    // Assert
    assert_eq!(found, expected(writes));
}

#[test]
fn should_store_a_nested_array_of_a_text_of_a_query_with_its_dimensions() {
    // Arrange
    let fixture = targets("array-uncertain-nested");
    let writes = [
        (
            "UPDATE w SET {c} = ARRAY[ARRAY[(SELECT max(t) FROM s)]] WHERE n = 1",
            "{{ab}}",
        ),
        (
            "UPDATE w SET {c} = ARRAY[ARRAY[q.t, w.t]] FROM (SELECT k, t FROM s) q \
             WHERE q.k = w.n",
            "{{ab,q}}",
        ),
        (
            "MERGE INTO w USING (SELECT k, t FROM s) q ON q.k = w.n \
             WHEN MATCHED THEN UPDATE SET {c} = ARRAY[ARRAY[q.t]]",
            "{{ab}}",
        ),
        (
            "MERGE INTO w USING (SELECT 5 AS k, t FROM s) q ON q.k = w.n \
             WHEN NOT MATCHED THEN INSERT (n, {c}) VALUES (q.k, ARRAY[ARRAY[q.t]])",
            "{{ab}}",
        ),
        (
            "WITH q AS (UPDATE w SET {c} = ARRAY[ARRAY[(SELECT max(t) FROM s)]] WHERE n = 1 \
             RETURNING n) UPDATE l SET z = q.n FROM q",
            "{{ab}}",
        ),
        (
            "INSERT INTO w (n, {c}) VALUES (2, ARRAY[ARRAY[(SELECT max(t) FROM s)]])",
            "{{ab}}",
        ),
    ];

    // Act
    let found = stored_as_text(&fixture, writes);

    // Assert
    assert_eq!(found, expected(writes));
}

#[test]
fn should_store_a_number_of_a_query_beside_a_literal_below_another_write() {
    // Arrange
    let fixture = targets("array-uncertain-row");
    let bodies = [
        "UPDATE w SET (na, z) = (SELECT ARRAY[{e}], 1) WHERE n = 1 RETURNING n",
        "INSERT INTO w (n) VALUES (1) \
         ON CONFLICT (n) DO UPDATE SET (na, z) = (SELECT ARRAY[{e}], 1) RETURNING n",
    ];
    let elements = [
        ("(SELECT max(v) FROM s), NULL", "{2.50,NULL}"),
        ("NULL, (SELECT max(v) FROM s)", "{NULL,2.50}"),
        ("(SELECT 2.5), '3'", "{2.5,3}"),
        ("'3', (SELECT max(v) FROM s)", "{3,2.50}"),
    ];

    // Act
    let found = bodies.map(|body| {
        elements.map(|(elements, _)| {
            let body = body.replace("{e}", elements);
            let write = format!("WITH q AS ({body}) UPDATE l SET z = q.n FROM q");
            (elements, stored(&fixture, &write, "na"))
        })
    });

    // Assert
    let stored = elements.map(|(elements, value)| (elements, value.to_owned()));
    assert_eq!(found, [stored.clone(), stored]);
}

#[test]
fn should_refuse_a_text_of_a_query_beside_a_number() {
    // Arrange
    let fixture = targets("array-uncertain-refused");
    let sources = [
        "UPDATE w SET ta = ARRAY[{e}] FROM (SELECT (SELECT 'ab'::text) AS v) r WHERE n = 1",
        "WITH r AS (SELECT (SELECT 'ab'::text) AS v) \
         UPDATE w SET ta = ARRAY[{e}] FROM r WHERE n = 1",
    ];
    let elements = ["r.v, 1.25", "1.25, r.v", "ARRAY[r.v, 1]"];

    // Act
    let found = sources.map(|source| {
        elements.map(|elements| stored(&fixture, &source.replace("{e}", elements), "ta"))
    });

    // Assert
    let refused = || "error 42804".to_owned();
    assert_eq!(found, [(); 2].map(|()| elements.map(|_| refused())));
}

/// The common type of a whole number and a `FLOAT8` writes `1` as `1.0`, which a
/// `NUMERIC` column would keep.
#[test]
fn should_store_a_whole_number_from_the_source_of_a_write_without_a_fraction() {
    // Arrange
    let fixture = targets("array-uncertain-scale");
    let writes = [
        "UPDATE w SET na = q.v FROM (SELECT k, ARRAY[1, f] AS v FROM s) q WHERE q.k = w.n",
        "WITH q AS (SELECT k, ARRAY[1, f] AS v FROM s) \
         UPDATE w SET na = q.v FROM q WHERE q.k = w.n",
        "WITH q AS (UPDATE s SET k = 1 RETURNING k, ARRAY[1, f] AS v) \
         UPDATE w SET na = q.v FROM q WHERE q.k = w.n",
        "WITH q AS (UPDATE s SET k = 1 RETURNING k, ARRAY[1, f] AS v) \
         INSERT INTO w (n, na) SELECT 5, v FROM q",
        "MERGE INTO w USING (SELECT k, ARRAY[1, f] AS v FROM s) q ON q.k = w.n \
         WHEN MATCHED THEN UPDATE SET na = q.v",
        "MERGE INTO w USING s ON s.k = w.n \
         WHEN MATCHED THEN UPDATE SET na = ARRAY[1, s.f] || (SELECT NULL::numeric[])",
        "MERGE INTO w USING s ON s.k = w.n WHEN MATCHED THEN UPDATE SET na = ARRAY[1, s.f]",
        "UPDATE w SET (na, z) = (SELECT ARRAY[1, f], 1 FROM s WHERE s.k = w.n)",
    ];

    // Act
    let found = writes.map(|write| (write, stored(&fixture, write, "na")));

    // Assert
    assert_eq!(found, writes.map(|write| (write, "{1,1.5}".to_owned())));
}
