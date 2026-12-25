//! Window functions inside expressions of the `SELECT` list and of `ORDER BY`
//! (#2339, #2311). The expected names, types and rows are those of
//! PostgreSQL 18.6.

use crate::support_pgwire as wire;
use crate::support_wire_sessions::{with_wire_fixture, WireSession};

const SETUP: [&str; 4] = [
    "CREATE TABLE t (id INT PRIMARY KEY, n INT, g TEXT)",
    "INSERT INTO t VALUES (1, 3, 'a'), (2, 5, 'a'), (3, NULL, 'b'), (4, 2, 'b')",
    "CREATE TABLE u (id INT PRIMARY KEY, x NUMERIC(8,2))",
    "INSERT INTO u VALUES (1, 1.50), (2, 2.25), (4, 4.00)",
];

/// Window expressions that are stored, or whose rows are.
const STORED: [&str; 4] = [
    "CREATE VIEW kept AS SELECT *, 2 * row_number() OVER (ORDER BY id DESC) AS k FROM t",
    "CREATE TABLE filled (id INT, step INT, n NUMERIC)",
    "INSERT INTO filled SELECT id, n - lag(n) OVER (ORDER BY id), 1.0 * sum(n) OVER () FROM t",
    "CREATE TABLE made AS SELECT id, n - lag(n) OVER (ORDER BY id) AS step FROM t",
];

/// A statement and its answer: `name:type` of each column, then the rows with
/// `-` for NULL. For a refused statement it is the SQLSTATE.
type Case = (&'static str, &'static str);

const EXPRESSIONS: [Case; 14] = [
    (
        "SELECT id, n - lag(n) OVER (ORDER BY id) FROM t ORDER BY id",
        "id:23 ?column?:23 | 1,- | 2,2 | 3,- | 4,-",
    ),
    (
        "SELECT id, 100.0 * n / sum(n) OVER () FROM t ORDER BY id",
        "id:23 ?column?:1700 | 1,30.0000000000000000 | 2,50.0000000000000000 | 3,- | 4,20.0000000000000000",
    ),
    (
        "SELECT id, coalesce(lag(n) OVER (ORDER BY id), 0) FROM t ORDER BY id",
        "id:23 coalesce:23 | 1,0 | 2,3 | 3,5 | 4,0",
    ),
    (
        "SELECT id, (sum(n) OVER (ORDER BY id))::text FROM t ORDER BY id",
        "id:23 sum:25 | 1,3 | 2,8 | 3,8 | 4,10",
    ),
    (
        "SELECT id, CASE WHEN row_number() OVER (ORDER BY id) = 1 THEN 'first' ELSE 'other' END FROM t ORDER BY id",
        "id:23 case:25 | 1,first | 2,other | 3,other | 4,other",
    ),
    (
        "SELECT id, (sum(n) OVER ()) FROM t ORDER BY id",
        "id:23 sum:20 | 1,10 | 2,10 | 3,10 | 4,10",
    ),
    (
        "SELECT id, count(*) OVER (PARTITION BY g) > 1 AS several, -sum(n) OVER w AS minus FROM t WINDOW w AS (ORDER BY id) ORDER BY id",
        "id:23 several:16 minus:20 | 1,t,-3 | 2,t,-8 | 3,t,-8 | 4,t,-10",
    ),
    (
        "SELECT id, lag(n) OVER w + lead(n) OVER w AS around, n BETWEEN lag(n) OVER w AND 9 AS grown FROM t WINDOW w AS (ORDER BY id) ORDER BY id",
        "id:23 around:23 grown:16 | 1,-,- | 2,-,t | 3,7,- | 4,-,-",
    ),
    (
        "SELECT id, lag(n) OVER w IS NULL AS missing, rank() OVER (ORDER BY g) IN (1, 2) AS leads FROM t WINDOW w AS (ORDER BY id) ORDER BY id",
        "id:23 missing:16 leads:16 | 1,t,t | 2,f,t | 3,f,f | 4,t,f",
    ),
    (
        "SELECT id, upper(g) || row_number() OVER (PARTITION BY g ORDER BY id) AS label FROM t ORDER BY id",
        "id:23 label:25 | 1,A1 | 2,A2 | 3,B1 | 4,B2",
    ),
    (
        "SELECT id, cast(sum(n) OVER (PARTITION BY g ORDER BY id ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) AS numeric(8,2)) FROM t ORDER BY id",
        "id:23 sum:1700 | 1,3.00 | 2,8.00 | 3,- | 4,2.00",
    ),
    (
        "SELECT id, CASE WHEN count(*) OVER () = 9 THEN 1 / (n - n) ELSE 7 END AS lazy FROM t ORDER BY id",
        "id:23 lazy:23 | 1,7 | 2,7 | 3,7 | 4,7",
    ),
    (
        "SELECT id, (SELECT max(x) FROM u WHERE u.id = t.id) - row_number() OVER (ORDER BY id) AS rest FROM t ORDER BY id",
        "id:23 rest:1700 | 1,0.50 | 2,0.25 | 3,- | 4,0.00",
    ),
    (
        "SELECT row_number() OVER () + 1 AS one",
        "one:20 | 2",
    ),
];

