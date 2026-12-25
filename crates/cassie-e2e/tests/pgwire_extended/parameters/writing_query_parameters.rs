//! A declared parameter in an array of a `WITH` query that writes, below a `SELECT`
//! (#2448). The parameter is selected, so its type is not known where the array is
//! built. All expected values are those of `PostgreSQL` 18.6.

use crate::support_wire_sessions::{with_wire_fixture, Rows};

fn row(value: &str) -> Rows {
    vec![vec![Some(value.to_owned())]]
}

/// Runs `statement` on a new table `w` with one row, and returns its rows and the
/// text of the array in the last row of the table.
fn written(statement: &str, declared: i32, value: &'static str) -> (Rows, Rows) {
    let statement = statement.to_owned();
    with_wire_fixture(move |fixture| async move {
        let mut session = fixture.connect().await;
        session
            .rows("CREATE TABLE w (n INT PRIMARY KEY, na NUMERIC(8,2)[], ia INT[], ta TEXT[])")
            .await;
        session.rows("INSERT INTO w (n) VALUES (1)").await;
        let (_, rows) = session
            .described_rows(&statement, &[declared], &[value])
            .await;
        let read = "SELECT coalesce(na::text, ia::text, ta::text) FROM w ORDER BY n DESC LIMIT 1";
        (rows, session.rows(read).await)
    })
}

#[test]
fn should_compare_an_array_of_a_selected_parameter_in_a_writing_query() {
    // Arrange
    let columns = [
        ("INT", 23, "5"),
        ("BIGINT", 20, "5000000000"),
        ("NUMERIC", 1700, "5.50"),
        ("BOOLEAN", 16, "t"),
        ("FLOAT8", 701, "1.5"),
        ("TIMESTAMP", 1114, "2026-01-02 03:04:05"),
        ("TEXT", 25, "a b"),
    ];
    let bodies = [
        "DELETE FROM w USING (SELECT $1 AS v) r WHERE ARRAY[r.v] = w.held RETURNING w.n",
        "UPDATE w SET n = 1 FROM (SELECT $1 AS v) r WHERE ARRAY[r.v] = w.held RETURNING w.n",
        "MERGE INTO w USING (SELECT $1 AS v) r ON ARRAY[r.v] = w.held \
         WHEN MATCHED THEN DELETE RETURNING w.n",
        "WITH p AS (SELECT $1 AS v) \
         DELETE FROM w USING p WHERE ARRAY[p.v] = w.held RETURNING w.n",
    ];

    // Act
    let actual = bodies.map(|body| {
        columns.map(|(column, declared, value)| {
            with_wire_fixture(move |fixture| async move {
                let mut session = fixture.connect().await;
                let table = format!("CREATE TABLE w (n INT PRIMARY KEY, held {column}[])");
                session.rows(&table).await;
                let insert = format!("INSERT INTO w VALUES (1, ARRAY['{value}']::{column}[])");
                session.rows(&insert).await;
                let statement = format!("WITH q AS ({body}) SELECT n FROM q");
                let (_, rows) = session
                    .described_rows(&statement, &[declared], &[value])
                    .await;
                (body, column, rows)
            })
        })
    });

    // Assert
    let expected = bodies.map(|body| columns.map(|(column, ..)| (body, column, row("1"))));
    assert_eq!(actual, expected);
}

#[test]
fn should_store_the_fraction_of_a_selected_parameter_in_a_writing_query() {
    // Arrange
    let bodies = [
        "INSERT INTO w (n, na) SELECT 2, ARRAY[(SELECT $1), 1] RETURNING n",
        "INSERT INTO w (n, na) VALUES (2, ARRAY[(SELECT $1), 1]) RETURNING n",
        "INSERT INTO w (n) VALUES (1) \
         ON CONFLICT (n) DO UPDATE SET na = ARRAY[(SELECT $1), 1], n = 2 RETURNING n",
        "UPDATE w SET na = ARRAY[r.v, 1], n = 2 FROM (SELECT $1 AS v) r RETURNING n",
        "UPDATE w SET na = ARRAY[(SELECT $1), 1], n = 2 RETURNING n",
        "MERGE INTO w USING (SELECT 1 AS k, $1 AS v) r ON r.k = w.n \
         WHEN MATCHED THEN UPDATE SET na = ARRAY[r.v, 1], n = 2 RETURNING w.n",
        "WITH p AS (SELECT $1 AS v) \
         INSERT INTO w (n, na) SELECT 2, ARRAY[(SELECT v FROM p), 1] RETURNING n",
        "WITH p AS (SELECT $1 AS v) \
         UPDATE w SET na = ARRAY[p.v, 1], n = 2 FROM p RETURNING n",
    ];

    // Act
    let actual = bodies.map(|body| {
        let statement = format!("WITH q AS ({body}) SELECT n FROM q");
        (body, written(&statement, 1700, "2.50"))
    });

    // Assert
    let expected = (row("2"), row("{2.50,1.00}"));
    assert_eq!(actual, bodies.map(|body| (body, expected.clone())));
}

#[test]
fn should_insert_an_integer_array_of_a_selected_parameter_in_a_writing_query() {
    // Arrange
    let bodies = [
        "INSERT INTO w (n, ia) SELECT 2, ARRAY[(SELECT $1)] RETURNING n",
        "INSERT INTO w (n, ia) VALUES (2, ARRAY[(SELECT $1)]) RETURNING n",
        "INSERT INTO w (n) VALUES (1) \
         ON CONFLICT (n) DO UPDATE SET ia = ARRAY[(SELECT $1)], n = 2 RETURNING n",
        "WITH p AS (SELECT $1 AS v) \
         INSERT INTO w (n, ia) SELECT 2, ARRAY[(SELECT v FROM p)] RETURNING n",
    ];

    // Act
    let actual = bodies.map(|body| {
        let statement = format!("WITH q AS ({body}) SELECT n FROM q");
        (body, written(&statement, 23, "5"))
    });

    // Assert
    let expected = (row("2"), row("{5}"));
    assert_eq!(actual, bodies.map(|body| (body, expected.clone())));
}

#[test]
fn should_insert_the_text_of_a_selected_parameter_below_another_array() {
    // Arrange
    let bodies = [
        "INSERT INTO w (n, ta) SELECT 2, ARRAY[(SELECT $1)] RETURNING n",
        "INSERT INTO w (n, ta) VALUES (2, ARRAY[(SELECT $1)]) RETURNING n",
        "INSERT INTO w (n) VALUES (1) \
         ON CONFLICT (n) DO UPDATE SET ta = ARRAY[(SELECT $1)], n = 2 RETURNING n",
    ];

    // Act
    let actual = bodies.map(|body| {
        let statement = format!("WITH q AS ({body}) SELECT ARRAY[n]::text FROM q");
        (body, written(&statement, 23, "5"))
    });

    // Assert
    let expected = (row("{2}"), row("{5}"));
    assert_eq!(actual, bodies.map(|body| (body, expected.clone())));
}
