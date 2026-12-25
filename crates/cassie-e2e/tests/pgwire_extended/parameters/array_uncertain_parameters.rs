//! `ARRAY[...]` in a write with an element that is a declared parameter of a
//! subquery or of the source of the write (#2448). Its type is not known where the
//! array is built. Expected values are those of `PostgreSQL` 18.6, or a refusal.

use crate::support_pgwire as wire;
use crate::support_wire_sessions::{with_wire_fixture, WireSession};

const TARGET: &str = "CREATE TABLE w (n INT PRIMARY KEY, z INT, ta TEXT[], va VARCHAR(30)[], \
                      na NUMERIC[], tx TEXT)";

/// A write, the type and text of its parameter, and what to read of the table.
type Case = (String, (i32, &'static str), &'static str);

/// Each write with the type of its parameter and its outcome.
type Found = Vec<(String, i32, String)>;

/// Runs `write` with one parameter for a table with one row, and gives `read` of
/// the last row or the state of the error.
async fn outcome(
    session: &mut WireSession,
    write: &str,
    (declared, value): (i32, &str),
    read: &str,
) -> String {
    session.rows("DELETE FROM w").await;
    session.rows("INSERT INTO w (n) VALUES (1)").await;
    let frames = session
        .exchange(vec![
            wire::parse_frame_with_types("", write, &[declared]),
            wire::bind_frame("", "", &[value]),
            wire::execute_frame(""),
            wire::sync_frame(),
        ])
        .await;
    if let Some(state) = wire::error_code(&frames) {
        return format!("error {state}");
    }
    let query = format!("SELECT {read} FROM w ORDER BY n DESC LIMIT 1");
    let rows = session.rows(&query).await;
    rows[0][0].clone().unwrap_or_else(|| "NULL".to_owned())
}

/// [`outcome`] of each write on one table.
fn outcomes(cases: Vec<Case>) -> Found {
    with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        session.rows(TARGET).await;
        let mut found = Vec::new();
        for (write, parameter, read) in cases {
            let outcome = outcome(&mut session, &write, parameter, read).await;
            found.push((write, parameter.0, outcome));
        }
        found
    })
}

