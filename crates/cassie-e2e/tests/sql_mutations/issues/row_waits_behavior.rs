//! Open issues of writes that wait for a row: each test shows the right answers.

use crate::support_sql_script::{answer_of, on, sql, Database};

/// Refs #2103.
#[test]
fn should_store_the_values_of_a_copy_after_the_owner_of_its_row() {
    // Arrange
    let mut database = Database::with(&["CREATE TABLE d (k TEXT, v INT, w INT)"]);
    let copy = "COPY d (_id, k, v, w) FROM STDIN";
    let script = [
        sql(copy).copy_input("x1\tq\t7\t1\n").completes("COPY 1"),
        sql("BEGIN").completes("BEGIN"),
        sql("UPDATE d SET w = 2 WHERE k = 'q'").completes("UPDATE 1"),
        on("b", copy).copy_input("x1\tq\t8\t9\n").waits(),
        sql("COMMIT").completes("COMMIT"),
        answer_of("b").completes("COPY 1"),
        sql("SELECT k, v, w FROM d").returns(&["q|8|9"]),
    ];

    // Act
    let differences = database.differences(&script);

    // Assert
    assert!(differences.is_empty(), "{differences}");
}
