//! A write tells the tables in its source apart by the case of their names, and
//! reads one with capitals beside other tables (#2219). The expected rows are
//! those of PostgreSQL 18.6.

use crate::support_wire_sessions::{with_wire_fixture, Rows};

const SETUP: &[&str] = &[
    "CREATE SCHEMA app",
    "CREATE TABLE held (id INT PRIMARY KEY, n INT)",
    "INSERT INTO held VALUES (1, 1), (2, 2), (3, 3)",
    "CREATE TABLE other (id INT, n INT)",
    "INSERT INTO other VALUES (1, 10), (2, 20)",
    "CREATE TABLE \"Cap\" (id INT, n INT)",
    "INSERT INTO \"Cap\" VALUES (1, 100), (2, 200)",
    "CREATE TABLE cap (id INT, n INT)",
    "INSERT INTO cap VALUES (1, -1), (2, -2), (3, -3)",
    "CREATE TABLE app.\"Up\" (id INT, n INT)",
    "INSERT INTO app.\"Up\" VALUES (1, 100), (2, 200)",
    "CREATE VIEW \"View\" AS SELECT id, n FROM \"Cap\"",
];

/// A write and the rows of `held` after it, as `id:n`.
type Case = (&'static str, &'static str);

const CHANGED: &str = "1:100 2:200 3:3";

/// One table with capitals beside a second item.
const BESIDE: [Case; 9] = [
    ("UPDATE held SET n = \"Cap\".n FROM \"Cap\", other WHERE held.id = \"Cap\".id AND other.id = held.id", CHANGED),
    ("UPDATE held SET n = \"Cap\".n FROM other, \"Cap\" WHERE held.id = \"Cap\".id AND other.id = held.id", CHANGED),
    ("UPDATE held SET n = \"Cap\".n FROM \"Cap\" JOIN other ON other.id = \"Cap\".id WHERE held.id = \"Cap\".id", CHANGED),
    ("UPDATE held SET n = \"Cap\".n FROM \"Cap\" CROSS JOIN (SELECT 1 AS one) d WHERE held.id = \"Cap\".id AND one = 1", CHANGED),
    ("UPDATE held SET n = \"Cap\".n FROM public.\"Cap\", other WHERE held.id = \"Cap\".id AND other.id = held.id", CHANGED),
    ("UPDATE held SET n = \"Up\".n FROM app.\"Up\", other WHERE held.id = \"Up\".id AND other.id = held.id", CHANGED),
    ("UPDATE held SET n = \"View\".n FROM \"View\", other WHERE held.id = \"View\".id AND other.id = held.id", CHANGED),
    ("DELETE FROM held USING \"Cap\" JOIN other ON true WHERE held.id = \"Cap\".id AND other.id = held.id", "3:3"),
    ("DELETE FROM held USING \"Cap\", other WHERE held.id = \"Cap\".id AND other.id = held.id AND \"Cap\".n > 150", "1:1 3:3"),
];

/// One table with capitals whose columns are named by schema or in quotes. Row 3
/// has no match, so a name that reads the target instead changes it too.
const SPELLED: [Case; 14] = [
    ("DELETE FROM held USING public.\"Cap\" WHERE held.id = public.\"Cap\".id", "3:3"),
    ("DELETE FROM \"public\".\"held\" USING \"public\".\"Cap\" WHERE \"public\".\"held\".\"id\" = \"public\".\"Cap\".\"id\"", "3:3"),
    ("DELETE FROM held USING \"Cap\" WHERE \"held\".\"id\" = \"Cap\".\"id\" AND 1 = 1", "3:3"),
    ("DELETE FROM held USING app.\"Up\" WHERE app.\"Up\".id = held.id", "3:3"),
    ("DELETE FROM held USING public.\"View\" WHERE held.id = public.\"View\".id", "3:3"),
    ("UPDATE held SET n = 0 FROM public.\"Cap\" WHERE public.\"Cap\".id = held.id", "1:0 2:0 3:3"),
    ("UPDATE held SET n = public.\"Cap\".n FROM public.\"Cap\" WHERE held.id = public.\"Cap\".id", CHANGED),
    ("UPDATE held SET n = \"Cap\".\"n\" FROM \"Cap\" WHERE held.id = \"Cap\".\"id\"", CHANGED),
    ("MERGE INTO held USING public.\"Cap\" ON held.id = public.\"Cap\".id WHEN MATCHED THEN UPDATE SET n = public.\"Cap\".n", CHANGED),
    ("UPDATE held SET n = (SELECT max(o.n) FROM other o WHERE o.id = public.\"Cap\".id) FROM public.\"Cap\" WHERE held.id = public.\"Cap\".id", "1:10 2:20 3:3"),
    ("UPDATE held SET n = (SELECT max(\"Up\".n) + 1 FROM app.\"Up\" WHERE app.\"Up\".id = public.\"Cap\".id) FROM public.\"Cap\" WHERE held.id = public.\"Cap\".id", "1:101 2:201 3:3"),
    ("DELETE FROM held USING public.\"Cap\", public.cap WHERE held.id = public.\"Cap\".id AND public.cap.id = 3", "3:3"),
    ("UPDATE held SET n = public.cap.n FROM public.\"Cap\", public.cap WHERE held.id = public.\"Cap\".id AND public.cap.id = 3", "1:-3 2:-3 3:3"),
    ("UPDATE held SET n = public.\"Cap\".n FROM cap, public.\"Cap\" WHERE held.id = public.\"Cap\".id AND cap.id = 3", CHANGED),
];