const ORDERS: [Case; 11] = [
    (
        "SELECT id FROM t ORDER BY row_number() OVER (ORDER BY id DESC)",
        "id:23 | 4 | 3 | 2 | 1",
    ),
    (
        "SELECT id, g FROM t ORDER BY lag(n) OVER (ORDER BY id) DESC NULLS LAST, id",
        "id:23 g:25 | 3,b | 2,a | 1,a | 4,b",
    ),
    (
        "SELECT id, n AS id_of FROM t ORDER BY count(n) OVER (PARTITION BY g), t.id DESC",
        "id:23 id_of:23 | 4,2 | 3,- | 2,5 | 1,3",
    ),
    (
        "SELECT id AS n, row_number() OVER (ORDER BY id) * 2 AS twice FROM t ORDER BY n DESC",
        "n:23 twice:20 | 4,8 | 3,6 | 2,4 | 1,2",
    ),
    (
        "SELECT id, n * 2 AS twice, n - lag(n) OVER (ORDER BY id) AS step FROM t ORDER BY step, 2",
        "id:23 twice:23 step:23 | 2,10,2 | 4,4,- | 1,6,- | 3,-,-",
    ),
    (
        "SELECT id FROM t ORDER BY rank() OVER (ORDER BY g) + id DESC LIMIT 2 OFFSET 1",
        "id:23 | 3 | 2",
    ),
    (
        "SELECT DISTINCT g, count(*) OVER (PARTITION BY g) + 0 AS size FROM t ORDER BY g DESC",
        "g:25 size:20 | b,2 | a,2",
    ),
    (
        "SELECT DISTINCT t.g, count(*) OVER (PARTITION BY g) + 0 FROM t ORDER BY g, count(*) OVER (PARTITION BY g) + 0",
        "g:25 ?column?:20 | a,2 | b,2",
    ),
    (
        "SELECT DISTINCT ON (count(n) OVER (PARTITION BY g)) id, g FROM t ORDER BY count(n) OVER (PARTITION BY g), id DESC",
        "id:23 g:25 | 4,b | 2,a",
    ),
    (
        "(SELECT id FROM t) ORDER BY row_number() OVER (ORDER BY id DESC)",
        "id:23 | 4 | 3 | 2 | 1",
    ),
    (
        "(SELECT id - row_number() OVER (ORDER BY id DESC) AS rest FROM t LIMIT 3) ORDER BY id DESC",
        "rest:20 | 3 | 1 | -1",
    ),
];

const GROUPS: [Case; 7] = [
    (
        "SELECT g, sum(n) * 100 / sum(sum(n)) OVER () AS share FROM t GROUP BY g ORDER BY g",
        "g:25 share:1700 | a,80.0000000000000000 | b,20.0000000000000000",
    ),
    (
        "SELECT g, count(*) - lag(count(*)) OVER (ORDER BY g) AS more, max(n) FROM t GROUP BY g HAVING count(*) > 1 ORDER BY max(n)",
        "g:25 more:20 max:23 | b,0,2 | a,-,5",
    ),
    (
        "SELECT upper(g) AS big, upper(g) || row_number() OVER (ORDER BY upper(g) DESC) AS label FROM t GROUP BY upper(g) ORDER BY 2",
        "big:25 label:25 | A,A2 | B,B1",
    ),
    (
        "SELECT upper(g) AS big, rank() OVER (ORDER BY count(*)) + 1 AS place FROM t GROUP BY big ORDER BY big",
        "big:25 place:20 | A,2 | B,2",
    ),
    (
        "SELECT t.g, sum(n) + row_number() OVER (ORDER BY g) FROM t GROUP BY 1 ORDER BY 1 DESC",
        "g:25 ?column?:20 | b,4 | a,9",
    ),
    (
        "SELECT g FROM t GROUP BY g ORDER BY sum(max(n)) OVER (ORDER BY g) DESC",
        "g:25 | b | a",
    ),
    (
        "SELECT max(n) - row_number() OVER () AS rest FROM t",
        "rest:20 | 4",
    ),
];

