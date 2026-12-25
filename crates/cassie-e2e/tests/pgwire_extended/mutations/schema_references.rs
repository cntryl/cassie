//! A column reference can name the schema of a table that the statement itself
//! names without one (#2274, #2331), also before `.*` in `RETURNING` (#2325).
//! The answers are those of `PostgreSQL` 18.6.

use crate::schema_twin_sources::{
    assert_held, assert_returned, in_both_orders, refused, run, HELD,
};
use crate::support_wire_sessions::{text_rows, with_wire_fixture};

/// Each case is a write and the rows of `held` after it.
const SOURCES: [(&str, &str); 11] = [
    ("DELETE FROM held USING cap WHERE held.id = public.cap.id", "4:4"),
    ("UPDATE held SET n = public.cap.n FROM cap WHERE held.id = cap.id", "1:7 2:8 3:9 4:4"),
    ("UPDATE held SET n = public.cap.n + cap.n FROM cap WHERE held.id = public.cap.id", "1:14 2:16 3:18 4:4"),
    ("UPDATE held SET n = public.seen.n FROM seen WHERE held.id = public.seen.id", "1:901 2:902 3:903 4:4"),
    ("UPDATE held SET n = public.\"Src\".n FROM \"Src\" WHERE held.id = public.\"Src\".id", "1:31 2:32 3:3 4:4"),
    ("UPDATE held SET n = public.\"Src\".n + public.src.n FROM \"Src\", src WHERE held.id = public.\"Src\".id AND public.src.id = 3", "1:934 2:935 3:3 4:4"),
    ("DELETE FROM held USING cap JOIN \"Src\" ON public.cap.id = public.\"Src\".id WHERE held.id = public.cap.id", "3:3 4:4"),
    ("MERGE INTO held USING cap ON held.id = public.cap.id WHEN MATCHED AND public.cap.n > 8 THEN DELETE WHEN MATCHED THEN UPDATE SET n = public.cap.n", "1:7 2:8 4:4"),
    ("UPDATE held SET n = (SELECT max(e.x) FROM extra e WHERE e.id = public.cap.id) FROM cap WHERE held.id = cap.id AND cap.id < 3", "1:1 2:2 3:3 4:4"),
    ("UPDATE held SET n = 0 FROM cap WHERE held.id = cap.id AND EXISTS (SELECT 1 FROM extra WHERE public.extra.id = public.cap.id AND public.extra.x = 2)", "1:1 2:0 3:3 4:4"),
    ("UPDATE held SET n = 0 FROM src WHERE held.id = src.id AND EXISTS (SELECT 1 FROM app.src WHERE app.src.id = public.src.id AND public.src.n = 902)", "1:1 2:0 3:3 4:4"),
];

const TARGETS: [(&str, &str); 7] = [
    ("UPDATE held SET n = 0 WHERE public.held.id = 1", "1:0 2:2 3:3 4:4"),
    ("UPDATE held SET n = public.held.n + 10 WHERE held.id = 1", "1:11 2:2 3:3 4:4"),
    ("DELETE FROM held WHERE public.held.id = 1 OR public.held.n = 3", "2:2 4:4"),
    ("DELETE FROM held WHERE EXISTS (SELECT 1 FROM app.held WHERE app.held.id = public.held.id)", "3:3 4:4"),
    ("UPDATE held SET n = 0 WHERE public.held.id IN (SELECT public.cap.id FROM cap WHERE public.cap.n = 8)", "1:1 2:0 3:3 4:4"),
    ("UPDATE held SET n = public.held.n + cap.n FROM cap WHERE public.held.id = cap.id", "1:8 2:10 3:12 4:4"),
    ("MERGE INTO held USING cap ON public.held.id = cap.id WHEN MATCHED THEN UPDATE SET n = public.held.n + cap.n WHEN NOT MATCHED BY SOURCE AND public.held.n = 4 THEN DELETE", "1:8 2:10 3:12"),
];

