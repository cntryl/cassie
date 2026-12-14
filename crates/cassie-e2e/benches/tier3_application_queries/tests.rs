//! Small correctness checks shared with the embedded application diagnostic.

#[path = "fixture.rs"]
mod fixture;
#[path = "work.rs"]
mod work;

use crate::fixture_dir;
use cassie::runtime::RuntimeMetricsSnapshot;
use cassie_core::request::RequestMemory;
use fixture::{select, Database, Workload};
use serde_json::json;

#[test]
fn should_encode_each_fixture_digest_byte_with_two_lowercase_digits() {
    // Arrange
    let input = b"abc";

    // Act
    let encoded = fixture::sha256(input);

    // Assert
    assert_eq!(
        encoded,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

fn tiny() -> Workload {
    serde_json::from_value(json!({
        "name": "orders",
        "tables": [{
            "name": "items",
            "columns": "id INTEGER PRIMARY KEY, label TEXT",
            "indexes": [],
            "rows": [[1, "Sam's"], [2, null]],
        }],
        "queries": [
            {"name": "detail", "sql": "SELECT id,label FROM items ORDER BY id",
             "expected": [[1, "Sam's"], [2, null]]},
            {"name": "unbalanced_journals", "sql": "SELECT id FROM items WHERE id < 0",
             "expected": []},
        ],
    }))
    .expect("tiny application fixture")
}

#[test]
fn should_require_a_selected_query_before_seeding_a_database() {
    // Arrange
    let mut other = tiny();
    other.name = "other".to_owned();

    // Act
    let selected = select(vec![tiny(), other], Some("orders/detail")).expect("selected");
    let missing = select(vec![tiny()], Some("unknown"));
    let blank = select(vec![tiny()], Some(""));
    let all = select(vec![tiny()], None).expect("default selection");

    // Assert
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].name, "orders");
    assert_eq!(selected[0].queries.len(), 1);
    assert_eq!(selected[0].queries[0].name, "detail");
    assert!(missing.is_err());
    assert!(blank.is_err());
    assert_eq!(all[0].queries.len(), 2);
}

#[test]
fn should_reject_incorrect_or_incomplete_ordered_answers() {
    // Arrange
    let workload = tiny();
    let db = Database::seed(&workload, "memory", 16 * 1024 * 1024);
    let query = &workload.queries[0];

    // Act
    let (result, memory) = db.request(&query.sql);
    let correct = query.verify(&result);
    drop(result);
    let wrong = [
        "SELECT id,label FROM items ORDER BY id DESC",
        "SELECT id,label FROM items WHERE id = 1",
        "SELECT id FROM items ORDER BY id",
        "SELECT id,'Sam' FROM items ORDER BY id",
        "SELECT '1',label FROM items ORDER BY id",
    ]
    .map(|sql| query.verify(&db.execute(sql)));

    // Assert
    correct.expect("exact complete answer");
    assert!(memory.peak_bytes() > 0);
    assert!(wrong.iter().all(Result::is_err));
}

#[test]
fn should_require_a_real_result_set_for_an_expected_empty_answer() {
    // Arrange
    let workload = tiny();
    let db = Database::seed(&workload, "memory", 16 * 1024 * 1024);
    let query = &workload.queries[1];

    // Act
    let empty = query.verify(&db.execute(&query.sql));
    let wrong_width = query.verify(&db.execute("SELECT id,label FROM items WHERE id < 0"));
    let command = query.verify(&db.execute("CREATE TABLE more_items (id INTEGER PRIMARY KEY)"));

    // Assert
    empty.expect("one-column empty row set");
    assert!(wrong_width.is_err());
    assert!(command.is_err());
}

#[test]
fn should_report_only_fresh_work_for_the_scan_after_a_join() {
    // Arrange
    let mut before = RuntimeMetricsSnapshot::default();
    before.joins.executions = 6;
    before.joins.last_strategy = "indexed_join_chain".into();
    before.query.peak_accounted_memory_bytes = 1_000_000;
    before.read_paths.index_seek_scans = 12;
    before.storage.data.reads = 8;
    let mut after = before.clone();
    after.query.count += 1;
    after.plan_cache.hits += 1;
    after.storage.data.reads += 47;
    let memory = RequestMemory::new(1024);
    drop(memory.reserve(128).expect("request peak"));

    // Act
    let scan = work::delta(&before, &after, &memory, 0).expect("scan evidence");
    after.joins.executions += 2;
    after.joins.last_strategy = "merge".into();
    let joined = work::delta(&before, &after, &memory, 0).expect("join evidence");

    // Assert
    assert!(scan["join_strategy"].is_null());
    assert_eq!(scan["joins"]["executions"], 0);
    assert_eq!(scan["read_paths"]["index_seek_scans"], 0);
    assert_eq!(scan["storage_data"]["reads"], 47);
    assert_eq!(scan["plan_cache"]["hits"], 1);
    assert_eq!(scan["query_memory"]["peak_bytes"], 128);
    assert_eq!(joined["joins"]["executions"], 2);
    assert_eq!(joined["join_strategy"], "merge");
}

#[test]
fn should_refuse_cached_or_multi_statement_measurements() {
    // Arrange
    let before = RuntimeMetricsSnapshot::default();
    let mut after = before.clone();
    after.query.count = 1;
    after.execution_result_cache.hits = 1;
    let memory = RequestMemory::new(1024);

    // Act
    let cached = work::delta(&before, &after, &memory, 0);
    after.execution_result_cache.hits = 0;
    after.query.count = 2;
    let combined = work::delta(&before, &after, &memory, 0);

    // Assert
    assert!(cached.is_err());
    assert!(combined.is_err());
}

#[test]
fn should_accept_only_the_expected_text_rows_from_a_wire_client() {
    // Arrange
    let workload = tiny();
    let query = &workload.queries[0];
    let row = |id: &str, label: Option<&str>| vec![Some(id.to_owned()), label.map(str::to_owned)];

    // Act
    let exact = query.verify_text(&[row("1", Some("Sam's")), row("2", None)]);
    let numeric = query.verify_text(&[row("1.00", Some("Sam's")), row("2", None)]);
    let wrong = [
        vec![row("2", None), row("1", Some("Sam's"))],
        vec![row("1", Some("Sam's"))],
        vec![row("1", Some("Sam")), row("2", None)],
        vec![row("1", Some("Sam's")), row("2", Some(""))],
        vec![vec![Some("1".to_owned())], row("2", None)],
    ]
    .map(|rows| query.verify_text(&rows));

    // Assert
    exact.expect("exact text answer");
    numeric.expect("integers compare as numbers");
    assert!(wrong.iter().all(Result::is_err));
}

#[test]
fn should_give_each_database_its_own_wire_secret() {
    // Arrange
    let workload = tiny();

    // Act
    let first = Database::seed(&workload, "memory", 16 * 1024 * 1024);
    let second = Database::seed(&workload, "memory", 16 * 1024 * 1024);
    let distinct = first.config().password != second.config().password;

    // Assert
    // Compared without printing either secret.
    assert_eq!(first.config().password.len(), 32);
    assert!(distinct, "each database has its own wire secret");
}

#[test]
fn should_name_the_quoted_workload_schema_for_wire_sessions() {
    // Arrange
    let workload = tiny();

    // Act
    let db = Database::seed(&workload, "memory", 16 * 1024 * 1024);

    // Assert
    assert_eq!(db.schema(), "\"orders_relational\"");
}
