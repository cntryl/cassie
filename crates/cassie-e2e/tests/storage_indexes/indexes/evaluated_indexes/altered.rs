//! An index over a column whose type changes.

use super::{ids, outcome, plan, run};
use crate::support_sql_fixture::{sql_fixture, SqlFixture};

const DUPLICATE: &str = "23505";

#[test]
fn should_check_an_index_before_a_column_gets_another_type() {
    // Arrange
    let instant = "TIMESTAMPTZ USING '2024-01-01Z'::timestamptz";
    let refusals = [
        // The text of the new type depends on the session.
        ("v INT", "INDEX a_i ON a ((v::text))", instant, "42P17"),
        (
            "v INT",
            "INDEX a_i ON a (id) WHERE v::text = '5'",
            instant,
            "42P17",
        ),
        // A new value has no key.
        (
            "v NUMERIC",
            "INDEX a_i ON a ((1 / v))",
            "NUMERIC USING v - v",
            "22012",
        ),
        // The unique keys of documents have another form.
        (
            "v TEXT",
            "UNIQUE INDEX a_i ON a ((CASE WHEN id > 0 THEN v END))",
            "JSONB USING v::jsonb",
            "0A000",
        ),
    ];

    for (column, index, change, refusal) in refusals {
        let fixture = sql_fixture(
            "evaluated-index-altered",
            &[
                &format!("CREATE TABLE a (id INT PRIMARY KEY, {column})"),
                "INSERT INTO a VALUES (1, '5'), (2, '6')",
                &format!("CREATE {index}"),
            ],
        );

        // Act
        let altered = outcome(
            &fixture,
            &format!("ALTER TABLE a ALTER COLUMN v TYPE {change}"),
        );

        // Assert
        assert_eq!(altered, refusal, "{index}");
        let unchanged = ids(
            &fixture,
            "SELECT id FROM a WHERE v = '5' OR v = '6' ORDER BY id",
        );
        assert_eq!(unchanged, Ok(vec![1, 2]), "{index}");
    }
}

/// A table with a unique index over an expression of `v` and another one with
/// a condition on it.
fn indexed(data_type: &str) -> SqlFixture {
    sql_fixture(
        "evaluated-index-wider",
        &[
            &format!("CREATE TABLE a (id INT PRIMARY KEY, k INT, v {data_type})"),
            "CREATE UNIQUE INDEX a_next ON a ((v + 1))",
            "CREATE UNIQUE INDEX a_large ON a (k) WHERE v * 2 > 10",
            "INSERT INTO a VALUES (1, 1, 5), (2, 2, 6)",
        ],
    )
}

#[test]
fn should_give_an_index_the_operators_of_the_new_type_of_a_column() {
    // Arrange
    let changes = [
        ("INT", "BIGINT", "5000000000", "5000000001"),
        ("SMALLINT", "INT", "70000", "70001"),
        ("INT", "NUMERIC", "2.5", "3.5"),
        ("BIGINT", "INT", "70000", "70001"),
    ];

    for (from, to, value, next) in changes {
        let fixture = indexed(from);
        let insert = |id, k, v: &str| {
            let sql = format!("INSERT INTO a VALUES ({id}, {k}, {v})");
            outcome(&fixture, &sql)
        };
        let before = insert(3, 3, "5");

        // Act
        let altered = outcome(
            &fixture,
            &format!("ALTER TABLE a ALTER COLUMN v TYPE {to} USING v::{to}"),
        );

        // Assert
        let context = format!("{from} to {to}");
        assert_eq!([before.as_str(), &altered], [DUPLICATE, "ok"], "{context}");
        let kept = insert(3, 3, "6");
        let new = insert(3, 3, value);
        let repeated = insert(4, 4, value);
        assert_eq!(
            [kept.as_str(), &new, &repeated],
            [DUPLICATE, "ok", DUPLICATE],
            "{context}"
        );
        let covered = insert(4, 2, "7");
        let not_covered = insert(4, 2, "1");
        assert_eq!(
            [covered.as_str(), &not_covered],
            [DUPLICATE, "ok"],
            "{context}"
        );
        for (key, id) in [("7", 2), (next, 3)] {
            let read = format!("SELECT id FROM a WHERE v + 1 = {key}");
            assert_eq!(ids(&fixture, &read), Ok(vec![id]), "{context}: {read}");
            let plan = plan(&fixture, &read);
            assert!(plan.contains("a_next"), "{context}: {plan}");
        }
    }
}

