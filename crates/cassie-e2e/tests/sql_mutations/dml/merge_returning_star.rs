//! `MERGE ... RETURNING *` lists the columns of the source before those of the
//! target. `UPDATE ... FROM` and `DELETE ... USING` keep the target first.

use cassie::types::Value;

use super::support_sql_fixture::sql_fixture;

/// A statement, the column names it returns and the values of its one row.
type Case = (&'static str, &'static str, &'static [i64]);

/// The column names and the values that a statement returned, or why it failed.
type Outcome = Result<(String, Vec<i64>), String>;

/// The outcome of each statement.
type Outcomes = Vec<(&'static str, Outcome)>;

fn integer(value: &Value) -> i64 {
    match value {
        Value::Int64(value) => *value,
        Value::Null => -1,
        other => panic!("unexpected value: {other:?}"),
    }
}

fn outcome(number: usize, statement: &str) -> Outcome {
    let fixture = sql_fixture(
        &format!("merge_returning_star_{number}"),
        &[
            "CREATE TABLE n (id INT PRIMARY KEY, r INT)",
            "CREATE TABLE t (tid INT PRIMARY KEY, a INT)",
            "INSERT INTO n VALUES (1, 0)",
            "INSERT INTO t VALUES (1, 7)",
        ],
    );
    let result = fixture
        .execute(statement)
        .map_err(|error| error.to_string())?;
    let names = result
        .columns()
        .iter()
        .map(|column| column.name.as_str())
        .collect::<Vec<_>>()
        .join(",");
    let [row] = result.rows() else {
        return Err(format!("{} rows", result.rows().len()));
    };
    Ok((names, row.iter().map(integer).collect()))
}

fn check(cases: &[Case]) -> (Outcomes, Outcomes) {
    let actual = cases
        .iter()
        .enumerate()
        .map(|(number, (statement, ..))| (*statement, outcome(number, statement)))
        .collect();
    let expected = cases
        .iter()
        .map(|(statement, names, values)| (*statement, Ok(((*names).to_string(), values.to_vec()))))
        .collect();
    (actual, expected)
}

#[test]
fn should_list_the_source_columns_first_in_merge_returning_star() {
    // Arrange
    let cases: [Case; 5] = [
        (
            "MERGE INTO n USING t ON n.id = t.tid \
             WHEN MATCHED THEN UPDATE SET r = 5 RETURNING *",
            "tid,a,id,r",
            &[1, 7, 1, 5],
        ),
        (
            "MERGE INTO n USING t ON n.id = t.tid \
             WHEN MATCHED THEN UPDATE SET r = 5 RETURNING *, n.id",
            "tid,a,id,r,id",
            &[1, 7, 1, 5, 1],
        ),
        (
            "MERGE INTO n AS x USING (VALUES (1, 3)) s(k, v) ON x.id = s.k \
             WHEN MATCHED THEN DELETE RETURNING *",
            "k,v,id,r",
            &[1, 3, 1, 0],
        ),
        (
            "MERGE INTO n USING n AS o ON n.id = o.id \
             WHEN MATCHED THEN UPDATE SET r = 5 RETURNING *",
            "id,r,id,r",
            &[1, 0, 1, 5],
        ),
        (
            "MERGE INTO n USING t ON n.id = t.tid + 1 \
             WHEN NOT MATCHED THEN INSERT VALUES (t.tid + 1, t.a) RETURNING *",
            "tid,a,id,r",
            &[1, 7, 2, 7],
        ),
    ];

    // Act
    let (actual, expected) = check(&cases);

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_keep_the_column_order_of_a_merge_read_from_a_with_query() {
    // Arrange
    let cases: [Case; 2] = [
        (
            "WITH m AS (MERGE INTO n USING t ON n.id = t.tid \
             WHEN MATCHED THEN UPDATE SET r = 5 RETURNING *) SELECT * FROM m",
            "tid,a,id,r",
            &[1, 7, 1, 5],
        ),
        (
            "WITH m(p, q, u, v) AS (MERGE INTO n USING t ON n.id = t.tid \
             WHEN MATCHED THEN UPDATE SET r = 5 RETURNING *) SELECT p, q, u, v FROM m",
            "p,q,u,v",
            &[1, 7, 1, 5],
        ),
    ];

    // Act
    let (actual, expected) = check(&cases);

    // Assert
    assert_eq!(actual, expected);
}

#[test]
fn should_keep_the_target_columns_first_where_postgres_does() {
    // Arrange
    let cases: [Case; 5] = [
        (
            "UPDATE n SET r = 5 FROM t WHERE n.id = t.tid RETURNING *",
            "id,r,tid,a",
            &[1, 5, 1, 7],
        ),
        (
            "DELETE FROM n USING t WHERE n.id = t.tid RETURNING *",
            "id,r,tid,a",
            &[1, 0, 1, 7],
        ),
        (
            "MERGE INTO n USING t ON n.id = t.tid \
             WHEN MATCHED THEN UPDATE SET r = 5 RETURNING n.*",
            "id,r",
            &[1, 5],
        ),
        (
            "MERGE INTO n USING t ON n.id = t.tid \
             WHEN MATCHED THEN UPDATE SET r = 5 RETURNING t.*",
            "tid,a",
            &[1, 7],
        ),
        (
            "MERGE INTO n USING t ON n.id = t.tid \
             WHEN MATCHED THEN UPDATE SET r = 5 RETURNING n.*, t.*",
            "id,r,tid,a",
            &[1, 5, 1, 7],
        ),
    ];

    // Act
    let (actual, expected) = check(&cases);

    // Assert
    assert_eq!(actual, expected);
}
