//! An `INSERT` without a column list gives its values to the first columns, and
//! the others take their default.

use cassie::types::Value;

use super::support_sql_fixture::{sql_fixture, SqlFixture};

const TABLE: &str = "CREATE TABLE f (a INT, b INT DEFAULT 4, c TEXT)";

/// A stored row of `f`.
type Row = (i64, Option<i64>, Option<String>);

fn fixture(label: &str, setup: &[&str]) -> SqlFixture {
    let mut statements = vec![TABLE];
    statements.extend_from_slice(setup);
    sql_fixture(&format!("insert_short_values_{label}"), &statements)
}

fn stored(fixture: &SqlFixture) -> Vec<Row> {
    fixture
        .rows("SELECT a, b, c FROM f ORDER BY a")
        .into_iter()
        .map(|row| match row.as_slice() {
            [Value::Int64(a), b, c] => (
                *a,
                match b {
                    Value::Int64(b) => Some(*b),
                    Value::Null => None,
                    other => panic!("unexpected b: {other:?}"),
                },
                match c {
                    Value::String(c) => Some(c.clone()),
                    Value::Null => None,
                    other => panic!("unexpected c: {other:?}"),
                },
            ),
            other => panic!("unexpected row: {other:?}"),
        })
        .collect()
}

#[test]
fn should_give_the_columns_after_the_last_value_their_default() {
    // Arrange
    let writes = [
        ("INSERT INTO f VALUES (1)", vec![(1, Some(4))]),
        ("INSERT INTO f SELECT 2", vec![(2, Some(4))]),
        (
            "INSERT INTO f VALUES (1), (2)",
            vec![(1, Some(4)), (2, Some(4))],
        ),
        (
            "INSERT INTO f VALUES (1, DEFAULT), (2, 5)",
            vec![(1, Some(4)), (2, Some(5))],
        ),
        (
            "INSERT INTO f SELECT 1 UNION ALL SELECT 2",
            vec![(1, Some(4)), (2, Some(4))],
        ),
        (
            "INSERT INTO f VALUES (1) ON CONFLICT DO NOTHING",
            vec![(1, Some(4))],
        ),
        ("INSERT INTO f VALUES (1, NULL)", vec![(1, None)]),
        (
            "WITH w AS (SELECT 5 AS x) INSERT INTO f SELECT x FROM w",
            vec![(5, Some(4))],
        ),
        (
            "INSERT INTO f SELECT * FROM (SELECT 6, 7) s",
            vec![(6, Some(7))],
        ),
    ];

    // Act
    let actual = writes
        .iter()
        .enumerate()
        .map(|(number, (write, _))| {
            let fixture = fixture(&number.to_string(), &[]);
            let outcome = fixture
                .execute(write)
                .map(|_| stored(&fixture))
                .map_err(|error| error.to_string());
            (*write, outcome)
        })
        .collect::<Vec<_>>();

    // Assert
    let expected = writes
        .iter()
        .map(|(write, rows)| {
            let rows = rows.iter().map(|(a, b)| (*a, *b, None)).collect::<Vec<_>>();
            (*write, Ok(rows))
        })
        .collect::<Vec<_>>();
    assert_eq!(actual, expected);
}

#[test]
fn should_return_the_defaults_of_a_short_insert() {
    // Arrange
    let fixture = fixture("returning", &[]);

    // Act
    let result = fixture.execute("INSERT INTO f VALUES (3), (4) RETURNING a, b, c");

    // Assert
    assert_eq!(
        result.expect("insert").rows(),
        &[
            vec![Value::Int64(3), Value::Int64(4), Value::Null],
            vec![Value::Int64(4), Value::Int64(4), Value::Null],
        ]
    );
}

#[test]
fn should_copy_a_narrower_table_that_declares_its_id() {
    // Arrange
    let fixture = fixture(
        "declared_id",
        &[
            "CREATE TABLE g (id INT PRIMARY KEY, x INT)",
            "INSERT INTO g VALUES (7, 8)",
        ],
    );

    // Act
    let result = fixture.execute("INSERT INTO f SELECT * FROM g");

    // Assert
    result.expect("insert");
    assert_eq!(stored(&fixture), vec![(7, Some(8), None)]);
}

#[test]
fn should_read_a_value_for_a_boolean_column_of_a_short_insert() {
    // Arrange
    let fixture = fixture("boolean", &["CREATE TABLE g (flag BOOLEAN, n INT)"]);

    // Act
    let result = fixture.execute("INSERT INTO g VALUES ('yes')");

    // Assert
    result.expect("insert");
    assert_eq!(
        fixture.rows("SELECT flag, n FROM g"),
        vec![vec![Value::Bool(true), Value::Null]]
    );
}

#[test]
fn should_refuse_values_that_do_not_fit_the_columns() {
    // Arrange
    let writes = [
        (
            "INSERT INTO f VALUES (1, 2, 'x', 4)",
            "more expressions than target columns",
        ),
        (
            "INSERT INTO f SELECT 1, 2, 'x', 4",
            "more expressions than target columns",
        ),
        (
            "INSERT INTO f VALUES (1), (2, 5)",
            "VALUES lists must all be the same length",
        ),
    ];
    let fixture = fixture("refused", &[]);

    // Act
    let actual = writes
        .iter()
        .map(|(write, message)| {
            let refused = fixture
                .execute(write)
                .is_err_and(|error| error.to_string().contains(message));
            (*write, refused)
        })
        .collect::<Vec<_>>();

    // Assert
    let expected = writes
        .iter()
        .map(|(write, _)| (*write, true))
        .collect::<Vec<_>>();
    assert_eq!(actual, expected);
    assert_eq!(stored(&fixture), Vec::<Row>::new());
}

#[test]
fn should_keep_a_hidden_row_identity_out_of_a_column_that_is_not_named() {
    // Arrange
    let fixture = sql_fixture(
        "insert_short_values_identity",
        &[
            "CREATE TABLE g (x TEXT)",
            "CREATE TABLE h (x TEXT, y TEXT, z TEXT DEFAULT 'none')",
            "INSERT INTO g VALUES ('x1')",
        ],
    );

    // Act
    let result = fixture.execute("INSERT INTO h SELECT * FROM g");

    // Assert
    result.expect("insert");
    assert_eq!(
        fixture.rows("SELECT x, y, z FROM h"),
        vec![vec![
            Value::String("x1".to_owned()),
            Value::Null,
            Value::String("none".to_owned()),
        ]]
    );
}
