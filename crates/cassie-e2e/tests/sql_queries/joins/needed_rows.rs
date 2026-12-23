//! A join reads the rows of its tables that the result can need, and returns
//! what it does when it reads them whole.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

/// `plain_*` and `keyed_*` with the same rows. Only `keyed_*` have indexes.
fn tables(label: &str) -> SqlFixture {
    let fixture = sql_fixture(label, &[]);
    for set in ["plain", "keyed"] {
        for (table, columns) in [
            (
                "shop",
                "id INTEGER NOT NULL, code TEXT NOT NULL, city INTEGER",
            ),
            (
                "sale",
                "id INTEGER NOT NULL, shop INTEGER, code TEXT, day DATE NOT NULL, state TEXT",
            ),
        ] {
            fixture
                .execute(&format!("CREATE TABLE {set}_{table} ({columns})"))
                .unwrap();
        }
        fixture
            .execute(&format!(
                "INSERT INTO {set}_shop SELECT n, 'c' || n, NULLIF(n % 7, 0) \
                 FROM generate_series(1, 100) AS s(n)"
            ))
            .unwrap();
        fixture
            .execute(&format!(
                "INSERT INTO {set}_sale SELECT n, NULLIF(n % 120, 0), 'c' || (n % 120), \
                 DATE '2024-01-01' + n % 30, CASE WHEN n % 3 = 0 THEN 'paid' ELSE 'new' END \
                 FROM generate_series(1, 240) AS s(n)"
            ))
            .unwrap();
    }
    for (index, on) in [
        ("shop_id", "keyed_shop (id)"),
        ("shop_code", "keyed_shop (code)"),
        ("sale_id", "keyed_sale (id)"),
        ("sale_shop", "keyed_sale (shop)"),
        ("sale_code_day", "keyed_sale (code, day)"),
    ] {
        fixture
            .execute(&format!("CREATE INDEX {index} ON {on}"))
            .unwrap();
    }
    fixture
}

fn counter(fixture: &SqlFixture, name: &str) -> u64 {
    fixture.cassie.metrics()["read_paths"][name]
        .as_u64()
        .unwrap()
}

/// Whether `query` returns the same rows from both sets of tables, and how many
/// tables of the indexed set it read whole for that.
fn run(fixture: &SqlFixture, query: &str) -> (bool, u64) {
    let sorted = |set: &str| {
        let query = query.replace('{', set).replace('}', "");
        let mut rows = fixture
            .rows(&query)
            .iter()
            .map(|row| format!("{row:?}"))
            .collect::<Vec<_>>();
        rows.sort_unstable();
        rows
    };
    let scans = counter(fixture, "collection_scans");
    let keyed = sorted("keyed");
    let scans = counter(fixture, "collection_scans") - scans;
    (keyed == sorted("plain"), scans)
}

fn failures(fixture: &SqlFixture, queries: &[&str], most_scans: u64) -> Vec<String> {
    queries
        .iter()
        .filter_map(|query| {
            let (same_rows, scans) = run(fixture, query);
            (!same_rows || scans > most_scans)
                .then(|| format!("same rows: {same_rows}, {scans} scans: {query}"))
        })
        .collect()
}

