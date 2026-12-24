//! A view, a materialized view, a table made by `CREATE TABLE AS` and the
//! source of a joined write name an unaliased function column as PostgreSQL
//! does, however the function is written (#2280).

use cassie::types::Value;

use crate::support_sql_fixture::{sql_fixture, SqlFixture};

fn relation_fixture(label: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE nov (id INT)",
            "INSERT INTO nov VALUES (1), (2)",
            "CREATE TABLE held (id INT PRIMARY KEY, v INT)",
            "INSERT INTO held VALUES (1, 0)",
        ],
    )
}

fn read(fixture: &SqlFixture, sql: &str) -> Result<Vec<Vec<Value>>, String> {
    fixture
        .execute(sql)
        .map(|result| result.rows().to_vec())
        .map_err(|error| error.to_string())
}

fn one(value: i64) -> Vec<Vec<Value>> {
    vec![vec![Value::Int64(value)]]
}

fn texts(values: &[&str]) -> Vec<Vec<Value>> {
    values
        .iter()
        .map(|value| vec![Value::String((*value).to_string())])
        .collect()
}

/// The names that `information_schema.columns` shows for `table`.
fn declared(fixture: &SqlFixture, table: &str) -> Result<Vec<Vec<Value>>, String> {
    read(
        fixture,
        &format!(
            "SELECT column_name FROM information_schema.columns \
             WHERE table_name = '{table}' ORDER BY ordinal_position"
        ),
    )
}

#[test]
fn should_name_a_view_function_column_as_postgresql_does() {
    // Arrange
    let fixture = relation_fixture("view_function_names");
    let setup = [
        "CREATE VIEW vm AS SELECT MAX(id) FROM nov",
        "CREATE VIEW vu AS SELECT COALESCE(MAX(id), 0), Upper('a'), Trim(' b '), ARRAY[1] FROM nov",
        "CREATE VIEW vs AS SELECT MAX(id) FROM nov UNION SELECT MIN(id) FROM nov",
    ];

    // Act
    let created = setup.map(|sql| read(&fixture, sql).map(|_| ()));
    let by_name = read(&fixture, "SELECT max FROM vm");
    let union = read(&fixture, "SELECT max FROM vs ORDER BY max");
    let single = declared(&fixture, "vm");
    let several = declared(&fixture, "vu");

    // Assert
    assert_eq!(created, [Ok(()), Ok(()), Ok(())]);
    assert_eq!(by_name, Ok(one(2)));
    assert_eq!(
        union,
        Ok(vec![vec![Value::Int64(1)], vec![Value::Int64(2)]])
    );
    assert_eq!(single, Ok(texts(&["max"])));
    assert_eq!(several, Ok(texts(&["coalesce", "upper", "btrim", "array"])));
}

#[test]
fn should_name_a_new_table_function_column_as_postgresql_does() {
    // Arrange
    let fixture = relation_fixture("table_as_function_names");
    let setup = [
        "CREATE TABLE ct AS SELECT COUNT(*) FROM nov",
        "PREPARE smallest AS SELECT MIN(id) FROM nov",
        "CREATE TABLE cp AS EXECUTE smallest",
    ];

    // Act
    let created = setup.map(|sql| read(&fixture, sql).map(|_| ()));
    let counted = read(&fixture, "SELECT count FROM ct");
    let prepared = read(&fixture, "SELECT min FROM cp");
    let names = declared(&fixture, "ct");

    // Assert
    assert_eq!(created, [Ok(()), Ok(()), Ok(())]);
    assert_eq!(counted, Ok(one(2)));
    assert_eq!(prepared, Ok(one(1)));
    assert_eq!(names, Ok(texts(&["count"])));
}

#[test]
fn should_name_a_materialized_view_function_column_as_postgresql_does() {
    // Arrange
    let fixture = relation_fixture("materialized_function_names");
    let created = read(
        &fixture,
        "CREATE MATERIALIZED VIEW mv AS SELECT SUM(id), Count(id) FROM nov",
    )
    .map(|_| ());

    // Act
    let built = read(&fixture, "SELECT sum, count FROM mv");
    let refreshed = read(&fixture, "REFRESH MATERIALIZED VIEW mv").map(|_| ());
    let rebuilt = read(&fixture, "SELECT sum, count FROM mv");

    // Assert
    let expected: Result<Vec<Vec<Value>>, String> =
        Ok(vec![vec![Value::Int64(3), Value::Int64(2)]]);
    assert_eq!(created, Ok(()));
    assert_eq!(built, expected);
    assert_eq!(refreshed, Ok(()));
    assert_eq!(rebuilt, expected);
}

#[test]
fn should_read_a_joined_write_source_function_column_by_name() {
    // Arrange
    let fixture = relation_fixture("joined_write_function_names");
    let steps = [
        (
            "UPDATE held SET v = q.count FROM (SELECT COUNT(*) FROM nov) q",
            "SELECT v FROM held",
            2,
        ),
        (
            "UPDATE held SET v = q.max + 10 FROM (SELECT * FROM (SELECT MAX(id) FROM nov) x) q",
            "SELECT v FROM held",
            12,
        ),
        (
            "UPDATE held SET v = q.max + r.min FROM (SELECT MAX(id) FROM nov) q, \
             (SELECT MIN(id) FROM nov) r",
            "SELECT v FROM held",
            3,
        ),
        (
            "MERGE INTO held USING (SELECT MIN(id) FROM nov) q ON held.id = q.min \
             WHEN MATCHED THEN UPDATE SET v = q.min + 20",
            "SELECT v FROM held",
            21,
        ),
        (
            "DELETE FROM held USING (SELECT COUNT(*) FROM nov) q WHERE held.v = q.count + 19",
            "SELECT count(*) FROM held",
            0,
        ),
    ];

    // Act
    let results =
        steps.map(|(write, check, _)| (read(&fixture, write).map(|_| ()), read(&fixture, check)));

    // Assert
    for ((write, _, expected), result) in steps.into_iter().zip(results) {
        assert_eq!(result, (Ok(()), Ok(one(expected))), "{write}");
    }
}

#[test]
fn should_keep_the_capitals_of_a_quoted_alias_in_a_new_relation() {
    // Arrange
    let fixture = relation_fixture("quoted_alias_function_names");
    let setup = [
        "CREATE VIEW vq AS SELECT MAX(id) AS \"MaX\" FROM nov",
        "CREATE TABLE cq AS SELECT Count(*) AS \"Total\" FROM nov",
    ];

    // Act
    let created = setup.map(|sql| read(&fixture, sql).map(|_| ()));
    let view = read(&fixture, "SELECT \"MaX\" FROM vq");
    let table = read(&fixture, "SELECT \"Total\" FROM cq");
    let names = declared(&fixture, "vq");

    // Assert
    assert_eq!(created, [Ok(()), Ok(())]);
    assert_eq!(view, Ok(one(2)));
    assert_eq!(table, Ok(one(2)));
    assert_eq!(names, Ok(texts(&["MaX"])));
}
