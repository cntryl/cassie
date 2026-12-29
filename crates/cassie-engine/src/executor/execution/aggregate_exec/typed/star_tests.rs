//! A star aggregate folds typed fact batches through dimension hash joins and
//! must answer exactly as the row join it replaces.
use crate::app::{Cassie, CassieSession};
use crate::types::Value;

#[path = "dimension_reuse_tests.rs"]
mod dimension_reuse_tests;

pub(super) const LEDGER: &str = "SELECT COALESCE(SUM(CASE WHEN a.kind = 'revenue' \
        THEN p.credit - p.debit ELSE 0 END), 0) AS revenue, \
    COALESCE(SUM(CASE WHEN a.kind = 'expense' \
        THEN p.debit - p.credit ELSE 0 END), 0) AS expense, \
    COUNT(*) AS lines \
    FROM postings p \
    JOIN accounts a ON a.id = p.account_id \
    JOIN journals j ON j.id = p.journal_id \
    WHERE j.posted_on >= DATE '2025-07-01' AND j.posted_on < DATE '2025-10-01' \
      AND a.kind IN ('revenue', 'expense')";

pub(super) fn ledger() -> (Cassie, CassieSession) {
    let mut config = crate::config::CassieRuntimeConfig::default();
    config.limits.execution_result_cache_enabled =
        crate::config::ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE accounts (id INTEGER PRIMARY KEY, kind TEXT NOT NULL)",
        "CREATE TABLE journals (id INTEGER PRIMARY KEY, posted_on DATE NOT NULL, activity TEXT)",
        "CREATE TABLE postings (journal_id INTEGER NOT NULL, line_no INTEGER NOT NULL, \
            account_id INTEGER, debit INTEGER NOT NULL, credit INTEGER NOT NULL, \
            PRIMARY KEY (journal_id, line_no))",
        "CREATE TABLE tags (account_id INTEGER, tag TEXT)",
        "INSERT INTO accounts VALUES (1, 'revenue'), (2, 'expense'), (3, 'asset')",
        "INSERT INTO journals VALUES (10, DATE '2025-07-05', 'operating'), \
            (11, DATE '2025-08-01', NULL), (12, DATE '2025-06-30', 'financing'), \
            (13, DATE '2025-10-01', 'operating')",
        "INSERT INTO postings VALUES (10, 1, 1, 0, 500), (10, 2, 3, 500, 0), \
            (11, 1, 2, 200, 0), (11, 2, 3, 0, 200), (12, 1, 1, 0, 900), \
            (13, 1, 2, 50, 0), (11, 3, 4, 70, 0), (10, 3, NULL, 30, 0)",
        "INSERT INTO tags VALUES (1, 'x'), (1, 'y'), (2, 'z'), (NULL, 'orphan')",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("fixture");
    }
    (cassie, session)
}

/// The answer, and how many row joins produced it.
pub(super) fn answer(
    cassie: &Cassie,
    session: &CassieSession,
    sql: &str,
) -> (Vec<Vec<Value>>, u64) {
    let before = cassie.runtime.snapshot().joins.executions;
    let rows = cassie
        .execute_sql(session, sql, vec![])
        .expect("query")
        .rows()
        .to_vec();
    (rows, cassie.runtime.snapshot().joins.executions - before)
}

/// Refs #1875
#[test]
fn should_assemble_only_qualified_journals_across_the_page_boundary() {
    // Arrange
    use crate::executor::typed_batch::dimension::take_materialized;

    let (cassie, session) = ledger();
    let rows = (14..=266)
        .map(|id| format!("({id}, DATE '2025-08-01', NULL)"))
        .collect::<Vec<_>>()
        .join(", ");
    cassie
        .execute_sql(
            &session,
            &format!("INSERT INTO journals VALUES {rows}"),
            vec![],
        )
        .expect("257 journals");
    let sql = "SELECT SUM(CASE WHEN j.activity = 'operating' THEN p.credit ELSE 0 END), COUNT(*) \
        FROM postings p JOIN journals j ON j.id = p.journal_id \
        WHERE j.posted_on < DATE '2025-10-01'";
    take_materialized();

    // Act
    let (rows, joins) = answer(&cassie, &session, sql);

    // Assert
    assert_eq!(rows, [vec![Value::Int64(500), Value::Int64(7)]]);
    assert_eq!(joins, 0);
    assert_eq!(take_materialized(), 0);
}

#[test]
fn should_fold_a_ledger_report_through_filtered_dimensions_without_row_joins() {
    // Arrange
    let (cassie, session) = ledger();

    // Act
    let (rows, joins) = answer(&cassie, &session, LEDGER);

    // Assert
    assert_eq!(
        rows,
        [vec![Value::Int64(500), Value::Int64(200), Value::Int64(2)]]
    );
    assert_eq!(joins, 0);
}

#[test]
fn should_join_each_fact_row_to_every_matching_dimension_row_only() {
    // Arrange
    let (cassie, session) = ledger();
    let sql = "SELECT COUNT(*), SUM(p.debit + p.credit) \
        FROM postings p JOIN tags t ON t.account_id = p.account_id";

    // Act
    let (rows, joins) = answer(&cassie, &session, sql);

    // Assert
    assert_eq!(rows, [vec![Value::Int64(6), Value::Int64(3050)]]);
    assert_eq!(joins, 0);
}

#[test]
fn should_return_aggregate_identities_when_no_fact_row_joins() {
    // Arrange
    let (cassie, session) = ledger();
    let sql = "SELECT COALESCE(SUM(p.debit), 0), SUM(p.debit), COUNT(*) \
        FROM postings p JOIN journals j ON j.id = p.journal_id \
        WHERE j.posted_on >= DATE '2030-01-01'";

    // Act
    let (rows, joins) = answer(&cassie, &session, sql);

    // Assert
    assert_eq!(rows, [vec![Value::Int64(0), Value::Null, Value::Int64(0)]]);
    assert_eq!(joins, 0);
}

#[test]
fn should_fold_only_the_rows_visible_to_the_session_transaction() {
    // Arrange
    let (cassie, session) = ledger();
    for sql in ["BEGIN", "INSERT INTO postings VALUES (11, 4, 2, 1000, 0)"] {
        cassie.execute_sql(&session, sql, vec![]).expect("staged");
    }

    // Act
    let (staged, staged_joins) = answer(&cassie, &session, LEDGER);
    cassie
        .execute_sql(&session, "ROLLBACK", vec![])
        .expect("rollback");
    let (committed, committed_joins) = answer(&cassie, &session, LEDGER);

    // Assert
    assert_eq!(
        staged,
        [vec![Value::Int64(500), Value::Int64(1200), Value::Int64(3)]]
    );
    assert_eq!(staged_joins, 0);
    assert_eq!(
        committed,
        [vec![Value::Int64(500), Value::Int64(200), Value::Int64(2)]]
    );
    assert_eq!(committed_joins, 0);
}