#[test]
fn should_read_only_the_rows_of_joined_tables_that_match() {
    // Arrange
    let fixture = tables("join_needed_rows");
    let queries = [
        "SELECT s.id, p.code FROM {_sale} s JOIN {_shop} p ON p.id = s.shop \
         WHERE s.shop = 7 AND s.state = 'paid'",
        "SELECT s.id, p.code FROM {_sale} s JOIN {_shop} p ON p.id = s.shop WHERE p.code = 'c9'",
        "SELECT {_sale}.id, city FROM {_sale} JOIN {_shop} ON {_shop}.id = {_sale}.shop \
         WHERE {_sale}.id = 41",
        "SELECT s.id, p.id FROM {_sale} s, {_shop} p \
         WHERE p.code = s.code AND s.id BETWEEN 30 AND 34 ORDER BY s.id DESC LIMIT 3",
        "SELECT p.id, s.id FROM {_shop} p LEFT JOIN {_sale} s ON s.shop = p.id WHERE p.id = 12",
        "SELECT p.id, s.id FROM {_shop} p LEFT JOIN {_sale} s \
         ON s.shop = p.id AND s.state = 'paid' WHERE p.id IN (12, 13, 99)",
        "SELECT p.id, s.id FROM {_sale} s RIGHT JOIN {_shop} p ON s.shop = p.id WHERE p.id = 12",
        "SELECT p.id, s.id FROM {_shop} p LEFT JOIN {_sale} s ON s.shop = p.id WHERE s.id = 77",
        "SELECT s.id, p.id, q.id FROM {_sale} s JOIN {_shop} p ON p.id = s.shop \
         JOIN {_sale} q ON q.code = p.code WHERE s.id = 50",
        "SELECT s.id, p.id FROM {_sale} s JOIN {_shop} p \
         ON p.id = s.shop AND p.code = s.code WHERE s.id < 9",
        "SELECT p.id, t.n FROM (SELECT 7 AS shop, 1 AS n) t JOIN {_shop} p ON p.id = t.shop",
    ];

    // Act
    let failures = failures(&fixture, &queries, 0);

    // Assert
    assert_eq!(failures, Vec::<String>::new());
}

#[test]
fn should_keep_rows_that_an_outer_join_completes_with_nulls() {
    // Arrange
    let fixture = tables("join_needed_nulls");
    let queries = [
        "SELECT p.id, s.id FROM {_shop} p LEFT JOIN {_sale} s ON s.shop = p.id AND s.id < 5",
        "SELECT p.id, s.id FROM {_shop} p LEFT JOIN {_sale} s ON s.shop = p.id AND s.id < 5 \
         WHERE s.id IS NULL",
        "SELECT p.id, s.id FROM {_shop} p LEFT JOIN {_sale} s ON s.shop = p.id AND p.id = 4",
        "SELECT p.id, s.id FROM {_shop} p LEFT JOIN {_sale} s ON s.shop = p.id AND s.id < 5 \
         WHERE coalesce(s.id, 3) = 3",
        "SELECT p.id, s.id FROM {_shop} p LEFT JOIN {_sale} s ON s.shop = p.id AND s.id < 5 \
         WHERE s.id = 3 OR s.shop IS NULL",
        "SELECT p.id, s.id FROM {_shop} p FULL JOIN {_sale} s ON s.shop = p.id AND s.id < 5",
        "SELECT p.id, s.id FROM {_shop} p FULL JOIN {_sale} s ON s.shop = p.id WHERE s.id = 118",
        "SELECT p.id, s.id FROM {_shop} p RIGHT JOIN {_sale} s ON s.shop = p.id WHERE p.id IS NULL",
        "SELECT p.id, s.id, q.id FROM {_shop} p LEFT JOIN {_sale} s ON s.shop = p.id AND s.id = 4 \
         JOIN {_shop} q ON q.id = p.id WHERE s.id IS NULL AND q.id < 9",
        "SELECT p.id, s.id FROM {_shop} p JOIN {_sale} s \
         ON p.city IS NOT DISTINCT FROM s.shop WHERE s.id < 200",
    ];

    // Act
    let failures = failures(&fixture, &queries, u64::MAX);

    // Assert
    assert_eq!(failures, Vec::<String>::new());
}

#[test]
fn should_compare_only_rows_with_equal_keys_when_a_join_has_more_conditions() {
    // Arrange
    let fixture = tables("join_several_columns");
    let queries = [
        "SELECT s.id, q.id FROM {_sale} s JOIN {_sale} q ON q.shop = s.shop AND q.code = s.code",
        "SELECT s.id, q.id FROM {_sale} s LEFT JOIN {_sale} q ON q.id = s.id AND q.state = 'paid'",
        "SELECT s.id, q.id FROM {_sale} s FULL JOIN {_sale} q \
         ON q.shop = s.shop AND q.day = s.day AND q.id > s.id",
    ];

    // Act
    let results = queries.map(|query| {
        let same_rows = run(&fixture, query).0;
        let strategy = fixture.cassie.metrics()["joins"]["last_strategy"].clone();
        (query, same_rows, strategy)
    });

    // Assert
    for (query, same_rows, strategy) in results {
        assert!(same_rows, "{query}");
        assert_eq!(strategy, "merge", "{query}");
    }
}