const STARS: [Case; 8] = [
    (
        "SELECT *, n - lag(n) OVER (ORDER BY id) AS step FROM t ORDER BY id",
        "id:23 n:23 g:25 step:23 | 1,3,a,- | 2,5,a,2 | 3,-,b,- | 4,2,b,-",
    ),
    (
        "SELECT t.*, row_number() OVER (ORDER BY id) + 1 AS next FROM t ORDER BY t.id DESC",
        "id:23 n:23 g:25 next:20 | 4,2,b,5 | 3,-,b,4 | 2,5,a,3 | 1,3,a,2",
    ),
    (
        "SELECT * FROM t ORDER BY row_number() OVER (ORDER BY id DESC)",
        "id:23 n:23 g:25 | 4,2,b | 3,-,b | 2,5,a | 1,3,a",
    ),
    (
        "SELECT u.*, rank() OVER (ORDER BY x) + 0 AS place, t.* FROM t JOIN u ON u.id = t.id ORDER BY x DESC",
        "id:23 x:1700 place:20 id:23 n:23 g:25 | 4,4.00,3,4,2,b | 2,2.25,2,2,5,a | 1,1.50,1,1,3,a",
    ),
    (
        "SELECT t.*, x - lag(x) OVER (ORDER BY x) AS step FROM t JOIN u ON u.id = t.id ORDER BY id DESC",
        "id:23 n:23 g:25 step:1700 | 4,2,b,1.75 | 2,5,a,0.75 | 1,3,a,-",
    ),
    (
        "SELECT *, count(*) OVER () + 1 AS more FROM t JOIN u ON u.id = t.id ORDER BY t.id",
        "id:23 n:23 g:25 id:23 x:1700 more:20 | 1,3,a,1,1.50,4 | 2,5,a,2,2.25,4 | 4,2,b,4,4.00,4",
    ),
    (
        "SELECT *, count(*) OVER () + 1 AS more FROM t JOIN u USING (id) ORDER BY id",
        "id:23 n:23 g:25 x:1700 more:20 | 1,3,a,1.50,4 | 2,5,a,2.25,4 | 4,2,b,4.00,4",
    ),
    (
        "SELECT 0 AS zero, a.*, -count(*) OVER () FROM t AS a(k) ORDER BY 2 DESC",
        "zero:23 k:23 n:23 g:25 ?column?:20 | 0,4,2,b,-4 | 0,3,-,b,-4 | 0,2,5,a,-4 | 0,1,3,a,-4",
    ),
];

