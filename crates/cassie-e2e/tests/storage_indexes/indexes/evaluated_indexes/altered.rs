//! An index over a column whose type changes.

use super::{ids, outcome, run};
use crate::support_sql_fixture::sql_fixture;

#[test]
fn should_check_an_index_before_a_column_gets_another_type() {
    // Arrange
    let refusals = [
        // The text of the new type depends on the session.
        (
            "v INT",
            "((v::text))",
            "TIMESTAMPTZ USING '2024-01-01Z'::timestamptz",
            "42P17",
        ),
        // The new type needs another operator.
        ("v INT", "((v + 1))", "NUMERIC USING v::numeric", "0A000"),
        (
            "v INT",
            "(id) WHERE v + 1 > 5",
            "NUMERIC USING v::numeric",
            "0A000",
        ),
        // A new value has no key.
        ("v NUMERIC", "((1 / v))", "NUMERIC USING v - v", "22012"),
    ];

    for (column, index, change, refusal) in refusals {
        let fixture = sql_fixture(
            "evaluated-index-altered",
            &[
                &format!("CREATE TABLE a (id INT PRIMARY KEY, {column})"),
                "INSERT INTO a VALUES (1, 5), (2, 6)",
                &format!("CREATE INDEX a_i ON a {index}"),
            ],
        );

        // Act
        let changed = outcome(
            &fixture,
            &format!("ALTER TABLE a ALTER COLUMN v TYPE {change}"),
        );

        // Assert
        assert_eq!(changed, refusal, "{index}");
        let unchanged = ids(
            &fixture,
            "SELECT id FROM a WHERE v = 5 OR v = 6 ORDER BY id",
        );
        assert_eq!(unchanged, Ok(vec![1, 2]), "{index}");
    }
}

#[test]
fn should_compute_the_keys_of_the_new_values_of_a_column() {
    // Arrange
    let fixture = sql_fixture(
        "evaluated-index-new-values",
        &[
            "CREATE TABLE a (id INT PRIMARY KEY, v TEXT, w INT)",
            "INSERT INTO a VALUES (1, 'Ab', 1), (2, 'Cd', 2)",
            "CREATE UNIQUE INDEX a_v ON a ((lower(v)))",
            "CREATE UNIQUE INDEX a_w ON a ((w + 1))",
        ],
    );

    // Act
    run(
        &fixture,
        &["ALTER TABLE a ALTER COLUMN v TYPE VARCHAR(20) USING v || 'x'"],
    );
    let found = ids(&fixture, "SELECT id FROM a WHERE lower(v) = 'abx'");
    let duplicate = outcome(&fixture, "INSERT INTO a VALUES (3, 'CDX', 3)");
    let accepted = outcome(&fixture, "INSERT INTO a VALUES (3, 'cd', 3)");

    // Assert
    assert_eq!(found, Ok(vec![1]));
    assert_eq!([duplicate, accepted], ["23505", "ok"].map(str::to_owned));
}