#[test]
fn should_join_rows_that_a_transaction_has_changed() {
    // Arrange
    let fixture = tables("join_staged_rows");
    fixture.execute("BEGIN").unwrap();
    for set in ["plain", "keyed"] {
        for change in [
            format!("INSERT INTO {set}_sale VALUES (900, 7, 'c7', '2024-01-01', 'paid')"),
            format!("UPDATE {set}_sale SET shop = 7 WHERE id = 1"),
            format!("DELETE FROM {set}_sale WHERE id = 127"),
            format!("UPDATE {set}_shop SET code = 'renamed' WHERE id = 7"),
        ] {
            fixture.execute(&change).unwrap();
        }
    }

    // Act
    let failures = failures(
        &fixture,
        &[
            "SELECT s.id, p.code FROM {_sale} s JOIN {_shop} p ON p.id = s.shop WHERE p.id = 7",
            "SELECT s.id, p.id FROM {_sale} s JOIN {_shop} p ON p.id = s.shop \
             WHERE p.code = 'renamed'",
        ],
        0,
    );

    // Assert
    assert_eq!(failures, Vec::<String>::new());
}

#[test]
fn should_explain_which_indexes_can_name_the_rows_of_a_join() {
    // Arrange
    let fixture = tables("join_explain");
    let queries = [
        (
            "SELECT s.id FROM keyed_sale s JOIN keyed_shop p ON p.city = s.shop \
             WHERE s.id = 5 AND p.code = 'c5'",
            "index_candidates=sale_id,sale_shop,shop_code",
        ),
        (
            "SELECT s.id FROM keyed_sale s LEFT JOIN keyed_shop p ON p.id = s.shop WHERE s.id = 5",
            "index_candidates=sale_id,shop_id",
        ),
    ];

    // Act
    let plans = queries.map(|(query, _)| fixture.rows(&format!("EXPLAIN {query}")));

    // Assert
    for (plan, (query, indexes)) in plans.iter().zip(queries) {
        let Value::String(plan) = &plan[0][0] else {
            panic!("{plan:?}");
        };
        let has_indexes = plan.split(' ').any(|part| part == indexes);
        assert!(has_indexes, "{query}: {plan}");
    }
}

#[test]
fn should_join_large_tables_by_text_keys_within_the_default_memory() {
    // Arrange
    let fixture = sql_fixture("join_text_keys", &[]);
    // Only a started server counts the rows of its tables.
    fixture.cassie.startup().unwrap();
    fixture
        .execute("CREATE TABLE items (id TEXT PRIMARY KEY, body TEXT NOT NULL)")
        .unwrap();
    fixture
        .execute("CREATE TABLE details (id TEXT PRIMARY KEY, amount BIGINT NOT NULL)")
        .unwrap();
    for (table, value, last) in [("items", "'short text'", 2000), ("details", "i", 1999)] {
        for first in [1, 501, 1001, 1501] {
            fixture
                .execute(&format!(
                    "INSERT INTO {table} SELECT 'r' || lpad(CAST(i AS TEXT), 6, '0'), {value} \
                     FROM generate_series({first}, {}) AS g(i)",
                    (first + 499).min(last)
                ))
                .unwrap();
        }
    }
    let row = |amount| vec![vec![Value::String("short text".into()), amount]];

    // Act
    let results = [
        ("JOIN", "i.id = 'r000007'", row(Value::Int64(7))),
        ("LEFT JOIN", "i.id = 'r000007'", row(Value::Int64(7))),
        (
            "JOIN",
            "i.id = 'r000007' AND d.id = 'r000007'",
            row(Value::Int64(7)),
        ),
        ("LEFT JOIN", "i.id = 'r002000'", row(Value::Null)),
    ]
    .map(|(join, condition, expected)| {
        let query = format!(
            "SELECT i.body, d.amount FROM items i {join} details d ON d.id = i.id WHERE {condition}"
        );
        let scans = counter(&fixture, "collection_scans");
        let rows = fixture.rows(&query);
        let scans = counter(&fixture, "collection_scans") - scans;
        (query, rows, scans, expected)
    });

    // Assert
    for (query, rows, scans, expected) in results {
        assert_eq!((rows, scans), (expected, 0), "{query}");
    }
}