const NESTED: [Case; 12] = [
    (
        "SELECT max(step) FROM (SELECT n - lag(n) OVER (ORDER BY id) AS step FROM t) d",
        "max:23 | 2",
    ),
    (
        "SELECT d.*, step + 1 AS next FROM (SELECT *, n - lag(n) OVER (ORDER BY id) AS step FROM t) d ORDER BY id",
        "id:23 n:23 g:25 step:23 next:23 | 1,3,a,-,- | 2,5,a,2,3 | 3,-,b,-,- | 4,2,b,-,-",
    ),
    (
        "WITH q AS (SELECT *, row_number() OVER (ORDER BY id DESC) * 10 AS place FROM t) SELECT id, place FROM q WHERE place > 10 ORDER BY place",
        "id:23 place:20 | 3,20 | 2,30 | 1,40",
    ),
    (
        "WITH q AS (SELECT id, n FROM t WHERE n > 2) SELECT id, sum(n) OVER () - n AS others FROM q ORDER BY id",
        "id:23 others:20 | 1,5 | 2,3",
    ),
    (
        "SELECT id, -row_number() OVER (ORDER BY id) AS k FROM t WHERE id < 3 UNION ALL SELECT id, 1 + rank() OVER (ORDER BY id) FROM u ORDER BY 1, 2",
        "id:23 k:20 | 1,-1 | 1,2 | 2,-2 | 2,3 | 4,4",
    ),
    (
        "SELECT id, (SELECT count(*) OVER () + t.n FROM u LIMIT 1) AS total FROM t ORDER BY id",
        "id:23 total:20 | 1,6 | 2,8 | 3,- | 4,5",
    ),
    (
        "SELECT t.id, l.k FROM t, LATERAL (SELECT x * row_number() OVER (ORDER BY x) AS k FROM u WHERE u.id <= t.id) l ORDER BY 1, 2",
        "id:23 k:1700 | 1,1.50 | 2,1.50 | 2,4.50 | 3,1.50 | 3,4.50 | 4,1.50 | 4,4.50 | 4,12.00",
    ),
    (
        "SELECT id FROM t WHERE id IN (SELECT 1 + row_number() OVER (ORDER BY id) FROM u) ORDER BY id",
        "id:23 | 2 | 3 | 4",
    ),
    (
        "SELECT id FROM t WHERE EXISTS (SELECT 1 FROM (SELECT *, 0 - row_number() OVER (ORDER BY id) AS k FROM u) d WHERE d.id = t.id AND d.k > -3) ORDER BY id",
        "id:23 | 1 | 2",
    ),
    (
        "SELECT id, k FROM kept ORDER BY id",
        "id:23 k:20 | 1,8 | 2,6 | 3,4 | 4,2",
    ),
    (
        "SELECT id, step, n FROM filled ORDER BY id",
        "id:23 step:23 n:1700 | 1,-,10.0 | 2,2,10.0 | 3,-,10.0 | 4,-,10.0",
    ),
    (
        "SELECT id, step FROM made ORDER BY id",
        "id:23 step:23 | 1,- | 2,2 | 3,- | 4,-",
    ),
];

const PARAMETERS: [(&str, &[&str], &str); 4] = [
    (
        "SELECT id, n - lag(n) OVER (ORDER BY id) + $1 AS step FROM t WHERE id > $2 ORDER BY id",
        &["10", "1"],
        "id:23 step:23 | 2,- | 3,- | 4,-",
    ),
    (
        "SELECT id, coalesce(lag(n, $1) OVER (ORDER BY id), $2) FROM t ORDER BY id",
        &["2", "-1"],
        "id:23 coalesce:23 | 1,-1 | 2,-1 | 3,3 | 4,5",
    ),
    (
        "SELECT id, $1 AS given FROM t ORDER BY row_number() OVER (ORDER BY id DESC) LIMIT $2",
        &["x", "2"],
        "id:23 given:25 | 4,x | 3,x",
    ),
    (
        "SELECT g, sum(n) * $1 / sum(sum(n)) OVER () AS share FROM t GROUP BY g HAVING count(*) > $2 ORDER BY g",
        &["100", "1"],
        "g:25 share:1700 | a,80.0000000000000000 | b,20.0000000000000000",
    ),
];

const REFUSED: [Case; 19] = [
    (
        "SELECT id FROM t WHERE row_number() OVER (ORDER BY id) = 1",
        "42P20",
    ),
    ("SELECT id FROM t WHERE 1 + sum(n) OVER () > 1", "42P20"),
    (
        "SELECT g FROM t GROUP BY g HAVING sum(count(*)) OVER () > 1",
        "42P20",
    ),
    (
        "SELECT count(*) FROM t GROUP BY rank() OVER (ORDER BY g)",
        "42P20",
    ),
    (
        "SELECT 1 + rank() OVER (ORDER BY g) FROM t GROUP BY 1",
        "42P20",
    ),
    (
        "SELECT 1 + rank() OVER (ORDER BY g) AS place FROM t GROUP BY place",
        "42P20",
    ),
    (
        "SELECT t.id FROM t JOIN u ON u.id = row_number() OVER ()",
        "42P20",
    ),
    ("SELECT id FROM t LIMIT count(*) OVER ()", "42P20"),
    ("SELECT id FROM t OFFSET count(*) OVER ()", "42P20"),
    ("VALUES (1, row_number() OVER ())", "42P20"),
    (
        "SELECT sum(row_number() OVER (ORDER BY n)) OVER () FROM t",
        "42P20",
    ),
    (
        "SELECT sum(n) OVER (ORDER BY row_number() OVER ()) FROM t",
        "42P20",
    ),
    (
        "SELECT count(*) FILTER (WHERE row_number() OVER () = 1) FROM t",
        "42P20",
    ),
    ("SELECT sum(lag(n) OVER (ORDER BY id)) FROM t", "42803"),
    (
        "SELECT g || row_number() OVER () FROM t GROUP BY id % 2",
        "42803",
    ),
    ("UPDATE t SET n = row_number() OVER ()", "42P20"),
    ("UPDATE t SET n = 0 WHERE row_number() OVER () = 1", "42P20"),
    ("DELETE FROM t WHERE row_number() OVER () = 1", "42P20"),
    (
        "INSERT INTO t VALUES (9, row_number() OVER (), 'z')",
        "42P20",
    ),
];