#[test]
fn should_change_the_type_of_an_indexed_column_with_the_transaction() {
    // Arrange
    let fixture = indexed("INT");
    let alter = "ALTER TABLE a ALTER COLUMN v TYPE BIGINT USING v::BIGINT";
    let insert = "INSERT INTO a VALUES (3, 3, 5000000000)";
    let read = "SELECT id FROM a WHERE v + 1 = 5000000001";

    // Act
    run(&fixture, &["BEGIN", alter, insert]);
    let within = ids(&fixture, read);
    let kept = ids(&fixture, "SELECT id FROM a WHERE v + 1 = 7");
    run(&fixture, &["ROLLBACK"]);
    let rolled_back = [
        outcome(&fixture, insert),
        outcome(&fixture, "INSERT INTO a VALUES (3, 3, 6)"),
    ];
    run(&fixture, &["BEGIN", alter, insert, "COMMIT"]);
    let committed = [
        outcome(&fixture, "INSERT INTO a VALUES (4, 4, 5000000000)"),
        outcome(&fixture, "INSERT INTO a VALUES (4, 4, 6)"),
        outcome(&fixture, "INSERT INTO a VALUES (4, 3, 7)"),
    ];

    // Assert
    assert_eq!(within, Ok(vec![3]));
    assert_eq!(kept, Ok(vec![2]));
    assert_eq!(rolled_back, ["22003", DUPLICATE]);
    assert_eq!(committed, [DUPLICATE; 3]);
    assert_eq!(ids(&fixture, read), Ok(vec![3]));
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
    assert_eq!([duplicate.as_str(), &accepted], [DUPLICATE, "ok"]);
}

#[test]
fn should_derive_the_type_of_an_absolute_value_from_the_new_type() {
    // Arrange
    let wide = ["-5000000000", "5000000000", "5000000001"];
    let precise = ["-2.4", "2.4", "2.3"];
    let cases = [
        ("abs(v)", "BIGINT", wide, "ok"),
        ("@ v", "BIGINT", wide, "ok"),
        ("abs(v)::bigint", "BIGINT", wide, "ok"),
        ("abs(v)", "NUMERIC", precise, "ok"),
        ("@ v", "NUMERIC", precise, "ok"),
        ("abs(v) + 1", "NUMERIC", precise, "ok"),
        // This cast was written, so that both are 2.
        ("abs(v)::bigint", "NUMERIC", precise, DUPLICATE),
    ];

    for (expression, data_type, [first, equal, other], expected) in cases {
        let fixture = sql_fixture(
            "evaluated-index-absolute",
            &[
                "CREATE TABLE a (id INT PRIMARY KEY, v INT)",
                &format!("CREATE UNIQUE INDEX a_v ON a (({expression}))"),
                "INSERT INTO a VALUES (1, -7)",
            ],
        );

        // Act
        let outcomes = [
            format!("ALTER TABLE a ALTER COLUMN v TYPE {data_type} USING v::{data_type}"),
            format!("INSERT INTO a VALUES (2, {first})"),
            format!("INSERT INTO a VALUES (3, {equal})"),
            format!("INSERT INTO a VALUES (3, {equal}) ON CONFLICT (({expression})) DO NOTHING"),
            format!("INSERT INTO a VALUES (4, {other})"),
        ]
        .map(|sql| outcome(&fixture, &sql));

        // Assert
        assert_eq!(
            outcomes,
            ["ok", "ok", DUPLICATE, "ok", expected],
            "{expression} as {data_type}"
        );
    }
}

#[test]
fn should_change_a_type_after_another_column_of_an_index_is_dropped() {
    // Arrange
    let fixture = sql_fixture(
        "evaluated-index-dropped-column",
        &[
            "CREATE TABLE a (id INT PRIMARY KEY, x INT, v INT)",
            "CREATE UNIQUE INDEX a_sum ON a ((x + v))",
            "CREATE UNIQUE INDEX a_v ON a ((v + 1))",
            "INSERT INTO a VALUES (1, 1, 5)",
        ],
    );

    // Act
    let outcomes = [
        "ALTER TABLE a DROP COLUMN x, ALTER COLUMN v TYPE BIGINT USING v::BIGINT",
        "INSERT INTO a VALUES (2, 5000000000)",
        "INSERT INTO a VALUES (3, 5000000000)",
        "DROP INDEX a_sum",
    ]
    .map(|sql| outcome(&fixture, sql));

    // Assert
    assert_eq!(outcomes[..3], ["ok", "ok", DUPLICATE]);
    assert_ne!(outcomes[3], "ok");
}
