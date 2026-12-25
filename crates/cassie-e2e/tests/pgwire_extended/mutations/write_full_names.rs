//! A write names a column of its target or source by schema and table, also
//! where it names the table alone (#2297), and writes from a table of the
//! same name in another schema (#2301). The expected values and states are
//! those of `PostgreSQL` 18.6.

use crate::support_pgwire as wire;
use crate::support_wire_sessions::{with_wire_fixture, WireSession};

const SETUP: [&str; 11] = [
    "CREATE SCHEMA app",
    "CREATE TABLE usr (id INT PRIMARY KEY, n INT)",
    "INSERT INTO usr VALUES (1, 1), (2, 2)",
    "CREATE TABLE app.\"User\" (id INT PRIMARY KEY, n INT)",
    "INSERT INTO app.\"User\" VALUES (1, 1)",
    "CREATE TABLE app.usr (id INT PRIMARY KEY, n INT)",
    "INSERT INTO app.usr VALUES (1, 100)",
    "CREATE TABLE src (id INT, plain TEXT)",
    "INSERT INTO src VALUES (1, 'b'), (2, 'c')",
    "CREATE TABLE other (id INT, v INT)",
    "INSERT INTO other VALUES (1, 0), (2, 0)",
];

/// The rows of `sql` as `first:second` separated by spaces, or its SQLSTATE.
async fn answer(session: &mut WireSession, sql: &str) -> String {
    let frames = session.frames(sql).await;
    if let Some(code) = wire::error_code(&frames) {
        return code;
    }
    wire::data_rows(&frames)
        .iter()
        .map(|row| {
            row.iter()
                .map(|cell| cell.as_deref().unwrap_or("NULL"))
                .collect::<Vec<_>>()
                .join(":")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The answers of `cases`, run one after another on one new server.
fn answers<'a>(cases: &[(&'a str, &str)]) -> Vec<(&'a str, String)> {
    let statements = cases.iter().map(|(sql, _)| *sql).collect::<Vec<_>>();
    with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        for sql in SETUP {
            session.rows(sql).await;
        }
        let mut answers = Vec::new();
        for sql in statements {
            answers.push((sql, answer(&mut session, sql).await));
        }
        answers
    })
}

fn expected<'a>(cases: &[(&'a str, &str)]) -> Vec<(&'a str, String)> {
    cases
        .iter()
        .map(|(sql, rows)| (*sql, (*rows).to_owned()))
        .collect()
}

#[test]
fn should_name_the_target_by_schema_in_a_write_that_leaves_it_out() {
    // Arrange
    let cases = [
        (
            "UPDATE usr SET n = 5 WHERE public.usr.id = 1 RETURNING n",
            "5",
        ),
        (
            "UPDATE usr SET n = public.usr.n + 1 WHERE public.usr.id = 1 RETURNING public.usr.n",
            "6",
        ),
        (
            "UPDATE usr SET n = 7 WHERE postgres.public.usr.id = 1 RETURNING public.usr.*",
            "1:7",
        ),
        (
            "UPDATE usr SET n = (SELECT count(*) FROM src WHERE src.id = public.usr.id) \
             WHERE public.usr.id = 2 RETURNING n",
            "1",
        ),
        (
            "INSERT INTO usr VALUES (1, 5) ON CONFLICT (id) \
             DO UPDATE SET n = public.usr.n + excluded.n RETURNING n",
            "12",
        ),
        (
            "INSERT INTO public.usr VALUES (1, 5) ON CONFLICT (id) \
             DO UPDATE SET n = public.usr.n + excluded.n WHERE public.usr.id = 1 \
             RETURNING public.usr.n",
            "17",
        ),
        (
            "INSERT INTO app.\"User\" VALUES (1, 5) ON CONFLICT (id) \
             DO UPDATE SET n = app.\"User\".n + excluded.n RETURNING app.\"User\".n",
            "6",
        ),
        (
            "INSERT INTO app.\"User\" VALUES (1, 5) ON CONFLICT (id) \
             DO UPDATE SET n = \"User\".n + excluded.n RETURNING \"User\".n",
            "11",
        ),
        (
            "MERGE INTO usr USING src ON public.usr.id = public.src.id \
             WHEN MATCHED THEN UPDATE SET n = public.usr.n + 1 \
             RETURNING public.usr.id, public.usr.n, public.src.plain",
            "1:18:b 2:2:c",
        ),
        (
            "UPDATE other SET v = 1 FROM src WHERE other.id = src.id AND public.src.plain = 'b' \
             RETURNING public.other.v, public.src.plain",
            "1:b",
        ),
        (
            "UPDATE other SET v = 2 FROM src \
             WHERE public.other.id = src.id AND src.plain = 'b' RETURNING v",
            "2",
        ),
        (
            "DELETE FROM usr WHERE public.usr.id = 2 RETURNING public.usr.id",
            "2",
        ),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_bind_parameters_beside_the_full_name_of_the_target() {
    // Arrange
    let sql = "UPDATE usr SET n = $1 WHERE public.usr.id = $2 RETURNING public.usr.n";

    // Act
    let outcome = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        for setup in SETUP {
            session.rows(setup).await;
        }
        let prepared = session.prepare_error(sql).await;
        match prepared {
            Some(code) => Err(code),
            None => Ok(session.extended_rows(sql, &["30", "1"]).await),
        }
    });

    // Assert
    assert_eq!(outcome, Ok(vec![vec![Some("30".to_owned())]]));
}

