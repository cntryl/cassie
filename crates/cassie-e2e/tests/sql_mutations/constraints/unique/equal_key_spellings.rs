//! Two rows are duplicates when their values are equal, however they are
//! written and wherever the first row is: in storage or in the transaction.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;
use cassie_runtime::CassieError;

/// A column type and two spellings of one value.
const SPELLINGS: [(&str, &str, &str); 8] = [
    ("NUMERIC", "1.50", "1.5"),
    ("NUMERIC(10,2)", "1.50", "1.5"),
    ("REAL", "1.25", "1.250"),
    ("DOUBLE PRECISION", "2", "2.0"),
    ("CHAR(4)", "'ab'", "'ab '"),
    ("DATE", "'2024-01-02'", "'2024-1-2'"),
    (
        "TIMESTAMP",
        "'2024-01-02 03:04:05'",
        "'2024-01-02 03:04:05.000'",
    ),
    (
        "UUID",
        "'A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11'",
        "'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'",
    ),
];

fn keyed_table(data_type: &str) -> SqlFixture {
    sql_fixture(
        "equal-key-spellings",
        &[&format!(
            "CREATE TABLE keyed (n INT PRIMARY KEY, k {data_type} UNIQUE)"
        )],
    )
}

fn integers(fixture: &SqlFixture, sql: &str) -> Vec<Value> {
    fixture
        .execute(sql)
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .rows()
        .iter()
        .flatten()
        .cloned()
        .collect()
}

fn is_duplicate<T>(result: &Result<T, CassieError>) -> bool {
    matches!(result, Err(CassieError::UniqueViolation { .. }))
}

#[test]
fn should_reject_a_respelled_key_that_the_transaction_staged() {
    for (data_type, first, second) in SPELLINGS {
        // Arrange
        let fixture = keyed_table(data_type);
        fixture.execute("BEGIN").expect("begin");
        fixture
            .execute(&format!("INSERT INTO keyed VALUES (1, {first})"))
            .expect("stage the first spelling");

        // Act
        let duplicate = fixture.execute(&format!("INSERT INTO keyed VALUES (2, {second})"));
        fixture.execute("ROLLBACK").expect("rollback");

        // Assert
        assert!(is_duplicate(&duplicate), "{data_type}: {duplicate:?}");
    }
}

#[test]
fn should_reject_a_respelled_key_within_one_statement() {
    for (data_type, first, second) in SPELLINGS {
        // Arrange
        let fixture = keyed_table(data_type);

        // Act
        let duplicate = fixture.execute(&format!(
            "INSERT INTO keyed VALUES (1, {first}), (2, {second})"
        ));
        let stored = integers(&fixture, "SELECT count(*) FROM keyed");

        // Assert
        assert!(is_duplicate(&duplicate), "{data_type}: {duplicate:?}");
        assert_eq!(stored, [Value::Int64(0)], "{data_type}");
    }
}

#[test]
fn should_resolve_a_respelled_upsert_against_the_row_the_transaction_staged() {
    for (data_type, first, second) in SPELLINGS {
        // Arrange
        let fixture = keyed_table(data_type);
        fixture.execute("BEGIN").expect("begin");
        fixture
            .execute(&format!("INSERT INTO keyed VALUES (1, {first})"))
            .expect("stage the first spelling");

        // Act
        let resolved = [
            format!("INSERT INTO keyed VALUES (2, {second}) ON CONFLICT (k) DO NOTHING"),
            format!("INSERT INTO keyed VALUES (3, {second}) ON CONFLICT DO NOTHING"),
            format!("INSERT INTO keyed VALUES (4, {second}) ON CONFLICT (k) DO UPDATE SET n = EXCLUDED.n"),
        ]
        .map(|sql| fixture.execute(&sql).map(|_| ()));
        fixture.execute("COMMIT").expect("commit");

        // Assert
        assert!(
            resolved.iter().all(Result::is_ok),
            "{data_type}: {resolved:?}"
        );
        assert_eq!(
            integers(&fixture, "SELECT n FROM keyed"),
            [Value::Int64(4)],
            "{data_type}"
        );
    }
}

#[test]
fn should_compare_an_omitted_column_as_null_when_nulls_are_not_distinct() {
    // Arrange
    let tables = [
        &["CREATE TABLE keyed (n INT PRIMARY KEY, k TEXT UNIQUE NULLS NOT DISTINCT)"][..],
        &[
            "CREATE TABLE keyed (n INT PRIMARY KEY, k TEXT)",
            "CREATE UNIQUE INDEX keyed_k ON keyed (k) NULLS NOT DISTINCT",
        ],
    ];

    for setup in tables {
        let stored = sql_fixture("omitted-null-stored", setup);
        let staged = sql_fixture("omitted-null-staged", setup);
        stored
            .execute("INSERT INTO keyed (n) VALUES (1)")
            .expect("store the only NULL");
        staged.execute("BEGIN").expect("begin");
        staged
            .execute("INSERT INTO keyed VALUES (1, NULL)")
            .expect("stage the only NULL");

        // Act
        let stored_duplicates = [
            "INSERT INTO keyed (n) VALUES (2)",
            "INSERT INTO keyed VALUES (3, NULL)",
        ]
        .map(|sql| stored.execute(sql));
        let staged_duplicate = staged.execute("INSERT INTO keyed (n) VALUES (2)");
        staged.execute("ROLLBACK").expect("rollback");

        // Assert
        assert!(stored_duplicates.iter().all(is_duplicate), "{setup:?}");
        assert!(is_duplicate(&staged_duplicate), "{setup:?}");
        assert_eq!(
            integers(&stored, "SELECT n FROM keyed"),
            [Value::Int64(1)],
            "{setup:?}"
        );
    }
}

#[test]
fn should_compare_by_the_new_type_when_a_dropped_column_name_is_used_again() {
    // Arrange
    let numbers = sql_fixture(
        "readded-numeric",
        &[
            "CREATE TABLE keyed (n INT PRIMARY KEY, k TEXT)",
            "ALTER TABLE keyed DROP COLUMN k",
            "ALTER TABLE keyed ADD COLUMN k NUMERIC UNIQUE",
            "INSERT INTO keyed VALUES (1, 1.50)",
        ],
    );
    let texts = sql_fixture(
        "readded-text",
        &[
            "CREATE TABLE keyed (n INT PRIMARY KEY, k JSONB)",
            "ALTER TABLE keyed DROP COLUMN k",
            "ALTER TABLE keyed ADD COLUMN k TEXT UNIQUE",
        ],
    );

    // Act
    let respelled = numbers.execute("INSERT INTO keyed VALUES (2, 1.5)");
    let nulls = texts.execute("INSERT INTO keyed VALUES (1, NULL), (2, NULL)");

    // Assert
    assert!(is_duplicate(&respelled), "{respelled:?}");
    assert!(nulls.is_ok(), "text NULLs are distinct: {nulls:?}");
}
