//! Nearest neighbors through an HNSW index over vectors that form groups.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;
use std::fmt::Write;

const CLUSTERS: usize = 200;
/// More rows than a node keeps links, which is `m`.
const CLUSTER_ROWS: usize = 40;
const NEIGHBORS: usize = 10;
/// A search for `NEIGHBORS` rows looks at up to 640 candidates (64 for each).
const INDEX: &str = "CREATE INDEX clustered_v ON clustered USING hnsw (v vector_l2_ops) \
     WITH (m = 6, ef_construction = 64)";
const TABLES: [&str; 2] = [
    "CREATE TABLE clustered (id INT PRIMARY KEY, v VECTOR(3))",
    "CREATE TABLE exact (id INT PRIMARY KEY, v VECTOR(3))",
];

/// The center of a cluster, on a wide spiral.
fn center(cluster: usize) -> [f64; 3] {
    let turn = f64::from(u32::try_from(cluster).expect("cluster"));
    [100.0 * turn.cos(), 100.0 * turn.sin(), 10.0 * turn]
}

/// Inserts every cluster into `table`, each row within 2 of its center.
fn insert(table: &str) -> String {
    let mut sql = format!("INSERT INTO {table} VALUES ");
    for row in 0..CLUSTERS * CLUSTER_ROWS {
        let [x, y, z] = center(row % CLUSTERS);
        let place = f64::from(u32::try_from(row / CLUSTERS).expect("row"));
        let radius = 0.5 + place / 40.0;
        let separator = if row == 0 { "" } else { ", " };
        write!(
            sql,
            "{separator}({row}, '[{:.4},{:.4},{:.4}]')",
            x + radius * (2.4 * place).cos(),
            y + radius * (2.4 * place).sin(),
            z + (1.7 * place).sin()
        )
        .expect("write to a string");
    }
    sql
}

/// For the center of each cluster, how many of its nearest rows the index
/// finds.
fn found_by_cluster(fixture: &SqlFixture) -> Vec<usize> {
    let nearest = |table: &str, cluster: usize| -> Vec<Vec<Value>> {
        let [x, y, z] = center(cluster);
        fixture.rows(&format!(
            "SELECT id, v <-> '[{x:.4},{y:.4},{z:.4}]' AS distance FROM {table} \
             ORDER BY distance LIMIT {NEIGHBORS}"
        ))
    };
    (0..CLUSTERS)
        .map(|cluster| {
            let found = nearest("clustered", cluster);
            let exact = nearest("exact", cluster);
            exact.iter().filter(|row| found.contains(row)).count()
        })
        .collect()
}

fn assert_recall(fixture: &SqlFixture, found: &[usize]) {
    let searches = fixture.cassie.metrics()["vector"]["hnsw_executions"].as_u64();
    let expected = u64::try_from(CLUSTERS).expect("cluster count");
    assert!(
        searches.is_some_and(|searches| searches * 2 > expected),
        "the index must answer most of {expected} searches: {searches:?}"
    );
    let total: usize = found.iter().sum();
    assert!(
        total * 10 >= CLUSTERS * NEIGHBORS * 9,
        "found {total} of {} nearest rows, and none at all for {} of {CLUSTERS} clusters",
        CLUSTERS * NEIGHBORS,
        found.iter().filter(|found| **found == 0).count()
    );
}

/// Refs #2463.
#[test]
fn should_find_the_nearest_rows_of_every_cluster_after_an_index_build() {
    // Arrange
    let [clustered, exact] = TABLES;
    let setup = [
        clustered,
        exact,
        &insert("clustered"),
        &insert("exact"),
        INDEX,
    ];
    let fixture = sql_fixture("clusters-built", &setup);

    // Act
    let found = found_by_cluster(&fixture);

    // Assert
    assert_recall(&fixture, &found);
}

/// Refs #2463.
#[test]
fn should_find_the_nearest_rows_of_every_cluster_after_later_inserts() {
    // Arrange
    let [clustered, exact] = TABLES;
    let setup = [
        clustered,
        exact,
        INDEX,
        &insert("clustered"),
        &insert("exact"),
    ];
    let fixture = sql_fixture("clusters-inserted", &setup);

    // Act
    let found = found_by_cluster(&fixture);

    // Assert
    assert_recall(&fixture, &found);
}
