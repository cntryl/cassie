//! A string constant takes the type of the value it is compared with, wherever
//! the comparison stands, and text compares as text whatever it looks like.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

/// One row in `item` and the same row in `twin`.
fn tables(label: &str) -> SqlFixture {
    let fixture = sql_fixture(label, &[]);
    for table in ["item", "twin"] {
        fixture
            .execute(&format!(
                "CREATE TABLE {table} (id INTEGER, u UUID, b BYTEA, d DATE, \
                 n NUMERIC(10,2), r REAL, f DOUBLE PRECISION, x TEXT)"
            ))
            .unwrap();
        fixture
            .execute(&format!(
                "INSERT INTO {table} VALUES (7, 'abcdef00-0000-0000-0000-000000000001', \
                 '\\xab01', '2024-01-02', 7.5, 0.1, 0.1, '2024-01-02T03:04:05Z')"
            ))
            .unwrap();
    }
    fixture
}

/// Comparisons that hold for the row, with constants in unusual spellings.
const TRUE_FOR_THE_ROW: [&str; 11] = [
    "{}.u = 'ABCDEF00-0000-0000-0000-000000000001'",
    "{}.u IN ('ABCDEF00000000000000000000000001')",
    "{}.u = ANY('{ABCDEF00-0000-0000-0000-000000000001}')",
    "NOT ({}.u <> 'ABCDEF00-0000-0000-0000-000000000001')",
    "{}.b = '\\xAB01'",
    "{}.d = '20240102'",
    "{}.id = ' 7'",
    "{}.id + 1 = '8'",
    "{}.n < '7.501'",
    "{}.f = '0.1'",
    "{}.r IN (0.1, 7.5)",
];

fn holds(condition: &str, table: &str) -> String {
    condition.replace("{}", table)
}

#[test]
fn should_type_constants_in_every_clause_of_a_query() {
    // Arrange
    let fixture = tables("typed_constants_clauses");
    let one = vec![vec![Value::Int64(1)]];

    for condition in TRUE_FOR_THE_ROW {
        let item = holds(condition, "item");
        let twin = holds(condition, "twin");
        let queries = [
            format!("SELECT count(*) FROM item WHERE {item}"),
            format!("SELECT count(twin.id) FROM item LEFT JOIN twin ON {twin}"),
            format!("SELECT CASE WHEN {item} THEN 1 ELSE 0 END FROM item"),
            format!("SELECT count(*) FILTER (WHERE {item}) FROM item"),
            format!("SELECT sum(CASE WHEN {item} THEN 1 ELSE 0 END) OVER () FROM item"),
            format!(
                "SELECT count(*) FROM (SELECT 1 FROM item \
                 GROUP BY id, u, b, d, n, r, f HAVING {item}) AS grouped"
            ),
            format!(
                "WITH twin AS (SELECT * FROM item) \
                 SELECT count(twin.id) FROM item LEFT JOIN twin ON {twin}"
            ),
            format!(
                "SELECT count(*) FROM item WHERE EXISTS \
                 (SELECT 1 FROM twin WHERE twin.id = item.id AND {item})"
            ),
        ];
        for query in queries {
            // Act
            let result = fixture.execute(&query).unwrap();

            // Assert
            assert_eq!(result.rows(), one, "{query}");
        }
    }
}

#[test]
fn should_type_constants_in_every_clause_of_a_write() {
    // Arrange
    let fixture = tables("typed_constants_writes");
    let seven = vec![vec![Value::Int64(7)]];

    for condition in TRUE_FOR_THE_ROW {
        let item = holds(condition, "item");
        let twin = holds(condition, "twin");
        let writes = [
            format!("UPDATE item SET x = 'seen' WHERE {item} RETURNING id"),
            format!("UPDATE item SET x = 'seen' FROM twin WHERE {twin} RETURNING item.id"),
            format!("UPDATE item SET id = CASE WHEN {item} THEN 7 ELSE 0 END RETURNING id"),
            format!("UPDATE item SET x = 'seen' RETURNING CASE WHEN {item} THEN 7 ELSE 0 END"),
            format!(
                "UPDATE item SET x = 'seen' FROM twin WHERE twin.id = item.id \
                 RETURNING CASE WHEN {twin} THEN 7 ELSE 0 END"
            ),
        ];
        for write in writes {
            // Act
            let result = fixture.execute(&write).unwrap();

            // Assert
            assert_eq!(result.rows(), seven, "{write}");
        }
    }
}

#[test]
fn should_compare_a_numeric_column_with_every_digit_of_a_constant() {
    // Arrange
    let fixture = tables("typed_constants_digits");
    let comparisons = [
        ("n = '7.501'", 0),
        ("n < '7.501'", 1),
        ("n <= '7.4999'", 0),
        ("n BETWEEN '7.4999' AND '7.5001'", 1),
    ];

    for (comparison, rows) in comparisons {
        // Act
        let result = fixture
            .execute(&format!("SELECT count(*) FROM item WHERE {comparison}"))
            .unwrap();

        // Assert
        assert_eq!(
            result.rows(),
            vec![vec![Value::Int64(rows)]],
            "{comparison}"
        );
    }
}

#[test]
fn should_compare_timestamp_shaped_text_as_text() {
    // Arrange
    let fixture = tables("typed_constants_timestamp_text");
    let comparisons = [
        ("x = '2024-01-02T03:04:05Z'", 1),
        ("x = '2024-01-02T03:04:05.000000Z'", 0),
        ("x > '2024-01-02T03:04:05.1Z'", 1),
    ];

    for (comparison, rows) in comparisons {
        // Act
        let result = fixture
            .execute(&format!("SELECT count(*) FROM item WHERE {comparison}"))
            .unwrap();

        // Assert
        assert_eq!(
            result.rows(),
            vec![vec![Value::Int64(rows)]],
            "{comparison}"
        );
    }
}

#[test]
fn should_follow_an_index_on_text_to_the_first_rows() {
    // Arrange
    let fixture = sql_fixture("text_order_from_index", &[]);
    for statement in [
        "CREATE TABLE note (id INTEGER, code TEXT NOT NULL, body TEXT)",
        "INSERT INTO note SELECT n, 'c' || lpad(n::text, 4, '0'), 'body' \
         FROM generate_series(1, 200) AS s(n)",
        "INSERT INTO note VALUES (901, '2024-01-01T00:00:00Z', 'whole'), \
         (902, '2024-01-01T00:00:00.5Z', 'half')",
    ] {
        fixture.execute(statement).unwrap();
    }
    let query = "SELECT id, body FROM note ORDER BY code LIMIT 3";
    let sorted = fixture.execute(query).unwrap();
    fixture
        .execute("CREATE INDEX note_code ON note (code)")
        .unwrap();
    let entries = || fixture.cassie.midge.query_scan_entries_for_diagnostics();

    // Act
    let before = entries();
    let followed = fixture.execute(query).unwrap();
    let visited = entries() - before;

    // Assert
    let ids = [902, 901, 1].map(Value::Int64);
    assert_eq!(
        followed
            .rows()
            .iter()
            .map(|row| row[0].clone())
            .collect::<Vec<_>>(),
        ids
    );
    assert_eq!(followed.rows(), sorted.rows());
    assert!(visited <= 12, "read {visited} entries for three rows");
}
