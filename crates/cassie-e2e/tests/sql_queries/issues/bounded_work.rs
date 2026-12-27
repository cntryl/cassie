//! Recursive queries and long series that are bounded by time and memory, not by
//! a count of steps or by the rows they would keep.

use crate::support_sql_fixture::{sql_fixture_with_config, SqlFixture};
use cassie::config::CassieRuntimeConfig;
use cassie::types::Value;

fn fixture(label: &str, setup: &[&str], memory_bytes: Option<usize>) -> SqlFixture {
    let mut config = crate::support_sql::with_test_root_password(CassieRuntimeConfig::default());
    // Only a hang guard.
    config.limits.query_timeout_ms = 60_000;
    if let Some(bytes) = memory_bytes {
        config.limits.query_memory_budget_bytes = bytes;
    }
    sql_fixture_with_config(label, setup, config)
}

/// Refs #2583.
#[test]
fn should_run_a_recursive_query_for_thousands_of_steps() {
    // Arrange
    let fixture = fixture(
        "recursion-steps",
        &[
            "CREATE TABLE c (id INT PRIMARY KEY, p INT)",
            "INSERT INTO c SELECT i, i - 1 FROM generate_series(1, 100) i",
        ],
        None,
    );
    let statements = [
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 10000) \
         SELECT count(*) FROM n",
        "WITH RECURSIVE d(x) AS (SELECT date '2024-01-01' UNION ALL SELECT (x + 1) FROM d \
         WHERE x < date '2024-12-31') SELECT count(*) FROM d",
        "WITH RECURSIVE t AS (SELECT id FROM c WHERE id = 1 UNION ALL SELECT c.id FROM c \
         JOIN t ON c.p = t.id) SELECT count(*) FROM t",
    ];

    // Act
    let counts = statements.map(|sql| fixture.rows(sql));

    // Assert
    assert_eq!(
        counts,
        [10_000, 366, 100].map(|count| vec![vec![Value::Int64(count)]])
    );
}

/// Refs #2583.
#[test]
fn should_end_a_recursion_once_an_outer_limit_has_its_rows() {
    // Arrange
    let fixture = fixture("recursion-limit", &[], Some(8 * 1024 * 1024));

    // Act
    let rows = fixture.rows(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n) SELECT i \
             FROM n LIMIT 3",
    );

    // Assert
    assert_eq!(rows, [1, 2, 3].map(|i| vec![Value::Int64(i)]).to_vec());
}

/// Refs #2583.
#[test]
fn should_stop_an_endless_recursion_at_the_memory_limit() {
    // Arrange
    // The depth limit is raised so that only the memory budget can stop the query.
    let mut config = crate::support_sql::with_test_root_password(CassieRuntimeConfig::default());
    config.limits.query_timeout_ms = 60_000;
    config.limits.query_memory_budget_bytes = 1024 * 1024;
    config.limits.cte_recursion_depth = usize::MAX;
    let fixture = sql_fixture_with_config("recursion-memory", &[], config);

    // Act
    let error = fixture
        .error(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n) SELECT \
             count(*) FROM n",
        )
        .to_string();

    // Assert
    assert!(!error.contains("recursion depth"), "{error}");
    assert!(
        error.contains("memory") || error.contains("timeout"),
        "{error}"
    );
}

/// Refs #2526. The rows of the series do not fit in the budget, their count does.
#[test]
fn should_count_a_long_series_without_keeping_its_rows() {
    // Arrange
    let fixture = fixture("series-count", &[], Some(1024 * 1024));

    // Act
    let rows = fixture.rows("SELECT count(*) FROM generate_series(1, 200000)");

    // Assert
    assert_eq!(rows, vec![vec![Value::Int64(200_000)]]);
}

/// Refs #2583.
#[test]
fn should_end_a_recursion_once_a_filtered_limit_has_its_rows() {
    // Arrange
    let fixture = fixture("recursion-filter", &[], Some(8 * 1024 * 1024));
    let endless = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n)";

    // Act
    let filtered = fixture.rows(&format!(
        "{endless} SELECT x.i * 2 FROM n x WHERE x.i % 5 = 0 LIMIT 2 OFFSET 1"
    ));
    let none = fixture.rows(&format!("{endless} SELECT i FROM n LIMIT 0"));

    // Assert
    assert_eq!(filtered, [20, 30].map(|i| vec![Value::Int64(i)]).to_vec());
    assert_eq!(none, Vec::<Vec<Value>>::new());
}

/// Refs #2583.
#[test]
fn should_finish_a_recursion_whose_rows_a_limit_does_not_bound() {
    // Arrange
    let fixture = fixture("recursion-whole", &[], None);
    let five = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 5)";
    let queries = [
        "SELECT i FROM n ORDER BY i DESC LIMIT 1",
        "SELECT count(*) FROM n LIMIT 1",
        "SELECT i FROM n WHERE i IN (SELECT max(i) FROM n) LIMIT 1",
        "SELECT max(a.i) FROM n a JOIN n b ON a.i = b.i LIMIT 1",
    ];

    // Act
    let rows = queries.map(|query| fixture.rows(&format!("{five} {query}")));

    // Assert
    assert_eq!(rows, [5, 5, 5, 5].map(|i| vec![vec![Value::Int64(i)]]));
}
