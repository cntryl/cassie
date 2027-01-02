//! How much query memory a cascading delete takes besides the staged deletes.

use std::time::Instant;

use super::{delete_existing_row, ChildRows, DeleteOutcome, ReferentialScope};
use crate::app::{Cassie, CassieSession};
use crate::config::CassieRuntimeConfig;
use crate::midge::adapter::PublicationControlScope;
use cassie_runtime::controls::QueryExecutionControls;

const ROWS: usize = 500;

/// For the rows between the first one and the one that the walk has reached,
/// which is far less than an id for each of the [`ROWS`].
const ALLOWED_DIFFERENCE: usize = 8 * 1024;

fn fixture(statements: &[&str]) -> (Cassie, CassieSession) {
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("owner", None);
    for sql in statements {
        cassie.execute_sql(&session, sql, Vec::new()).expect(sql);
    }
    (cassie, session)
}

/// The ids and payloads of the rows of `table`.
fn stored_rows(cassie: &Cassie, table: &str) -> Vec<(String, serde_json::Value)> {
    cassie
        .midge
        .scan_documents(table)
        .expect("stored rows")
        .into_iter()
        .map(|row| (row.id, row.payload))
        .collect()
}

/// The largest amount of query memory that `work` holds while it stages its
/// changes in a batch that is not published.
fn peak_memory(
    cassie: &Cassie,
    session: &CassieSession,
    work: impl FnOnce(&ReferentialScope<'_>),
) -> usize {
    let controls = QueryExecutionControls::from_limits(&cassie.runtime.limits(), Instant::now());
    let _publication = PublicationControlScope::enter(Some(&controls));
    let batch = cassie.new_statement_batch(Some(session)).expect("batch");
    let scope = ReferentialScope {
        cassie,
        session: Some(batch.session()),
        controls: &controls,
        children: &ChildRows::default(),
    };
    work(&scope);
    controls.peak_query_memory_bytes()
}

/// The memory of a cascade from the row without a parent in `parents`, and that
/// of the same deletes staged without a cascade.
fn cascade_and_plain_memory(
    (cassie, session): &(Cassie, CassieSession),
    parents: &str,
    tables: &[&str],
) -> (usize, usize) {
    let name = |table: &str| {
        cassie
            .catalog
            .get_schema(&format!("postgres.public.{table}"))
            .expect("table")
            .collection
    };
    let parents = name(parents);
    let (root, payload) = stored_rows(cassie, &parents)
        .into_iter()
        .find(|(_, payload)| payload["parent"].is_null())
        .expect("row without a parent");
    let cascade = peak_memory(cassie, session, |scope| {
        let outcome = delete_existing_row(scope, &parents, &root, &payload).expect("cascade");
        assert!(matches!(outcome, DeleteOutcome::Deleted(true)));
        for table in tables {
            let staged = batch_len(scope, &name(table));
            assert_eq!(staged, stored_rows(cassie, &name(table)).len());
        }
    });
    let plain = peak_memory(cassie, session, |scope| {
        for table in tables {
            let table = name(table);
            for (id, _) in stored_rows(cassie, &table) {
                cassie
                    .delete_document_for_session(scope.session, &table, &id)
                    .expect("delete");
            }
        }
    });
    (cascade, plain)
}

fn batch_len(scope: &ReferentialScope<'_>, table: &str) -> usize {
    let session = scope.session.expect("session");
    session
        .staged_write_snapshot(table)
        .ordered_changes()
        .iter()
        .count()
}

/// Refs #2879.
#[test]
fn should_cascade_to_many_rows_without_more_memory_than_their_deletes() {
    // Arrange
    let fixture = fixture(&[
        "CREATE TABLE tree (id INT PRIMARY KEY, parent INT, \
         FOREIGN KEY (parent) REFERENCES tree (id) ON DELETE CASCADE)",
        "CREATE INDEX tree_parent ON tree (parent)",
        &format!(
            "INSERT INTO tree SELECT g, CASE WHEN g > 0 THEN (g - 1) / 2 END \
             FROM generate_series(0, {ROWS}) AS s(g)"
        ),
    ]);

    // Act
    let (cascade, plain) = cascade_and_plain_memory(&fixture, "tree", &["tree"]);

    // Assert
    assert!(
        cascade <= plain + ALLOWED_DIFFERENCE,
        "the cascade takes {cascade} bytes and its deletes take {plain}"
    );
}

/// Refs #2879.
#[test]
fn should_cascade_to_rows_that_are_reached_more_than_once() {
    // Arrange
    let fixture = fixture(&[
        "CREATE TABLE tree (id INT PRIMARY KEY, parent INT, other INT, \
         FOREIGN KEY (parent) REFERENCES tree (id) ON DELETE CASCADE, \
         FOREIGN KEY (other) REFERENCES tree (id) ON DELETE CASCADE)",
        "CREATE TABLE leaves (id INT PRIMARY KEY, \
         tree INT REFERENCES tree (id) ON DELETE CASCADE, \
         other INT REFERENCES tree (id) ON DELETE CASCADE)",
        "INSERT INTO tree VALUES (0, NULL, NULL), (1, 0, 0), (2, 0, 1), (3, 1, 2), (4, 3, 2)",
        "UPDATE tree SET other = 4 WHERE id = 1",
        "INSERT INTO leaves VALUES (1, 1, 2), (2, 2, 4), (3, 4, 4)",
    ]);
    let (cassie, session) = &fixture;

    // Act
    cassie
        .execute_sql(session, "DELETE FROM tree WHERE id = 0", Vec::new())
        .expect("cascade");

    // Assert
    for table in ["tree", "leaves"] {
        let left = cassie
            .execute_sql(session, &format!("SELECT id FROM {table}"), Vec::new())
            .expect("rows that are left");
        assert_eq!(left.rows().len(), 0, "{table}");
    }
}
