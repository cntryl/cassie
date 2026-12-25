//! A key that `MERGE` frees by deleting a row that no source row matched can go
//! to a row the same statement inserts.

use cassie::types::Value;

use super::support_sql_fixture::{sql_fixture, SqlFixture};

const INSERT: &str = "WHEN NOT MATCHED THEN INSERT (id, u, v) VALUES (src.id, src.u, src.v)";
/// No pair matches, so every target row is one that no source row matched.
const NO_PAIR: &str = "MERGE INTO held USING src ON src.id = held.id AND held.id > 5";

fn held_and_src(label: &str, held: &str, src: &str) -> SqlFixture {
    sql_fixture(
        label,
        &[
            "CREATE TABLE held (id INT PRIMARY KEY, u INT UNIQUE, v BIGINT)",
            "CREATE TABLE src (id INT PRIMARY KEY, u INT, v BIGINT)",
            &format!("INSERT INTO held VALUES {held}"),
            &format!("INSERT INTO src VALUES {src}"),
        ],
    )
}

fn held(fixture: &SqlFixture) -> Vec<(i64, i64, i64)> {
    fixture
        .rows("SELECT id, u, v FROM held ORDER BY id")
        .into_iter()
        .map(|row| match row.as_slice() {
            [Value::Int64(id), Value::Int64(u), Value::Int64(v)] => (*id, *u, *v),
            other => panic!("unexpected row: {other:?}"),
        })
        .collect()
}

/// Rows of `held`, or why a write failed.
type Outcome = Result<Vec<(i64, i64, i64)>, String>;

/// What each write leaves in `held`.
fn outcomes(cases: &[(&str, &str, String)]) -> Vec<(String, Outcome)> {
    cases
        .iter()
        .enumerate()
        .map(|(number, (rows, source, write))| {
            let fixture = held_and_src(&format!("merge_key_reuse_{number}"), rows, source);
            let outcome = match fixture.execute(write) {
                Ok(_) => Ok(held(&fixture)),
                Err(error) => Err(error.to_string()),
            };
            (write.clone(), outcome)
        })
        .collect()
}

#[test]
fn should_give_a_key_that_merge_deletes_by_source_to_a_row_it_inserts() {
    // Arrange
    let delete = "WHEN NOT MATCHED BY SOURCE THEN DELETE";
    let cases = [
        (
            "(1, 5, 10)",
            "(1, 5, 100)",
            format!("{NO_PAIR} {INSERT} {delete}"),
        ),
        (
            "(1, 5, 10)",
            "(2, 5, 100)",
            format!("{NO_PAIR} {INSERT} {delete}"),
        ),
        (
            "(1, 5, 10), (2, 6, 20), (3, 7, 30)",
            "(1, 5, 100), (3, 8, 300)",
            format!(
                "MERGE INTO held USING src ON src.id = held.id AND held.id > 2 {INSERT} \
                 WHEN MATCHED THEN UPDATE SET v = src.v \
                 WHEN NOT MATCHED BY SOURCE AND held.v < 15 THEN DELETE \
                 WHEN NOT MATCHED BY SOURCE THEN UPDATE SET v = held.v + 1"
            ),
        ),
    ];

    // Act
    let actual = outcomes(&cases);

    // Assert
    let expected = [
        vec![(1, 5, 100)],
        vec![(2, 5, 100)],
        vec![(1, 5, 100), (2, 6, 21), (3, 7, 300)],
    ];
    assert_eq!(
        actual,
        cases
            .iter()
            .zip(expected)
            .map(|((_, _, write), rows)| (write.clone(), Ok(rows)))
            .collect::<Vec<_>>()
    );
}

#[test]
fn should_return_both_rows_of_a_key_that_merge_deletes_then_inserts() {
    // Arrange
    let fixture = held_and_src("merge_key_reuse_returning", "(1, 5, 10)", "(1, 5, 100)");

    // Act
    let result = fixture.execute(&format!(
        "{NO_PAIR} {INSERT} WHEN NOT MATCHED BY SOURCE THEN DELETE \
         RETURNING merge_action(), held.id, held.v"
    ));

    // Assert
    let mut rows = result.expect("the freed key is inserted").rows().to_vec();
    rows.sort_by_key(|row| format!("{:?}", row.first()));
    assert_eq!(
        rows,
        vec![
            vec![
                Value::String("DELETE".to_owned()),
                Value::Int64(1),
                Value::Int64(10),
            ],
            vec![
                Value::String("INSERT".to_owned()),
                Value::Int64(1),
                Value::Int64(100),
            ],
        ]
    );
}

#[test]
fn should_reuse_a_key_that_merge_deletes_inside_a_transaction() {
    // Arrange
    let fixture = held_and_src("merge_key_reuse_transaction", "(1, 5, 10)", "(1, 5, 100)");
    fixture.execute("BEGIN").expect("begin");

    // Act
    let merged = fixture.execute(&format!(
        "{NO_PAIR} {INSERT} WHEN NOT MATCHED BY SOURCE THEN DELETE"
    ));

    // Assert
    merged.expect("the freed key is inserted");
    fixture.execute("COMMIT").expect("commit");
    assert_eq!(held(&fixture), vec![(1, 5, 100)]);
}

#[test]
fn should_refuse_a_key_that_merge_does_not_free() {
    // Arrange
    let cases = [
        (
            "(1, 5, 10)",
            "(1, 6, 100)",
            format!("{NO_PAIR} {INSERT} WHEN NOT MATCHED BY SOURCE AND held.v > 50 THEN DELETE"),
        ),
        (
            "(1, 5, 10)",
            "(2, 7, 100), (3, 7, 200)",
            format!("{NO_PAIR} {INSERT} WHEN NOT MATCHED BY SOURCE THEN DELETE"),
        ),
    ];

    // Act
    let refused = outcomes(&cases)
        .into_iter()
        .map(|(_, outcome)| outcome.is_err_and(|error| error.contains("unique constraint")))
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(refused, vec![true, true]);
}

#[test]
fn should_cascade_a_by_source_delete_to_a_row_that_merge_inserts_below_it() {
    // Arrange
    let fixture = sql_fixture(
        "merge_key_reuse_cascade",
        &[
            "CREATE TABLE held (id INT PRIMARY KEY, parent INT, \
             FOREIGN KEY (parent) REFERENCES held(id) ON DELETE CASCADE)",
            "CREATE TABLE src (id INT PRIMARY KEY, parent INT)",
            "INSERT INTO held VALUES (1, NULL)",
            "INSERT INTO src VALUES (2, 1)",
        ],
    );

    // Act
    let merged = fixture.execute(
        "MERGE INTO held USING src ON src.id = held.id \
         WHEN NOT MATCHED THEN INSERT (id, parent) VALUES (src.id, src.parent) \
         WHEN NOT MATCHED BY SOURCE THEN DELETE",
    );

    // Assert
    merged.expect("the delete cascades to the inserted row");
    assert_eq!(
        fixture.rows("SELECT id FROM held"),
        Vec::<Vec<Value>>::new()
    );
}