#[test]
fn should_refuse_the_schema_of_another_table_with_42p01() {
    // Arrange
    let cases = [
        ("UPDATE usr SET n = 1 WHERE app.usr.id = 1", "42P01"),
        ("DELETE FROM usr WHERE app.usr.id = 1", "42P01"),
        ("UPDATE usr SET n = 1 RETURNING app.usr.n", "42P01"),
        (
            "INSERT INTO usr VALUES (1, 5) ON CONFLICT (id) DO UPDATE SET n = app.usr.n",
            "42P01",
        ),
        (
            "INSERT INTO usr VALUES (1, 5) ON CONFLICT (id) DO UPDATE SET n = 9 \
             WHERE app.usr.n = 1",
            "42P01",
        ),
        ("UPDATE usr AS u SET n = 1 WHERE public.usr.id = 1", "42P01"),
        (
            "MERGE INTO usr u USING src ON public.usr.id = src.id \
             WHEN MATCHED THEN UPDATE SET n = 1",
            "42P01",
        ),
        ("SELECT id, n FROM usr ORDER BY id", "1:1 2:2"),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_write_from_a_table_of_the_same_name_in_another_schema() {
    // Arrange
    let cases = [
        (
            "UPDATE public.usr SET n = app.usr.n FROM app.usr \
             WHERE public.usr.id = app.usr.id RETURNING public.usr.id, public.usr.n",
            "1:100",
        ),
        (
            "UPDATE app.usr SET n = public.usr.n + 1 FROM public.usr \
             WHERE app.usr.id = public.usr.id RETURNING app.usr.n",
            "101",
        ),
        (
            "UPDATE usr SET n = app.usr.n FROM app.usr WHERE public.usr.id = app.usr.id \
             RETURNING public.usr.n, app.usr.n",
            "101:101",
        ),
        (
            "UPDATE public.usr SET n = src.id FROM app.usr, src \
             WHERE public.usr.id = app.usr.id AND app.usr.id = src.id RETURNING public.usr.n",
            "1",
        ),
        (
            "UPDATE public.usr SET n = 3 FROM app.usr JOIN src ON usr.id = src.id \
             WHERE public.usr.id = app.usr.id RETURNING public.usr.n, src.plain",
            "3:b",
        ),
        (
            "UPDATE public.usr SET n = app.usr.n + 1 FROM app.usr \
             WHERE public.usr.id = app.usr.id \
             AND EXISTS (SELECT 1 FROM src WHERE src.id = app.usr.id) RETURNING public.usr.n",
            "102",
        ),
        (
            "UPDATE public.usr SET n = (SELECT max(u.n) FROM app.usr u WHERE u.id = public.usr.id) \
             FROM app.usr WHERE public.usr.id = app.usr.id RETURNING public.usr.n",
            "101",
        ),
        (
            "UPDATE public.usr SET n = 4 FROM app.usr WHERE public.usr.id = app.usr.id \
             RETURNING *",
            "1:4:1:101",
        ),
        (
            "UPDATE public.usr SET n = 5 FROM app.usr WHERE public.usr.id = app.usr.id \
             RETURNING app.usr.*",
            "1:101",
        ),
        (
            "DELETE FROM public.usr USING app.usr WHERE public.usr.id = app.usr.id \
             RETURNING public.usr.id, app.usr.n",
            "1:101",
        ),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}

#[test]
fn should_refuse_a_table_name_that_two_relations_of_a_write_have() {
    // Arrange
    let cases = [
        (
            "UPDATE public.usr SET n = 1 FROM app.usr WHERE usr.id = app.usr.id",
            "42P09",
        ),
        (
            "UPDATE public.usr SET n = usr.n FROM app.usr WHERE public.usr.id = app.usr.id",
            "42P09",
        ),
        (
            "UPDATE public.usr SET n = 1 FROM app.usr WHERE public.usr.id = app.usr.id \
             RETURNING usr.n",
            "42P09",
        ),
        (
            "DELETE FROM public.usr USING app.usr WHERE usr.id = 1",
            "42P09",
        ),
        (
            "UPDATE public.usr SET n = 1 FROM app.usr WHERE id = 1",
            "42702",
        ),
        (
            "UPDATE public.usr SET n = 1 FROM public.usr WHERE public.usr.id = 1",
            "42712",
        ),
        (
            "UPDATE public.usr SET n = 1 FROM usr WHERE public.usr.id = 1",
            "42712",
        ),
        (
            "MERGE INTO public.usr USING app.usr ON public.usr.id = app.usr.id \
             WHEN MATCHED THEN UPDATE SET n = app.usr.n",
            "42712",
        ),
        ("SELECT id, n FROM usr ORDER BY id", "1:1 2:2"),
    ];

    // Act
    let actual = answers(&cases);

    // Assert
    assert_eq!(actual, expected(&cases));
}