/// Two tables whose names differ only in case.
const TWINS: [Case; 8] = [
    ("UPDATE held SET n = \"Cap\".n FROM \"Cap\", cap WHERE held.id = \"Cap\".id AND cap.id = held.id", CHANGED),
    ("UPDATE held SET n = cap.n FROM \"Cap\", cap WHERE held.id = \"Cap\".id AND cap.id = held.id", "1:-1 2:-2 3:3"),
    ("UPDATE held SET n = cap.n FROM cap, \"Cap\" WHERE held.id = \"Cap\".id AND cap.id = held.id", "1:-1 2:-2 3:3"),
    ("DELETE FROM held USING \"Cap\", cap WHERE held.id = \"Cap\".id AND cap.id = 3", "3:3"),
    ("MERGE INTO held USING (SELECT \"Cap\".id, \"Cap\".n + cap.n AS n FROM \"Cap\" JOIN cap ON cap.id = \"Cap\".id) s ON s.id = held.id WHEN MATCHED THEN UPDATE SET n = s.n", "1:99 2:198 3:3"),
    ("UPDATE held SET n = (SELECT max(o.n) FROM other o WHERE o.id = \"Cap\".id) FROM \"Cap\", cap WHERE held.id = \"Cap\".id AND cap.id = 3", "1:10 2:20 3:3"),
    ("UPDATE held SET n = (SELECT max(o.n) FROM other o WHERE o.id = cap.id) FROM \"Cap\", cap WHERE held.id = \"Cap\".id AND cap.id = 2", "1:20 2:20 3:3"),
    ("UPDATE held SET n = \"Cap\".n FROM \"Cap\" \"Cap\", cap WHERE held.id = \"Cap\".id AND cap.id = held.id", CHANGED),
];

fn rows(text: &str) -> Rows {
    text.split(' ')
        .map(|row| row.split(':').map(|value| Some(value.to_owned())).collect())
        .collect()
}

/// The rows of `query` after each write, which is then undone.
fn after(writes: &[&'static str], query: &'static str) -> Vec<Rows> {
    with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        for sql in SETUP {
            session.rows(sql).await;
        }
        let mut found = Vec::new();
        for write in writes {
            session.rows("BEGIN").await;
            session.rows(write).await;
            found.push(session.rows(query).await);
            session.rows("ROLLBACK").await;
        }
        found
    })
}

fn assert_held(cases: &[Case], found: Vec<Rows>) {
    for ((write, held), found) in cases.iter().zip(found) {
        assert_eq!(found, rows(held), "{write}");
    }
}

#[test]
fn should_read_a_source_with_capitals_beside_another_source() {
    // Arrange
    let writes = BESIDE.map(|(write, _)| write);

    // Act
    let found = after(&writes, "SELECT id, n FROM held ORDER BY id");

    // Assert
    assert_held(&BESIDE, found);
}

#[test]
fn should_read_a_source_with_capitals_by_every_spelling_of_its_columns() {
    // Arrange
    let writes = SPELLED.map(|(write, _)| write);

    // Act
    let found = after(&writes, "SELECT id, n FROM held ORDER BY id");

    // Assert
    assert_held(&SPELLED, found);
}

#[test]
fn should_tell_sources_apart_by_the_case_of_their_names() {
    // Arrange
    let writes = TWINS.map(|(write, _)| write);

    // Act
    let found = after(&writes, "SELECT id, n FROM held ORDER BY id");

    // Assert
    assert_held(&TWINS, found);
}

#[test]
fn should_write_a_table_whose_name_differs_in_case_from_its_source() {
    // Arrange
    let writes = [
        "UPDATE \"Cap\" SET n = cap.n FROM cap WHERE \"Cap\".id = cap.id",
        "DELETE FROM \"Cap\" USING cap WHERE \"Cap\".id = cap.id AND cap.n = -1",
        "MERGE INTO \"Cap\" USING cap ON \"Cap\".id = cap.id \
         WHEN MATCHED THEN UPDATE SET n = \"Cap\".n + cap.n \
         WHEN NOT MATCHED THEN INSERT (id, n) VALUES (cap.id, cap.n)",
        "UPDATE \"Cap\" SET n = public.cap.n FROM public.cap \
         WHERE public.\"Cap\".id = public.cap.id - 1",
        "DELETE FROM \"Cap\" USING public.cap WHERE public.\"Cap\".id = public.cap.id + 1",
    ];
    let expected = [
        "1:-1 2:-2",
        "2:200",
        "1:99 2:198 3:-3",
        "1:-2 2:-3",
        "1:100",
    ]
    .map(rows);

    // Act
    let found = after(&writes, "SELECT id, n FROM \"Cap\" ORDER BY id");

    // Assert
    assert_eq!(found, expected);
}
