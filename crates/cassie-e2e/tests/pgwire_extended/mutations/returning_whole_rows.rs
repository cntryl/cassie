//! In the `RETURNING` of a write, the name of the target stands for its row,
//! unless a column is called so (#2225). The expected values are those of
//! PostgreSQL 18.6.

use crate::support_pgwire as wire;
use crate::support_sql::test_root_password;
use crate::support_wire_sessions::{with_wire_fixture, WireSession};

const SETUP: [&str; 4] = [
    "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
    "CREATE TABLE src (id INT PRIMARY KEY, v INT)",
    "CREATE TABLE own (own INT, v INT)",
    "INSERT INTO src VALUES (1, 10), (2, 20)",
];

const RESET: [&str; 4] = [
    "DELETE FROM held",
    "INSERT INTO held VALUES (1, 1), (2, 2), (3, 3)",
    "DELETE FROM own",
    "INSERT INTO own VALUES (5, 6)",
];

/// Each write, the names of its columns and the rows it returns.
const WRITES: [(&str, &str, &str); 14] = [
    (
        "UPDATE held SET v = 0 WHERE id = 1 RETURNING held",
        "held",
        "(1,0)",
    ),
    (
        "INSERT INTO held VALUES (4, 4) RETURNING held",
        "held",
        "(4,4)",
    ),
    (
        "DELETE FROM held WHERE id = 1 RETURNING held",
        "held",
        "(1,1)",
    ),
    (
        "INSERT INTO held AS h VALUES (4, 4) RETURNING h AS whole",
        "whole",
        "(4,4)",
    ),
    (
        "UPDATE held AS h SET v = 0 WHERE h.id = 1 RETURNING h, h.v",
        "h,v",
        "(1,0)|0",
    ),
    (
        "UPDATE held SET v = src.v FROM src WHERE src.id = held.id AND src.id = 1 \
         RETURNING held",
        "held",
        "(1,10)",
    ),
    (
        "DELETE FROM held USING src WHERE src.id = held.id AND held.id = 2 \
         RETURNING held::text",
        "held",
        "(2,2)",
    ),
    (
        "UPDATE held SET v = 0 FROM (SELECT 1 AS k) q WHERE held.id = q.k RETURNING held",
        "held",
        "(1,0)",
    ),
    (
        "MERGE INTO held USING src ON src.id = held.id WHEN MATCHED AND src.id = 1 \
         THEN UPDATE SET v = src.v RETURNING held",
        "held",
        "(1,10)",
    ),
    (
        "INSERT INTO held VALUES (1, 4) ON CONFLICT (id) DO UPDATE SET v = 9 RETURNING held",
        "held",
        "(1,9)",
    ),
    (
        "WITH d AS (DELETE FROM held WHERE id = 3 RETURNING held) SELECT held FROM d",
        "held",
        "(3,3)",
    ),
    (
        "UPDATE held SET v = 0 WHERE id = 1 RETURNING row_to_json(held)",
        "row_to_json",
        "{\"id\":1,\"v\":0}",
    ),
    (
        "UPDATE held SET v = 0 FROM (SELECT 7 AS held) q WHERE held.id = 1 RETURNING held",
        "held",
        "7",
    ),
    ("UPDATE own SET v = 0 RETURNING own", "own", "5"),
];

/// Writes that return the whole row without the privilege to read it.
const UNREADABLE: [&str; 4] = [
    "UPDATE held SET v = 0 RETURNING held",
    "UPDATE held SET v = src.v FROM src RETURNING held",
    "DELETE FROM held USING src RETURNING held",
    "INSERT INTO held VALUES (9, 9) RETURNING held",
];

#[test]
fn should_return_the_row_that_the_name_of_the_target_stands_for() {
    // Arrange
    let expected = WRITES.map(|(sql, names, rows)| (sql, names.to_owned(), rows.to_owned()));

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        for sql in SETUP {
            session.rows(sql).await;
        }
        let mut outcomes = Vec::new();
        for (sql, _, _) in WRITES {
            reset(&mut session).await;
            let frames = session.frames(sql).await;
            let names = wire::row_description_names(&frames).join(",");
            let rows = match wire::error_code(&frames) {
                Some(code) => code,
                None => render(wire::data_rows(&frames)),
            };
            outcomes.push((sql, names, rows));
        }
        outcomes
    });

    // Assert
    assert_eq!(outcomes, expected);
}

#[test]
fn should_bind_the_row_of_the_target_in_a_prepared_write() {
    // Arrange
    let sql = "UPDATE held SET v = $1 WHERE id = 1 RETURNING held";

    // Act
    let outcome = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        for statement in SETUP.into_iter().chain(RESET) {
            session.rows(statement).await;
        }
        let (described, rows) = session.described_rows(sql, &[], &["7"]).await;
        (described, render(rows))
    });

    // Assert
    assert_eq!(outcome, (vec![23], "(1,7)".to_owned()));
}

#[test]
fn should_require_select_to_return_the_row_of_the_target() {
    // Arrange
    let expected = UNREADABLE.map(|sql| (sql, Some("42501".to_owned()), "1|1;2|2;3|3".to_owned()));

    // Act
    let outcomes = with_wire_fixture(|fixture| async move {
        let mut admin = fixture.connect().await;
        let role = format!(
            "CREATE ROLE row_writer LOGIN PASSWORD '{}'",
            test_root_password()
        );
        for sql in SETUP.into_iter().chain(RESET) {
            admin.rows(sql).await;
        }
        for sql in [
            role.as_str(),
            "GRANT CONNECT ON DATABASE postgres TO row_writer",
            "GRANT USAGE ON SCHEMA public TO row_writer",
            "GRANT SELECT ON TABLE src TO row_writer",
            "GRANT INSERT, UPDATE, DELETE ON TABLE held TO row_writer",
        ] {
            admin.rows(sql).await;
        }
        let mut writer = fixture.connect_as("row_writer", test_root_password()).await;
        let mut outcomes = Vec::new();
        for sql in UNREADABLE {
            let error = wire::error_code(&writer.frames(sql).await);
            let held = admin.rows("SELECT id, v FROM held ORDER BY id").await;
            outcomes.push((sql, error, render(held)));
        }
        outcomes
    });

    // Assert
    assert_eq!(outcomes, expected);
}

async fn reset(session: &mut WireSession) {
    for sql in RESET {
        session.rows(sql).await;
    }
}

/// Cells joined by `|` and rows by `;`, with nothing for NULL.
fn render(rows: Vec<Vec<Option<String>>>) -> String {
    let rows = rows.into_iter().map(|row| {
        let cells = row.into_iter().map(Option::unwrap_or_default);
        cells.collect::<Vec<_>>().join("|")
    });
    rows.collect::<Vec<_>>().join(";")
}
