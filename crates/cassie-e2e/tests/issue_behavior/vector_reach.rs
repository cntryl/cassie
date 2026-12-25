//! Rows that a search through an HNSW index does not reach. Both defects were found in the
//! review of #2625.

use crate::support_sql_fixture::{sql_fixture, SqlFixture};
use cassie::types::Value;

const ROWS: usize = 400;
const FAR_ROWS: usize = 600;
const SEARCHES: usize = 60;
const NEIGHBORS: usize = 5;

/// A point of a curve that fills a ball. The step keeps neighbors in the table far apart.
fn point(row: usize, rows: usize) -> [f64; 3] {
    let place = f64::from(u32::try_from(row * 7919 % rows).expect("row"));
    [
        9.0 * (1.3 * place).sin(),
        9.0 * (2.1 * place).cos(),
        9.0 * (0.7 * place).sin(),
    ]
}

fn insert(table: &str, rows: impl Iterator<Item = [f64; 3]>) -> String {
    let rows = rows
        .enumerate()
        .map(|(id, [x, y, z])| format!("({id}, '[{x:.4},{y:.4},{z:.4}]')"))
        .collect::<Vec<_>>();
    format!("INSERT INTO {table} VALUES {}", rows.join(", "))
}

fn index_searches(fixture: &SqlFixture) -> u64 {
    fixture.cassie.metrics()["vector"]["hnsw_executions"]
        .as_u64()
        .expect("counter of index searches")
}

/// More rows with one vector than the neighbors of a node can take: later ones get no link at all.
#[test]
fn should_find_every_row_that_has_the_same_vector() {
    // Arrange
    let same = [1.0, 0.0, 0.0];
    let rows = (0..ROWS + FAR_ROWS).map(|row| {
        let [x, y, z] = point(row, FAR_ROWS);
        if row * 7919 % (ROWS + FAR_ROWS) < ROWS {
            same
        } else {
            [x + 50.0, y, z]
        }
    });
    let fixture = sql_fixture(
        "vector_reach_same",
        &[
            "CREATE TABLE v (id INT PRIMARY KEY, e VECTOR(3))",
            &insert("v", rows),
            "CREATE INDEX v_e ON v USING hnsw (e vector_l2_ops)",
        ],
    );

    // Act
    let found = fixture.rows(&format!(
        "SELECT id, e <-> '[1,0,0]' AS distance FROM v ORDER BY distance LIMIT {ROWS}"
    ));

    // Assert
    let near = found
        .iter()
        .filter(|row| matches!(row[1], Value::Float64(distance) if distance < 1.0))
        .count();
    assert_eq!(near, ROWS, "the other rows found are at least 40 away");
}

/// `m = 2` is the smallest value that the index accepts.
#[test]
fn should_find_near_rows_through_an_index_with_few_links() {
    // Arrange
    let fixture = sql_fixture(
        "vector_reach_links",
        &[
            "CREATE TABLE v (id INT PRIMARY KEY, e VECTOR(3))",
            "CREATE TABLE exact (id INT PRIMARY KEY, e VECTOR(3))",
            &insert("v", (0..ROWS).map(|row| point(row, ROWS))),
            &insert("exact", (0..ROWS).map(|row| point(row, ROWS))),
            "CREATE INDEX v_e ON v USING hnsw (e vector_l2_ops) WITH (m = 2, ef_construction = 64)",
        ],
    );
    let nearest = |table: &str, search: usize| {
        let [x, y, z] = point(search * 5, ROWS);
        fixture.rows(&format!(
            "SELECT id, e <-> '[{x:.4},{y:.4},{z:.4}]' AS distance FROM {table} \
             ORDER BY distance LIMIT {NEIGHBORS}"
        ))
    };

    // Act
    let found = (0..SEARCHES)
        .map(|search| {
            let through_index = nearest("v", search);
            let exact = nearest("exact", search);
            exact
                .iter()
                .filter(|row| through_index.contains(row))
                .count()
        })
        .sum::<usize>();

    // Assert
    assert!(index_searches(&fixture) > 0, "no search used the index");
    assert!(
        found * 10 >= SEARCHES * NEIGHBORS * 9,
        "found {found} of {} nearest rows",
        SEARCHES * NEIGHBORS
    );
}
