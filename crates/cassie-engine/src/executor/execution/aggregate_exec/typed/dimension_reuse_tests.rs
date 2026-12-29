use super::answer;
use crate::app::{Cassie, CassieSession};
use crate::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use crate::types::Value;
use std::num::NonZeroUsize;

const REPORT: &str = "SELECT COUNT(*) FROM facts f JOIN dims d ON f.k = d.k";
const FIRST: &str = "SELECT COUNT(*) FROM facts f JOIN dims d ON f.k = d.k WHERE d.mark = 1";
const LAST: &str = "SELECT COUNT(*) FROM facts f JOIN dims d ON f.k = d.k WHERE d.mark = 257";

fn fixture(rows: usize) -> (Cassie, CassieSession) {
    fixture_with_budget(rows, 16 * 1024 * 1024)
}

fn fixture_with_budget(rows: usize, budget: usize) -> (Cassie, CassieSession) {
    let mut config = CassieRuntimeConfig::default();
    config.limits.query_memory_budget_bytes = budget;
    config.limits.shared_query_memory_budget_bytes = NonZeroUsize::new(64 * 1024 * 1024);
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("root", None);
    for sql in [
        "CREATE TABLE facts (k INT) USING heap",
        "CREATE TABLE dims (k INT, mark INT) USING heap",
        "INSERT INTO facts VALUES (1)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("fixture");
    }
    if rows > 0 {
        cassie
            .execute_sql(
                &session,
                &format!("INSERT INTO dims SELECT 1, x FROM generate_series(1, {rows}) s(x)"),
                vec![],
            )
            .expect("dimension rows");
    }
    (cassie, session)
}

fn run(cassie: &Cassie, session: &CassieSession, query: &str) -> i64 {
    let (rows, joins) = answer(cassie, session, query);
    assert_eq!(joins, 0);
    let Value::Int64(count) = &rows[0][0] else {
        panic!("expected count");
    };
    *count
}

/// Refs #1875
#[test]
fn should_reuse_only_complete_dimensions_within_the_page_limit() {
    for rows in [0, 255, 256, 257, 512, 1024, 1025] {
        // Arrange
        let (cassie, session) = fixture(rows);
        let cache = &cassie.runtime.finished_inputs;
        let expected = i64::try_from(rows).unwrap();
        let eligible = (1..=1024).contains(&rows);

        // Act
        let first = run(&cassie, &session, REPORT);
        let cold = cache.metrics();
        let second = run(&cassie, &session, REPORT);
        let warm = cache.metrics();

        // Assert
        assert_eq!((first, second), (expected, expected));
        assert_eq!(cold["dimension_rows"], rows);
        assert_eq!(warm["hits"], u64::from(eligible), "{rows} rows");
        assert_eq!(
            warm["dimension_rows"],
            if eligible { rows } else { rows * 2 }
        );
        assert_eq!(cold["retained_bytes"].as_u64().unwrap() > 0, eligible);
        assert_eq!(warm["retained_bytes"], cold["retained_bytes"]);
    }
}

/// Refs #1875
#[test]
fn should_reapply_the_current_filter_to_every_original_dimension_page() {
    // Arrange
    let (cassie, session) = fixture(257);
    let cache = &cassie.runtime.finished_inputs;
    let first = run(&cassie, &session, FIRST);

    // Act
    let last = run(&cassie, &session, LAST);
    let none = run(
        &cassie,
        &session,
        "SELECT COUNT(*) FROM facts f JOIN dims d ON f.k = d.k WHERE d.mark > 257",
    );
    let all = run(
        &cassie,
        &session,
        "SELECT COUNT(*) FROM facts f JOIN dims d ON f.k = d.k WHERE d.mark > 0",
    );
    let again = run(&cassie, &session, FIRST);

    // Assert
    assert_eq!([first, last, none, all, again], [1, 1, 0, 257, 1]);
    assert_eq!(cache.metrics()["hits"], 4);
    assert_eq!(cache.metrics()["dimension_rows"], 257);
}

