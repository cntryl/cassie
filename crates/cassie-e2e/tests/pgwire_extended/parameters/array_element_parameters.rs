//! An undeclared parameter inside `ARRAY[...]` of a write takes the type of the
//! other elements (#2346). Types and values are those of `PostgreSQL` 18.6.

use crate::support_wire_sessions::{with_wire_fixture, Rows, WireSession};

const INT8: i32 = 20;
const INT4: i32 = 23;
const TEXT: i32 = 25;
const FLOAT8: i32 = 701;
const NUMERIC: i32 = 1700;

const SETUP: [&str; 2] = [
    "CREATE TABLE t (id INT PRIMARY KEY, f FLOAT[], i INT[], n NUMERIC[], s TEXT[], \
     x FLOAT, k BIGINT, w TEXT)",
    "INSERT INTO t VALUES (1, '{1}', '{1}', '{1}', '{a}', 2.5, 5, 'a')",
];

/// A write, its parameters, the described types, the column that it wrote and
/// the value that the column then holds.
type Write = (
    &'static str,
    &'static [&'static str],
    &'static [i32],
    &'static str,
    &'static str,
);

type Outcome = (&'static str, Vec<i32>, String);

async fn seed(session: &mut WireSession) {
    for statement in SETUP {
        session.rows(statement).await;
    }
}

fn render(rows: Rows) -> String {
    rows.into_iter()
        .map(|row| {
            let cells = row.into_iter().map(Option::unwrap_or_default);
            cells.collect::<Vec<_>>().join(",")
        })
        .collect::<Vec<_>>()
        .join("|")
}

/// Runs each write on new rows, with no declared parameter type.
fn write(writes: &'static [Write]) -> Vec<Outcome> {
    writes
        .iter()
        .map(|(sql, parameters, _, check, _)| {
            with_wire_fixture(move |fixture| async move {
                let mut session = fixture.connect().await;
                seed(&mut session).await;
                let (described, _) = session.described_rows(sql, &[], parameters).await;
                (*sql, described, render(session.rows(check).await))
            })
        })
        .collect()
}

fn expected(writes: &[Write]) -> Vec<Outcome> {
    writes
        .iter()
        .map(|(sql, _, types, _, left)| (*sql, types.to_vec(), (*left).to_owned()))
        .collect()
}

const F: &str = "SELECT f FROM t WHERE id = 1";
const I: &str = "SELECT i FROM t WHERE id = 1";
const N: &str = "SELECT n FROM t WHERE id = 1";

const ELEMENTS: [Write; 13] = [
    (
        "UPDATE t SET n = ARRAY[1.5, $1]",
        &["2"],
        &[NUMERIC],
        N,
        "{1.5,2}",
    ),
    ("UPDATE t SET i = ARRAY[1, $1]", &["4"], &[INT4], I, "{1,4}"),
    (
        "UPDATE t SET n = ARRAY[$1, 2.5]",
        &["4"],
        &[NUMERIC],
        N,
        "{4,2.5}",
    ),
    (
        "UPDATE t SET f = ARRAY[x, $1]",
        &["2"],
        &[FLOAT8],
        F,
        "{2.5,2}",
    ),
    ("UPDATE t SET i = ARRAY[$1, k]", &["2"], &[INT8], I, "{2,5}"),
    (
        "UPDATE t SET f = ARRAY[$1::float8, $2]",
        &["2.5", "3.5"],
        &[FLOAT8, FLOAT8],
        F,
        "{2.5,3.5}",
    ),
    (
        "UPDATE t SET n = ARRAY[ARRAY[1.5, $1]]",
        &["2"],
        &[NUMERIC],
        N,
        "{{1.5,2}}",
    ),
    (
        "UPDATE t SET i = ARRAY[$1, NULL, 3]",
        &["2"],
        &[INT4],
        I,
        "{2,NULL,3}",
    ),
    (
        "UPDATE t SET i = ARRAY['7', $1, 2]",
        &["2"],
        &[INT4],
        I,
        "{7,2,2}",
    ),
    (
        "UPDATE t SET i = ARRAY[abs(k), $1]",
        &["2"],
        &[INT8],
        I,
        "{5,2}",
    ),
    (
        "DELETE FROM t WHERE i = ARRAY[$1, 7]",
        &["0"],
        &[INT4],
        I,
        "{1}",
    ),
    (
        "UPDATE t SET i = ARRAY[$1]::int[]",
        &["7"],
        &[INT4],
        I,
        "{7}",
    ),
    (
        "UPDATE t SET f = CAST(ARRAY[$1, 2] AS float[])",
        &["2.5"],
        &[FLOAT8],
        F,
        "{2.5,2}",
    ),
];

const OTHER_WRITES: [Write; 3] = [
    (
        "INSERT INTO t (id, n) VALUES (2, ARRAY[1.5, $1])",
        &["2"],
        &[NUMERIC],
        "SELECT n FROM t WHERE id = 2",
        "{1.5,2}",
    ),
    (
        "INSERT INTO t (id, i) SELECT 4, ARRAY[$1, 2]",
        &["7"],
        &[INT4],
        "SELECT i FROM t WHERE id = 4",
        "{7,2}",
    ),
    (
        "INSERT INTO t (id, i) VALUES (1, '{}') \
         ON CONFLICT (id) DO UPDATE SET i = ARRAY[$1, 9]",
        &["8"],
        &[INT4],
        I,
        "{8,9}",
    ),
];

/// The array is inside another expression, or beside another kind of sibling.
const NESTED_MIXED: [Write; 9] = [
    (
        "UPDATE t SET f = ARRAY[(SELECT k), $1]",
        &["2"],
        &[INT8],
        F,
        "{5,2}",
    ),
    (
        "UPDATE t SET f = ARRAY[(SELECT max(u.x) FROM t u), (SELECT u.k FROM t u), $1]",
        &["2.25"],
        &[FLOAT8],
        F,
        "{2.5,5,2.25}",
    ),
    (
        "UPDATE t SET f = ARRAY[abs(1.5), $1]",
        &["2.25"],
        &[NUMERIC],
        F,
        "{1.5,2.25}",
    ),
    (
        "UPDATE t SET f = ARRAY[(SELECT 1.5), $1]",
        &["2.25"],
        &[NUMERIC],
        F,
        "{1.5,2.25}",
    ),
    (
        "UPDATE t SET f = CASE WHEN true THEN ARRAY[1.5, $1] END",
        &["2.25"],
        &[NUMERIC],
        F,
        "{1.5,2.25}",
    ),
    (
        "UPDATE t SET f = array_append(ARRAY[1.5, $1], 3.5)",
        &["2.25"],
        &[NUMERIC],
        F,
        "{1.5,2.25,3.5}",
    ),
    (
        "UPDATE t SET (f, i) = (ARRAY[1.5, $1], ARRAY[$2, 7])",
        &["2.25", "3"],
        &[NUMERIC, 23],
        F,
        "{1.5,2.25}",
    ),
    (
        "UPDATE t SET f = ARRAY[1.5, $1 + 1]",
        &["2"],
        &[23],
        F,
        "{1.5,3}",
    ),
    (
        "INSERT INTO t (id, f) SELECT 2, ARRAY[1.5, $1]",
        &["2.25"],
        &[NUMERIC],
        "SELECT f FROM t WHERE id = 2",
        "{1.5,2.25}",
    ),
];

const MIXED_TARGETS: [Write; 4] = [
    (
        "UPDATE t SET f = ARRAY[1.5, $1]",
        &["2.25"],
        &[NUMERIC],
        F,
        "{1.5,2.25}",
    ),
    (
        "INSERT INTO t (id, f) VALUES (2, ARRAY[1.5, $1])",
        &["2.25"],
        &[NUMERIC],
        "SELECT f FROM t WHERE id = 2",
        "{1.5,2.25}",
    ),
    (
        "MERGE INTO t USING (SELECT 1 AS id) q ON q.id = t.id \
         WHEN MATCHED THEN UPDATE SET f = ARRAY[1.5, $1]",
        &["2.25"],
        &[NUMERIC],
        F,
        "{1.5,2.25}",
    ),
    (
        "MERGE INTO t USING (SELECT 2 AS id) q ON q.id = t.id \
         WHEN NOT MATCHED THEN INSERT (id, f) VALUES (q.id, ARRAY[1.5, $1])",
        &["2.25"],
        &[NUMERIC],
        "SELECT f FROM t WHERE id = 2",
        "{1.5,2.25}",
    ),
];

/// Text elements, and those that another context has typed already.
const TEXTS: [Write; 6] = [
    (
        "UPDATE t SET s = ARRAY['a', $1]",
        &["b"],
        &[TEXT],
        "SELECT s FROM t",
        "{a,b}",
    ),
    (
        "UPDATE t SET s = ARRAY[$1]",
        &["c"],
        &[TEXT],
        "SELECT s FROM t",
        "{c}",
    ),
    (
        "UPDATE t SET i = ARRAY[$1] WHERE k = $1",
        &["5"],
        &[INT8],
        I,
        "{5}",
    ),
    (
        "INSERT INTO t (id, s) SELECT 4, ARRAY[$1]",
        &["q"],
        &[TEXT],
        "SELECT s FROM t WHERE id = 4",
        "{q}",
    ),
    (
        "DELETE FROM t WHERE w = ANY(ARRAY[$1, $2])",
        &["a", "z"],
        &[TEXT, TEXT],
        "SELECT id FROM t",
        "",
    ),
    (
        "DELETE FROM t WHERE s = ARRAY[$1]",
        &["a"],
        &[TEXT],
        "SELECT id FROM t",
        "",
    ),
];

#[test]
fn should_type_a_parameter_in_an_array_of_an_update() {
    // Arrange
    let writes = &ELEMENTS;

    // Act
    let outcomes = write(writes);

    // Assert
    assert_eq!(outcomes, expected(writes));
}

#[test]
fn should_type_a_parameter_in_an_array_of_an_insert() {
    // Arrange
    let writes = &OTHER_WRITES;

    // Act
    let outcomes = write(writes);

    // Assert
    assert_eq!(outcomes, expected(writes));
}

/// Refs #2346.
#[test]
fn should_keep_the_common_array_element_type_before_write_target_coercion() {
    // Arrange
    let writes = &MIXED_TARGETS;

    // Act
    let outcomes = write(writes);

    // Assert
    assert_eq!(outcomes, expected(writes));
}

/// Refs #2346.
#[test]
fn should_type_a_parameter_from_its_siblings_inside_other_expressions() {
    // Arrange
    let writes = &NESTED_MIXED;

    // Act
    let outcomes = write(writes);

    // Assert
    assert_eq!(outcomes, expected(writes));
}

/// Refs #2346.
#[test]
fn should_type_a_parameter_in_a_query_array_from_its_concrete_sibling() {
    // Arrange
    let sql = "SELECT ARRAY[1.5, $1]";

    // Act
    let (described, rows) = with_wire_fixture(move |fixture| async move {
        let mut session = fixture.connect().await;
        session.described_rows(sql, &[], &["2.25"]).await
    });

    // Assert
    assert_eq!(
        (described, render(rows)),
        (vec![NUMERIC], "{1.5,2.25}".to_owned())
    );
}

#[test]
fn should_type_a_parameter_alone_in_an_array_as_text() {
    // Arrange
    let writes = &TEXTS;

    // Act
    let outcomes = write(writes);

    // Assert
    assert_eq!(outcomes, expected(writes));
}

#[test]
fn should_type_a_parameter_in_a_returned_array() {
    // Arrange
    let sql = "UPDATE t SET i = ARRAY[1, $1] RETURNING ARRAY[$2, id]";

    // Act
    let (described, rows) = with_wire_fixture(move |fixture| async move {
        let mut session = fixture.connect().await;
        seed(&mut session).await;
        session.described_rows(sql, &[], &["4", "3"]).await
    });

    // Assert
    assert_eq!(
        (described, render(rows)),
        (vec![INT4, INT4], "{3,1}".to_owned())
    );
}

/// `PostgreSQL` makes each of these arrays a `text[]` and refuses it beside the
/// numbers, so no row may change.
#[test]
fn should_refuse_a_lone_parameter_in_an_array_beside_numbers() {
    // Arrange
    let statements = [
        "UPDATE t SET i = ARRAY[$1]",
        "DELETE FROM t WHERE k = ANY(ARRAY[$1])",
    ];

    // Act
    let outcomes = statements.map(|sql| {
        with_wire_fixture(move |fixture| async move {
            let mut session = fixture.connect().await;
            seed(&mut session).await;
            let frames = session.exchange(execute_one(sql, "5")).await;
            let refused = crate::support_pgwire::error_code(&frames).is_some();
            (refused, render(session.rows(I).await))
        })
    });

    // Assert
    assert_eq!(outcomes, statements.map(|_| (true, "{1}".to_owned())));
}

fn execute_one(sql: &str, parameter: &str) -> Vec<Vec<u8>> {
    vec![
        crate::support_pgwire::parse_frame("", sql),
        crate::support_pgwire::bind_frame("", "", &[parameter]),
        crate::support_pgwire::execute_frame(""),
        crate::support_pgwire::sync_frame(),
    ]
}
