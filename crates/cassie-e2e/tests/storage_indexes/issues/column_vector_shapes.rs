//! Heap equivalence and actual vector reads for analytical column-table queries.

use cassie::app::{Cassie, CassieSession};
use cassie::types::Value;

const COLUMNS: &str = "id INT, g TEXT, note TEXT, amount NUMERIC(10,2), code CHAR(3), at TIMESTAMP";
const ROWS: &str = "(1,'a','x',10.25,'bb','2026-01-01 00:00:00'), \
     (2,'a','x',20.50,'aa','2026-01-02 00:00:00'), \
     (3,'b',NULL,20.50,'cc','2026-02-01 00:00:00'), \
     (4,'b','y',NULL,'dd',NULL)";

/// The same rows in the row table `heap` and the column table `col`.
struct Tables {
    cassie: Cassie,
    session: CassieSession,
}

impl Tables {
    fn new() -> Self {
        let cassie = crate::support_sql::new_in_memory_cassie().expect("in-memory server");
        cassie.startup().expect("server startup");
        let session = cassie.create_session("tester", None);
        let tables = Self { cassie, session };
        tables.run(&format!("CREATE TABLE heap ({COLUMNS})"));
        tables.run(&format!(
            "CREATE TABLE col ({COLUMNS}) WITH (storage = column_store)"
        ));
        tables.run(&format!("INSERT INTO heap VALUES {ROWS}"));
        tables.run(&format!("INSERT INTO col VALUES {ROWS}"));
        tables
    }

    fn run(&self, sql: &str) -> Vec<Vec<Value>> {
        self.cassie
            .execute_sql(&self.session, sql, vec![])
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
            .rows()
            .to_vec()
    }

    /// Runs `query`, whose table is written as `{t}`, on both tables.
    fn read(&self, query: &str) -> Read {
        let heap = self.run(&query.replace("{t}", "heap"));
        let sql = query.replace("{t}", "col");
        let plan = self.run(&format!("EXPLAIN {sql}"));
        let reads = || self.cassie.midge.column_vector_reads_for_diagnostics();
        let before = reads();
        let column = self.run(&sql);
        let delta = reads().since(before);
        Read {
            heap,
            column,
            plan: plan[0][0].as_str().expect("EXPLAIN text").to_owned(),
            batches: delta.batches > 0,
            documents: delta.row_documents_built > 0,
        }
    }
}

/// What one query read from the column table.
struct Read {
    heap: Vec<Vec<Value>>,
    column: Vec<Vec<Value>>,
    plan: String,
    batches: bool,
    documents: bool,
}

impl Read {
    /// The rows of the row table, from vector batches only.
    fn assert_vectorized(&self) {
        assert_eq!(self.column, self.heap);
        assert!(
            self.plan.contains("column_vector=eligible"),
            "{}",
            self.plan
        );
        assert_eq!(
            (self.batches, self.documents),
            (true, false),
            "vector batches and row documents"
        );
    }
}

/// Refs #1602.
#[test]
fn should_count_distinct_values_per_group_from_vector_batches() {
    // Arrange
    let tables = Tables::new();

    // Act
    let read = tables.read("SELECT g, COUNT(DISTINCT note) FROM {t} GROUP BY g ORDER BY g");

    // Assert
    read.assert_vectorized();
}

/// Refs #1602.
#[test]
fn should_sum_a_case_expression_per_group_from_vector_batches() {
    // Arrange
    let tables = Tables::new();

    // Act
    let read = tables.read(
        "SELECT g, SUM(CASE WHEN note IS NOT NULL THEN amount ELSE 0 END) FROM {t} GROUP BY g \
         ORDER BY g",
    );

    // Assert
    read.assert_vectorized();
}

/// Refs #1602.
#[test]
fn should_rank_by_two_keys_from_vector_batches() {
    // Arrange
    let tables = Tables::new();

    // Act
    let read =
        tables.read("SELECT id, amount FROM {t} ORDER BY amount DESC NULLS LAST, id ASC LIMIT 3");

    // Assert
    read.assert_vectorized();
}

/// Refs #1602.
#[test]
fn should_rank_hidden_keys_before_applying_an_offset() {
    // Arrange
    let tables = Tables::new();

    // Act
    let read = tables
        .read("SELECT note FROM {t} ORDER BY amount DESC NULLS FIRST, id DESC LIMIT 2 OFFSET 1");

    // Assert
    read.assert_vectorized();
    assert_eq!(read.column, vec![vec![Value::Null], vec![Value::from("x")]]);
}

/// Refs #1602.
#[test]
fn should_keep_distinct_counts_local_to_each_group() {
    // Arrange
    let tables = Tables::new();
    for table in ["heap", "col"] {
        tables.run(&format!("UPDATE {table} SET note = 'x' WHERE id = 4"));
    }

    // Act
    let read = tables.read(
        "SELECT g, COUNT(DISTINCT note) FILTER (WHERE id > 1) FROM {t} GROUP BY g ORDER BY g",
    );

    // Assert
    read.assert_vectorized();
    assert_eq!(read.column[0][1], Value::Int64(1));
    assert_eq!(read.column[1][1], Value::Int64(1));
}

/// Refs #1602.
#[test]
fn should_rank_by_a_character_key_from_vector_batches() {
    // Arrange
    let tables = Tables::new();

    // Act
    let read = tables.read("SELECT id, code FROM {t} ORDER BY code LIMIT 2");

    // Assert
    read.assert_vectorized();
}

/// Refs #1602.
#[test]
fn should_aggregate_a_timestamp_between_range_from_vector_batches() {
    // Arrange
    let tables = Tables::new();

    // Act
    let read = tables.read(
        "SELECT COUNT(*), SUM(amount) FROM {t} WHERE at BETWEEN TIMESTAMP '2026-01-01 00:00:00' \
         AND TIMESTAMP '2026-01-31 00:00:00'",
    );

    // Assert
    read.assert_vectorized();
}
