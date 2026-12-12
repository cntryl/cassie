//! Probe reuse across varying projection demand and driver access paths.
use crate::app::{Cassie, CassieSession};
use crate::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use crate::types::Value;

fn fixture(layout: &str) -> (Cassie, CassieSession) {
    let mut config = CassieRuntimeConfig::default();
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("bootstrap");
    let session = cassie.create_session("root", None);
    let driver = format!(
        "CREATE TABLE sales_line (
            id INT PRIMARY KEY, region_id INT, day_id INT NOT NULL, product_id INT,
            units INT, net_cents INT, channel TEXT) USING {layout}"
    );
    for sql in [
        driver.as_str(),
        "CREATE INDEX sales_range ON sales_line(region_id, day_id)",
        r#"CREATE TABLE sales_calendar (day_id INT PRIMARY KEY, month_id INT, "day""label" TEXT)"#,
        "CREATE TABLE sales_products (id INT PRIMARY KEY, category TEXT)",
        "INSERT INTO sales_calendar VALUES (10, 4, 'open'), (11, 7, 'late')",
        "INSERT INTO sales_products VALUES (1, 'tools')",
        "INSERT INTO sales_line VALUES
            (1, 1, 10, 1, 2, 1, 'shop'), (2, 1, 10, 1, 2, 2, 'shop'),
            (3, 1, 11, 1, 2, 3, 'shop'), (4, 1, 11, 1, 2, 4, 'shop'),
            (5, 1, 12, 1, 2, 5, 'shop'), (6, 1, 12, 1, 2, 6, 'shop')",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("seed");
    }
    (cassie, session)
}

#[test]
fn should_reuse_monthly_or_category_keys_with_unused_driver_text() {
    for layout in ["heap", "columnar"] {
        // Arrange
        let (cassie, session) = fixture(layout);
        let months = "SELECT d.month_id, SUM(s.net_cents) FROM sales_line AS s
            JOIN sales_calendar AS d ON d.day_id = s.day_id
            WHERE s.region_id = 1 GROUP BY d.month_id ORDER BY d.month_id";
        let categories = "SELECT p.category, SUM(s.net_cents), SUM(s.units)
            FROM sales_line AS s JOIN sales_products AS p ON p.id = s.product_id
            WHERE s.region_id = 1 AND s.day_id BETWEEN 10 AND 12
            GROUP BY p.category ORDER BY p.category";
        let before = cassie.runtime.snapshot().read_paths;

        // Act
        let monthly = cassie
            .execute_sql(&session, months, vec![])
            .expect("monthly");
        let middle = cassie.runtime.snapshot().read_paths;
        let detail = cassie
            .execute_sql(&session, categories, vec![])
            .expect("category");
        let after = cassie.runtime.snapshot().read_paths;

        // Assert
        assert_eq!(
            monthly.rows(),
            &[
                vec![Value::Int64(4), Value::Int64(3)],
                vec![Value::Int64(7), Value::Int64(7)]
            ]
        );
        assert_eq!(
            detail.rows(),
            &[vec![
                Value::String("tools".into()),
                Value::Int64(21),
                Value::Int64(12)
            ]]
        );
        assert_eq!(middle.prefix_scans - before.prefix_scans, 1);
        assert_eq!(middle.index_seek_scans - before.index_seek_scans, 3);
        assert_eq!(after.range_scans - middle.range_scans, 1);
        assert_eq!(after.index_seek_scans - middle.index_seek_scans, 1);
    }
}

#[test]
fn should_reuse_with_demanded_driver_or_intermediate_text() {
    for layout in ["heap", "columnar"] {
        // Arrange
        let (cassie, session) = fixture(layout);
        for field in [
            "d.month_id",
            "length(s.channel)",
            r#"length(d."day""label")"#,
        ] {
            let query = format!(
                "SELECT s.id, {field}, p.category FROM sales_line AS s
                JOIN sales_calendar AS d ON d.day_id = s.day_id
                JOIN sales_products AS p ON p.id = s.product_id
                WHERE s.region_id = 1 AND s.day_id BETWEEN 10 AND 12
                AND d.month_id BETWEEN 4 AND 6 ORDER BY s.id"
            );
            let before = cassie.runtime.snapshot().read_paths;

            // Act
            let rows = cassie
                .execute_sql(&session, &query, vec![])
                .expect("report");
            let after = cassie.runtime.snapshot().read_paths;

            // Assert
            let expected = [1, 2].map(|id| {
                vec![
                    Value::Int64(id),
                    Value::Int64(4),
                    Value::String("tools".into()),
                ]
            });
            assert_eq!(rows.rows(), &expected);
            // Three distinct days include a rejection and a miss. Two
            // accepted facts share a product. Ordinary execution seeks 6 + 2.
            assert_eq!(
                after.index_seek_scans - before.index_seek_scans,
                4,
                "{field}"
            );
            assert_eq!(after.range_scans - before.range_scans, 1);
        }
    }
}