/// Each case is a statement and the rows it returns.
const RETURNED: [(&str, &str); 15] = [
    ("UPDATE held SET n = 0 WHERE public.held.id = 1 RETURNING public.held.n, held.id", "0:1"),
    ("UPDATE \"Src\" SET n = 0 WHERE public.\"Src\".id = 1 RETURNING public.\"Src\".n", "0"),
    ("DELETE FROM \"Src\" WHERE public.\"Src\".n = 32 RETURNING id", "2"),
    ("UPDATE held SET n = 0 FROM public.cap WHERE held.id = cap.id AND cap.id = 1 RETURNING public.cap.*", "1:7"),
    ("UPDATE held SET n = 0 FROM cap WHERE held.id = cap.id AND cap.id = 1 RETURNING public.cap.*", "1:7"),
    ("UPDATE public.held SET n = 0 FROM public.cap WHERE held.id = cap.id AND cap.id = 1 RETURNING public.cap.*, public.held.*, cap.n", "1:7:1:0:7"),
    ("UPDATE held SET n = 0 WHERE id = 1 RETURNING public.held.*", "1:0"),
    ("UPDATE \"Src\" SET n = 0 WHERE id = 1 RETURNING public.\"Src\".*", "1:0"),
    ("DELETE FROM held USING public.cap, extra WHERE held.id = cap.id AND extra.id = cap.id RETURNING public.extra.*, public.cap.*", "1:1:1:7 2:2:2:8"),
    ("DELETE FROM held USING \"Src\" WHERE held.id = \"Src\".id RETURNING public.\"Src\".*", "1:31 2:32"),
    ("DELETE FROM held USING seen WHERE held.id = seen.id RETURNING public.seen.*", "1:901 2:902 3:903"),
    ("DELETE FROM held WHERE id = 1 RETURNING public.held.*, public.held.n", "1:1:1"),
    ("DELETE FROM held USING BOTH WHERE held.id = app.src.id AND public.src.id = 3 AND app.src.id = 1 RETURNING public.src.*, app.src.*", "3:903:1:5"),
    ("MERGE INTO public.held USING public.cap ON held.id = cap.id WHEN MATCHED AND cap.id = 1 THEN UPDATE SET n = 0 RETURNING public.cap.*", "1:7"),
    ("MERGE INTO held USING cap ON held.id = cap.id WHEN MATCHED AND cap.id = 1 THEN DELETE RETURNING public.held.*, public.cap.*", "1:1:1:7"),
];

/// Each table is without its schema beside an item with an alias.
const QUERIES: [(&str, &str); 6] = [
    ("SELECT public.cap.n FROM cap, held AS h WHERE public.cap.id = h.id ORDER BY 1", "7 8 9"),
    ("SELECT public.cap.n FROM cap JOIN extra AS e ON public.cap.id = e.id ORDER BY public.cap.n", "7 8"),
    ("SELECT h.id FROM held h WHERE EXISTS (SELECT 1 FROM cap WHERE public.cap.id = h.id) ORDER BY 1", "1 2 3"),
    ("SELECT public.\"Src\".n FROM \"Src\", held AS h WHERE public.\"Src\".id = h.id ORDER BY 1", "31 32"),
    ("SELECT pg_catalog.pg_class.relname FROM pg_class, held AS h WHERE pg_catalog.pg_class.relname = 'cap' AND h.id = 1", "cap"),
    ("SELECT q.n FROM held h, LATERAL (SELECT public.cap.n FROM cap WHERE public.cap.id = h.id) q ORDER BY 1", "7 8 9"),
];

const UNKNOWN: [&str; 14] = [
    "UPDATE held SET n = 0 WHERE app.held.id = 1",
    "DELETE FROM held WHERE nope.held.id = 1",
    "UPDATE held AS h SET n = 0 WHERE public.held.id = 1",
    "DELETE FROM held USING cap WHERE held.id = app.cap.id",
    "DELETE FROM held USING cap AS c WHERE held.id = public.cap.id",
    "WITH cap AS (SELECT 1 AS id) DELETE FROM held USING cap WHERE held.id = public.cap.id",
    "MERGE INTO held USING cap ON held.id = nope.cap.id WHEN MATCHED THEN DELETE",
    "UPDATE held SET n = 0 FROM cap WHERE held.id = cap.id RETURNING nope.*",
    "UPDATE held SET n = 0 FROM cap WHERE held.id = cap.id RETURNING app.cap.*",
    "UPDATE held SET n = 0 WHERE id = 1 RETURNING app.held.*",
    "UPDATE held SET n = 0 FROM cap AS c WHERE held.id = c.id RETURNING cap.*",
    "DELETE FROM held WHERE id = 1 RETURNING nope.*",
    "DELETE FROM held USING cap WHERE held.id = cap.id RETURNING nope.*",
    "MERGE INTO held USING cap ON held.id = cap.id WHEN MATCHED THEN DELETE RETURNING nope.*",
];