fn answer(frames: &[(u8, Vec<u8>)]) -> String {
    if let Some(code) = wire::error_code(frames) {
        return code;
    }
    let columns = frames
        .iter()
        .find(|(tag, _)| *tag == b'T')
        .map_or_else(Vec::new, |(_, payload)| {
            wire::parse_row_description(payload)
        })
        .iter()
        .map(|column| format!("{}:{}", column.name, column.type_oid))
        .collect::<Vec<_>>()
        .join(" ");
    let rows = wire::data_rows(frames).into_iter().map(|row| {
        let values = row
            .into_iter()
            .map(|value| value.unwrap_or_else(|| "-".to_owned()));
        values.collect::<Vec<_>>().join(",")
    });
    std::iter::once(columns)
        .chain(rows)
        .collect::<Vec<_>>()
        .join(" | ")
}

async fn prepare(session: &mut WireSession, statements: &[&str]) {
    for sql in statements {
        session.rows(sql).await;
    }
}

/// The answers to the statements of `cases`, each on its own.
fn answers(stored: &[&'static str], cases: &[Case]) -> Vec<String> {
    with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        prepare(&mut session, &SETUP).await;
        prepare(&mut session, stored).await;
        let mut found = Vec::new();
        for (sql, _) in cases {
            found.push(answer(&session.frames(sql).await));
        }
        found
    })
}

fn assert_answers(cases: &[Case], found: &[String]) {
    for ((sql, expected), found) in cases.iter().zip(found) {
        assert_eq!(found, expected, "{sql}");
    }
}

#[test]
fn should_compute_with_a_window_function_inside_an_expression() {
    // Arrange
    let cases = EXPRESSIONS;

    // Act
    let found = answers(&[], &cases);

    // Assert
    assert_answers(&cases, &found);
}

#[test]
fn should_sort_by_an_expression_that_holds_a_window_function() {
    // Arrange
    let cases = ORDERS;

    // Act
    let found = answers(&[], &cases);

    // Assert
    assert_answers(&cases, &found);
}

#[test]
fn should_compute_with_a_window_function_over_grouped_rows() {
    // Arrange
    let cases = GROUPS;

    // Act
    let found = answers(&[], &cases);

    // Assert
    assert_answers(&cases, &found);
}

#[test]
fn should_keep_the_columns_of_a_star_beside_a_window_expression() {
    // Arrange
    let cases = STARS;

    // Act
    let found = answers(&[], &cases);

    // Assert
    assert_answers(&cases, &found);
}

#[test]
fn should_read_a_window_expression_through_another_query() {
    // Arrange
    let cases = NESTED;

    // Act
    let found = answers(&STORED, &cases);

    // Assert
    assert_answers(&cases, &found);
}

#[test]
fn should_read_parameters_beside_a_window_function() {
    // Arrange
    let cases = PARAMETERS;

    // Act
    let found = with_wire_fixture(|fixture| async move {
        let mut session = fixture.connect().await;
        prepare(&mut session, &SETUP).await;
        let mut found = Vec::new();
        for (sql, parameters, _) in cases {
            let frames = vec![
                wire::parse_frame("", sql),
                wire::bind_frame("", "", parameters),
                wire::describe_portal_frame(""),
                wire::execute_frame(""),
                wire::sync_frame(),
            ];
            found.push(answer(&session.exchange(frames).await));
        }
        found
    });

    // Assert
    for ((sql, _, expected), found) in cases.iter().zip(&found) {
        assert_eq!(found, expected, "{sql}");
    }
}

#[test]
fn should_refuse_a_window_function_where_postgresql_does() {
    // Arrange
    let cases = REFUSED;

    // Act
    let found = answers(&[], &cases);

    // Assert
    assert_answers(&cases, &found);
}