#[test]
fn should_reuse_more_distinct_keys_than_driver_ids_after_fanout() {
    // Arrange
    let (cassie, session) = fixture("heap");
    for sql in [
        "INSERT INTO sales_line VALUES (7, 2, 10, 1, 2, 7, 'shop')",
        "INSERT INTO sales_products VALUES (2, 'toys')",
        "CREATE TABLE links (day_id INT NOT NULL, seq INT NOT NULL, product_id INT)",
        "CREATE UNIQUE INDEX by_day ON links(day_id, seq)",
        "INSERT INTO links VALUES (10,1,1), (10,2,2), (10,3,2), (10,4,1)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("fanout");
    }
    let query = "SELECT l.seq, p.category FROM sales_line AS s
        JOIN links AS l ON s.day_id = l.day_id JOIN sales_products AS p ON p.id = l.product_id
        WHERE s.region_id = 2 AND s.day_id BETWEEN 10 AND 12 ORDER BY l.seq";
    let before = cassie.runtime.snapshot().read_paths;

    // Act
    let result = cassie.execute_sql(&session, query, vec![]).expect("join");
    let after = cassie.runtime.snapshot().read_paths;

    // Assert
    let expected = [(1, "tools"), (2, "toys"), (3, "toys"), (4, "tools")]
        .map(|(seq, label)| vec![Value::Int64(seq), Value::String(label.into())]);
    assert_eq!(result.rows(), &expected);
    assert_eq!(after.range_scans - before.range_scans, 1);
    // One link lookup, then one lookup per distinct product.
    assert_eq!(after.index_seek_scans - before.index_seek_scans, 3);
}

#[test]
fn should_reuse_an_unanchored_or_unique_driver_with_variable_fields() {
    // Arrange
    let (cassie, session) = fixture("heap");
    for sql in [
        "CREATE TABLE links (day_id INT, product_id INT, label TEXT)",
        "CREATE INDEX by_day ON links(day_id)",
        "INSERT INTO links VALUES (10, 1, 'a'), (10, 1, 'b')",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("links");
    }
    let query = "SELECT s.channel, l.label, p.category FROM sales_line AS s
        JOIN links AS l ON s.day_id = l.day_id JOIN sales_products AS p ON p.id = l.product_id
        WHERE s.id = 1 ORDER BY l.label";
    let scan = query.replace("s.id = 1", "s.id BETWEEN 1 AND 1");
    let before = cassie.runtime.snapshot().read_paths;

    // Act
    let unique = cassie.execute_sql(&session, query, vec![]).expect("unique");
    let middle = cassie.runtime.snapshot().read_paths;
    let scanned = cassie.execute_sql(&session, &scan, vec![]).expect("scan");
    let after = cassie.runtime.snapshot().read_paths;

    // Assert
    let expected = ["a", "b"].map(|label| {
        vec![
            Value::String("shop".into()),
            Value::String(label.into()),
            Value::String("tools".into()),
        ]
    });
    assert_eq!(unique.rows(), &expected);
    assert_eq!(scanned.rows(), &expected);
    assert_eq!(middle.index_seek_scans - before.index_seek_scans, 3);
    assert_eq!(after.index_seek_scans - middle.index_seek_scans, 2);
    assert_eq!(after.collection_scans - middle.collection_scans, 1);
}

#[test]
fn should_reuse_a_complete_probe_with_full_row_projection() {
    // Arrange
    let (cassie, session) = fixture("heap");
    let query = "SELECT DISTINCT ON (s.id) s.id, p.category FROM sales_line AS s
        JOIN sales_products AS p ON p.id = s.product_id
        WHERE s.region_id = 1 AND s.day_id BETWEEN 10 AND 12 ORDER BY s.id";
    let before = cassie.runtime.snapshot().read_paths;

    // Act
    let result = cassie
        .execute_sql(&session, query, vec![])
        .expect("distinct rows");
    let after = cassie.runtime.snapshot().read_paths;

    // Assert
    let expected = (1..=6)
        .map(|id| vec![Value::Int64(id), Value::String("tools".into())])
        .collect::<Vec<_>>();
    assert_eq!(result.rows(), expected);
    assert_eq!(after.range_scans - before.range_scans, 1);
    assert_eq!(after.index_seek_scans - before.index_seek_scans, 1);
}