/// The alias of the target hides its name.
const HIDDEN: [&str; 3] = [
    "UPDATE held AS h SET n = 0 WHERE id = 1 RETURNING held.*",
    "DELETE FROM held AS h USING cap WHERE h.id = cap.id RETURNING held.*",
    "MERGE INTO held AS h USING cap ON h.id = cap.id WHEN MATCHED THEN DELETE RETURNING held.*",
];

#[test]
fn should_find_a_source_by_a_schema_that_the_write_does_not_name() {
    // Arrange
    let cases = in_both_orders(&SOURCES);

    // Act
    let found = run(&cases, &[]);

    // Assert
    assert_held(&cases, found);
}

#[test]
fn should_find_the_target_by_a_schema_that_the_write_does_not_name() {
    // Arrange
    let cases = in_both_orders(&TARGETS);

    // Act
    let found = run(&cases, &[]);

    // Assert
    assert_held(&cases, found);
}

#[test]
fn should_bind_parameters_beside_a_schema_that_the_write_does_not_name() {
    // Arrange
    let cases = in_both_orders(&[
        ("UPDATE held SET n = public.cap.n + $1 FROM cap WHERE public.held.id = public.cap.id AND public.held.n = $2", "1:1 2:18 3:3 4:4"),
        ("UPDATE held SET n = $1 WHERE public.held.id = $2", "1:1 2:10 3:3 4:4"),
        ("DELETE FROM held USING cap WHERE held.id = public.cap.id AND public.cap.n < $1 AND public.held.id <> $2", "2:2 4:4"),
    ]);

    // Act
    let found = run(&cases, &["10", "2"]);

    // Assert
    assert_held(&cases, found);
}

#[test]
fn should_return_the_columns_of_a_relation_named_by_schema() {
    // Arrange
    let cases = in_both_orders(&RETURNED);

    // Act
    let found = run(&cases, &[]);

    // Assert
    assert_returned(&cases, found);
}

#[test]
fn should_find_a_table_of_a_query_by_a_schema_that_it_does_not_name() {
    // Arrange
    let cases = in_both_orders(&QUERIES);

    // Act
    let found = run(&cases, &[]);

    // Assert
    assert_returned(&cases, found);
}

#[test]
fn should_define_a_view_by_a_schema_that_its_query_does_not_name() {
    with_wire_fixture(|fixture| async move {
        // Arrange
        let mut session = fixture.connect().await;
        session.rows("CREATE TABLE cap (id INT, n INT)").await;
        session.rows("INSERT INTO cap VALUES (1, 7), (2, 8)").await;

        // Act
        session
            .rows("CREATE VIEW joined AS SELECT public.cap.n FROM cap, cap AS c WHERE public.cap.id = c.id AND c.n = 8")
            .await;
        let found = session.rows("SELECT n FROM joined").await;

        // Assert
        assert_eq!(found, text_rows("8"));
    });
}

#[test]
fn should_refuse_every_column_of_a_target_that_an_alias_hides() {
    // Arrange
    let expected = HIDDEN.map(|_| Some("42P01".to_owned()));

    // Act
    let (codes, held) = refused(&HIDDEN, HELD);

    // Assert
    assert_eq!(codes, expected);
    assert_eq!(held, text_rows("1:1 2:2 3:3 4:4"));
}

/// A control: these are refused also where a schema is only found as written.
#[test]
fn should_refuse_a_schema_that_the_table_is_not_in() {
    // Arrange
    let expected = UNKNOWN.map(|_| Some("42P01".to_owned()));

    // Act
    let (codes, held) = refused(&UNKNOWN, HELD);

    // Assert
    assert_eq!(codes, expected);
    assert_eq!(held, text_rows("1:1 2:2 3:3 4:4"));
}