/// Refs #1875
#[test]
fn should_bypass_multi_page_reuse_when_the_pool_cannot_cover_the_remaining_request() {
    // Arrange
    let (cassie, session) = fixture_with_budget(257, 256 * 1024 * 1024);
    let cache = &cassie.runtime.finished_inputs;
    let first = run(&cassie, &session, FIRST);
    let resident = cache.metrics()["retained_bytes"].as_u64().unwrap();

    // Act
    let second = run(&cassie, &session, LAST);

    // Assert
    assert_eq!((first, second), (1, 1));
    assert!(resident > 0);
    assert_eq!(cache.metrics()["hits"], 0);
    assert_eq!(cache.metrics()["dimension_rows"], 514);
    assert_eq!(cache.metrics()["retained_bytes"], resident);
}

/// Refs #1875
#[test]
fn should_preserve_single_page_reuse_given_a_larger_local_budget() {
    // Arrange
    let (cassie, session) = fixture_with_budget(255, 256 * 1024 * 1024);
    let cache = &cassie.runtime.finished_inputs;
    let first = run(&cassie, &session, FIRST);

    // Act
    let repeated = run(&cassie, &session, FIRST);

    // Assert
    assert_eq!((first, repeated), (1, 1));
    assert_eq!(cache.metrics()["hits"], 1);
    assert_eq!(cache.metrics()["dimension_rows"], 255);
}

/// Refs #1875
#[test]
fn should_reuse_dimension_pages_only_for_the_visible_relation_version() {
    // Arrange
    let (cassie, session) = fixture(257);
    let cache = &cassie.runtime.finished_inputs;
    let write = |sql: &str| {
        cassie.execute_sql(&session, sql, vec![]).expect("write");
    };
    let first = run(&cassie, &session, LAST);

    // Act
    write("INSERT INTO facts VALUES (1)");
    let extra = run(&cassie, &session, LAST);
    write("BEGIN");
    write("UPDATE dims SET k = 2 WHERE mark = 257");
    let staged = run(&cassie, &session, LAST);
    write("ROLLBACK");
    let restored = run(&cassie, &session, LAST);
    write("UPDATE dims SET k = 2 WHERE mark = 257");
    let changed = run(&cassie, &session, LAST);
    let repeated = run(&cassie, &session, LAST);

    // Assert
    assert_eq!(
        [first, extra, staged, restored, changed, repeated],
        [1, 2, 0, 2, 0, 0]
    );
    assert_eq!(cache.metrics()["hits"], 3);
    assert_eq!(cache.metrics()["dimension_rows"], 3 * 257);
}

/// Refs #1875
#[test]
fn should_ignore_a_stale_dimension_fill_after_a_newer_publication() {
    use std::sync::Arc;

    // Arrange
    let (cassie, session) = fixture(257);
    let cassie = Arc::new(cassie);
    let writer = cassie.create_session("root", None);
    let cache = &cassie.runtime.finished_inputs;
    let commit = Arc::clone(&cassie);
    // The outer reader has captured its old dimension but has yet to publish.
    let hook = crate::executor::JoinReadProbe::install(move || {
        commit
            .execute_sql(&writer, "UPDATE dims SET k = 2 WHERE mark = 257", vec![])
            .expect("update");
        assert_eq!(run(&commit, &writer, LAST), 0);
        assert_eq!(run(&commit, &writer, LAST), 0);
    });

    // Act
    let old = run(&cassie, &session, LAST);
    drop(hook);
    let before = cache.metrics();
    let current = run(&cassie, &session, LAST);

    // Assert
    assert_eq!((old, current), (1, 0));
    assert_eq!(before["hits"], 1);
    assert_eq!(cache.metrics()["hits"], 2);
    assert_eq!(cache.metrics()["dimension_rows"], 514);
}