/// Each write with each parameter, for the columns `ta` and `va`, and the text that
/// belongs to the parameter.
fn text_cases(writes: &[&str], parameters: &[(i32, &'static str, &str)]) -> (Vec<Case>, Found) {
    let mut cases = Vec::new();
    let mut expected = Vec::new();
    for (column, read) in [("ta", "ta::text"), ("va", "va::text")] {
        for write in writes {
            for (declared, value, stored) in parameters {
                let write = write.replace("{c}", column);
                expected.push((write.clone(), *declared, (*stored).to_owned()));
                cases.push((write, (*declared, *value), read));
            }
        }
    }
    (cases, expected)
}

#[test]
fn should_store_a_selected_parameter_beside_a_number_as_text() {
    // Arrange
    let first = [
        "UPDATE w SET {c} = ARRAY[q.v, 1.5] FROM (SELECT 1 AS k, $1 AS v) q WHERE q.k = w.n",
        "UPDATE w SET {c} = ARRAY[(SELECT $1), 1.5] WHERE n = 1",
        "WITH q AS (SELECT 1 AS k, $1 AS v) \
         UPDATE w SET {c} = ARRAY[q.v, 1.5] FROM q WHERE q.k = w.n",
    ];
    let last = [
        "UPDATE w SET {c} = ARRAY[1.5, q.v] FROM (SELECT 1 AS k, $1 AS v) q WHERE q.k = w.n",
        "UPDATE w SET {c} = ARRAY[1.5, (SELECT $1)] WHERE n = 1",
    ];

    let (mut cases, mut expected) = text_cases(
        &first,
        &[
            (23, "5", "{5,1.5}"),
            (20, "5", "{5,1.5}"),
            (701, "2.5", "{2.5,1.5}"),
        ],
    );
    let (more_cases, more_expected) = text_cases(
        &last,
        &[
            (23, "5", "{1.5,5}"),
            (20, "5", "{1.5,5}"),
            (701, "2.5", "{1.5,2.5}"),
        ],
    );
    cases.extend(more_cases);
    expected.extend(more_expected);

    // Act
    let found = outcomes(cases);

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_store_a_nested_array_of_a_selected_parameter_with_its_dimensions() {
    // Arrange
    let writes = [
        "UPDATE w SET {c} = ARRAY[ARRAY[(SELECT $1)]] WHERE n = 1",
        "UPDATE w SET {c} = ARRAY[ARRAY[q.v]] FROM (SELECT 1 AS k, $1 AS v) q WHERE q.k = w.n",
    ];
    let parameters = [
        (16, "t", "{{true}}"),
        (23, "5", "{{5}}"),
        (1114, "2026-01-02 03:04:05", "{{\"2026-01-02 03:04:05\"}}"),
        (1700, "2.50", "{{2.50}}"),
        (25, "a b", "{{\"a b\"}}"),
    ];

    let (cases, expected) = text_cases(&writes, &parameters);

    // Act
    let found = outcomes(cases);

    // Assert
    assert_eq!(found, expected);
}

/// A fractional parameter beside an integer determines the array's common type.
#[test]
fn should_keep_fractional_parameters_beside_an_integer_in_array_text() {
    // Arrange
    let writes = [
        "INSERT INTO w (n, {c}) VALUES (2, ARRAY[(SELECT $1), 1])",
        "INSERT INTO w (n, {c}) SELECT 2, ARRAY[1, (SELECT $1)]",
        "INSERT INTO w (n) VALUES (1) \
         ON CONFLICT (n) DO UPDATE SET {c} = ARRAY[(SELECT $1), 1]",
        "UPDATE w SET {c} = ARRAY[1, (SELECT $1)] WHERE n = 1",
    ];
    let mut cases = Vec::new();
    let mut expected = Vec::new();
    for (column, read) in [("ta", "ta::text"), ("va", "va::text"), ("tx", "tx")] {
        for write in writes {
            for (oid, value) in [(701, "1.5"), (1700, "2.50")] {
                let sql = write.replace("{c}", column);
                let stored = if write.contains("(SELECT $1), 1") {
                    format!("{{{value},1}}")
                } else {
                    format!("{{1,{value}}}")
                };
                expected.push((sql.clone(), oid, stored));
                cases.push((sql, (oid, value), read));
            }
        }
    }

    // Act
    let found = outcomes(cases);

    // Assert
    assert_eq!(found, expected);
}

#[test]
fn should_return_a_selected_parameter_beside_a_literal_from_a_writing_query() {
    // Arrange
    let writes = [
        "UPDATE w SET z = 1 FROM (SELECT $1 AS v) r WHERE n = 1 RETURNING ARRAY[r.v, {e}] AS v",
        "DELETE FROM w USING (SELECT $1 AS v) r WHERE n = 1 RETURNING ARRAY[r.v, {e}] AS v",
        "MERGE INTO w USING (SELECT 1 AS k, $1 AS v) r ON r.k = w.n \
         WHEN MATCHED THEN UPDATE SET z = 1 RETURNING ARRAY[r.v, {e}] AS v",
    ];

    // Act
    let returned = writes.map(|write| {
        ["NULL", "'3'"].map(|element| {
            let body = write.replace("{e}", element);
            let statement = format!("WITH q AS ({body}) SELECT v::text FROM q");
            with_wire_fixture(|fixture| async move {
                let mut session = fixture.connect().await;
                session.rows(TARGET).await;
                session.rows("INSERT INTO w (n) VALUES (1)").await;
                let frames = session
                    .exchange(vec![
                        wire::parse_frame_with_types("", &statement, &[23]),
                        wire::bind_frame("", "", &["5"]),
                        wire::execute_frame(""),
                        wire::sync_frame(),
                    ])
                    .await;
                (wire::error_code(&frames), wire::data_rows(&frames))
            })
        })
    });

    // Assert
    let row = |text: &str| (None, vec![vec![Some(text.to_owned())]]);
    assert_eq!(returned, writes.map(|_| [row("{5,NULL}"), row("{5,3}")]));
}

#[test]
fn should_keep_a_whole_number_beside_a_parameter_in_the_source_of_a_write() {
    // Arrange
    let writes = [
        "WITH q AS (SELECT 1 AS k, ARRAY[1, $1] AS v) \
         UPDATE w SET na = q.v FROM q WHERE q.k = w.n",
        "UPDATE w SET na = q.v FROM (SELECT 1 AS k, ARRAY[1, $1] AS v) q WHERE q.k = w.n",
    ];
    let cases = writes.map(|write| (write.to_owned(), (701, "1.5"), "na::text"));

    // Act
    let found = outcomes(cases.to_vec());

    // Assert
    let expected = writes.map(|write| (write.to_owned(), 701, "{1,1.5}".to_owned()));
    assert_eq!(found, expected);
}
