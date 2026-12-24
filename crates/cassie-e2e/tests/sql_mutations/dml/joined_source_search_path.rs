//! A bare table name that a joined write reads is the one the session's search
//! path finds, not any table of that name in another schema. The rows are those
//! PostgreSQL 18.6 returns.

use cassie::types::Value;

use super::support_sql_fixture::{sql_fixture, SqlFixture};

/// Schemas with a table of the name and other columns. There are many, so that
/// no catalog order can pick the right table by luck.
const OTHERS: [&str; 12] = [
    "d01", "d02", "d03", "d04", "d05", "d06", "d07", "d08", "d09", "d10", "d11", "d12",
];

/// The rows a statement returns and the `v` that `held` keeps, each as an offset
/// from the `v` of the table that the bare name stands for. `None` is no row.
const CASES: [(&str, Option<i64>, Option<i64>); 13] = [
    (
        "MERGE INTO held USING b AS y ON y.id = held.id WHEN MATCHED THEN UPDATE SET v = y.v",
        None,
        Some(0),
    ),
    (
        "MERGE INTO held USING b ON b.id = held.id WHEN MATCHED THEN UPDATE SET v = b.v",
        None,
        Some(0),
    ),
    (
        "UPDATE held SET v = y.v FROM b AS y WHERE y.id = held.id",
        None,
        Some(0),
    ),
    (
        "UPDATE held SET v = b.v FROM b WHERE b.id = held.id RETURNING b.v",
        Some(0),
        Some(0),
    ),
    (
        "DELETE FROM held USING b WHERE b.id = held.id AND b.v > 0",
        None,
        None,
    ),
    (
        "UPDATE held SET v = y.v FROM (SELECT * FROM b) AS y WHERE y.id = held.id",
        None,
        Some(0),
    ),
    (
        "UPDATE held SET v = c.v FROM (WITH c AS (SELECT id, v FROM b) SELECT * FROM c) AS c \
         WHERE c.id = held.id",
        None,
        Some(0),
    ),
    (
        "WITH c AS (SELECT id, v FROM b) UPDATE held SET v = c.v FROM c WHERE c.id = held.id",
        None,
        Some(0),
    ),
    (
        "MERGE INTO held USING (SELECT 2 AS id) x ON x.id = held.id \
         WHEN MATCHED THEN UPDATE SET v = held.v + (SELECT max(v) FROM b)",
        None,
        Some(20),
    ),
    (
        "INSERT INTO held VALUES (2, 0) ON CONFLICT (id) DO UPDATE SET v = (SELECT max(v) FROM b)",
        None,
        Some(0),
    ),
    (
        "MERGE INTO held USING b AS y ON y.id = held.id \
         WHEN MATCHED THEN UPDATE SET v = y.v RETURNING y.v + 1",
        Some(1),
        Some(0),
    ),
    (
        "WITH u AS (UPDATE held SET v = y.v FROM b AS y WHERE y.id = held.id RETURNING y.v) \
         SELECT v + 1 FROM u",
        Some(1),
        Some(0),
    ),
    (
        "WITH u AS (UPDATE held SET v = y.v FROM (SELECT * FROM b) AS y WHERE y.id = held.id \
         RETURNING y.v) SELECT v + 1 FROM u",
        Some(1),
        Some(0),
    ),
];

/// `public.b` holds 7777 and `picked.b` holds 555.
fn fixture() -> SqlFixture {
    let mut setup = vec![
        "CREATE TABLE held (id INT PRIMARY KEY, v BIGINT)".to_owned(),
        "INSERT INTO held VALUES (2, 20)".to_owned(),
        "CREATE SCHEMA picked".to_owned(),
        "CREATE TABLE picked.b (id INT PRIMARY KEY, v BIGINT)".to_owned(),
        "INSERT INTO picked.b VALUES (2, 555)".to_owned(),
    ];
    for schema in OTHERS {
        setup.push(format!("CREATE SCHEMA {schema}"));
        setup.push(format!(
            "CREATE TABLE {schema}.b (id INT PRIMARY KEY, w TEXT)"
        ));
    }
    setup.push("CREATE TABLE b (id INT PRIMARY KEY, v BIGINT)".to_owned());
    setup.push("INSERT INTO b VALUES (2, 7777)".to_owned());
    let mut fixture = sql_fixture("joined-source-search-path", &[]);
    // Schemas are told apart only in a started database.
    fixture.cassie.startup().expect("start Cassie");
    fixture.session = fixture.cassie.create_session("tester", None);
    for sql in &setup {
        fixture.execute(sql).expect("setup");
    }
    fixture
}

type Rows = Vec<Vec<Value>>;

/// Each statement, what it returns and what `held` then holds.
type Outcomes = Vec<(&'static str, Result<(Rows, Rows), String>)>;

/// Runs each statement on its own catalog, whose order differs every time.
fn outcomes(search_path: &str) -> Outcomes {
    CASES
        .iter()
        .map(|(sql, _, _)| {
            let fixture = fixture();
            fixture
                .execute(&format!("SET search_path = {search_path}"))
                .expect("search path");
            let outcome = fixture
                .execute(sql)
                .map(|result| {
                    let held = fixture.rows("SELECT id, v FROM public.held");
                    (result.rows().to_vec(), held)
                })
                .map_err(|error| error.to_string());
            (*sql, outcome)
        })
        .collect()
}

fn expected(found: i64) -> Outcomes {
    CASES
        .iter()
        .map(|(sql, returns, keeps)| {
            let returned: Rows = returns
                .iter()
                .map(|offset| vec![Value::Int64(found + offset)])
                .collect();
            let held: Rows = keeps
                .iter()
                .map(|offset| vec![Value::Int64(2), Value::Int64(found + offset)])
                .collect();
            (*sql, Ok((returned, held)))
        })
        .collect()
}

#[test]
fn should_join_the_table_of_the_default_search_path() {
    // Arrange
    let expected = expected(7777);

    // Act
    let actual = outcomes("public");

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_join_the_table_of_a_changed_search_path() {
    // Arrange
    let expected = expected(555);

    // Act
    let actual = outcomes("picked, public");

    // Assert
    assert_eq!(actual, expected);
}
