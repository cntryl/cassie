//! A grouped star join folds typed batches into the aggregate phase's group
//! rows; every later phase must then answer exactly as over joined rows.
use super::star_tests::{answer, ledger};
use crate::types::Value;

fn text(value: &str) -> Value {
    Value::String(value.to_owned())
}

const ROLLUP: &str = "SELECT a.kind, GROUPING(a.kind) AS is_total, SUM(p.debit), COUNT(*) \
    FROM postings p \
    JOIN accounts a ON a.id = p.account_id \
    JOIN journals j ON j.id = p.journal_id \
    WHERE j.posted_on < DATE '2025-10-01' \
    GROUP BY ROLLUP(a.kind) \
    ORDER BY 2, 1 NULLS LAST";

#[test]
fn should_emit_rollup_groups_before_their_grand_total_without_row_joins() {
    // Arrange
    let (cassie, session) = ledger();

    // Act
    let (rows, joins) = answer(&cassie, &session, ROLLUP);

    // Assert
    assert_eq!(
        rows,
        [
            vec![
                text("asset"),
                Value::Int64(0),
                Value::Int64(500),
                Value::Int64(2)
            ],
            vec![
                text("expense"),
                Value::Int64(0),
                Value::Int64(200),
                Value::Int64(1)
            ],
            vec![
                text("revenue"),
                Value::Int64(0),
                Value::Int64(0),
                Value::Int64(2)
            ],
            vec![
                Value::Null,
                Value::Int64(1),
                Value::Int64(700),
                Value::Int64(5)
            ],
        ]
    );
    assert_eq!(joins, 0);
}

#[test]
fn should_emit_only_the_grand_total_when_no_fact_row_joins() {
    // Arrange
    let (cassie, session) = ledger();
    let sql = ROLLUP.replace("< DATE '2025-10-01'", ">= DATE '2030-01-01'");

    // Act
    let (rows, joins) = answer(&cassie, &session, &sql);

    // Assert
    assert_eq!(
        rows,
        [vec![
            Value::Null,
            Value::Int64(1),
            Value::Null,
            Value::Int64(0)
        ]]
    );
    assert_eq!(joins, 0);
}

#[test]
fn should_filter_order_limit_star_groups_through_the_general_phases() {
    // Arrange
    let (cassie, session) = ledger();
    let sql = "SELECT a.kind, SUM(p.credit) AS c \
        FROM postings p JOIN accounts a ON a.id = p.account_id \
        GROUP BY a.kind HAVING SUM(p.credit) > 0 ORDER BY c DESC LIMIT 1";

    // Act
    let (rows, joins) = answer(&cassie, &session, sql);

    // Assert
    assert_eq!(rows, [vec![text("revenue"), Value::Int64(1400)]]);
    assert_eq!(joins, 0);
}

#[test]
fn should_group_a_null_dimension_key_as_one_group() {
    // Arrange
    let (cassie, session) = ledger();
    let sql = "SELECT j.activity, COUNT(*) \
        FROM postings p JOIN journals j ON j.id = p.journal_id \
        GROUP BY j.activity ORDER BY 1 NULLS FIRST";

    // Act
    let (rows, joins) = answer(&cassie, &session, sql);

    // Assert
    assert_eq!(
        rows,
        [
            vec![Value::Null, Value::Int64(3)],
            vec![text("financing"), Value::Int64(1)],
            vec![text("operating"), Value::Int64(4)],
        ]
    );
    assert_eq!(joins, 0);
}

#[test]
fn should_window_over_star_groups_read_through_a_common_table_expression() {
    // Arrange
    let (cassie, session) = ledger();
    let sql = "WITH monthly AS ( \
            SELECT j.activity AS act, SUM(p.debit) AS d \
            FROM postings p JOIN journals j ON j.id = p.journal_id \
            WHERE p.account_id IS NOT NULL GROUP BY j.activity) \
        SELECT act, d, LAG(d) OVER (ORDER BY act) FROM monthly ORDER BY act";

    // Act
    let (rows, joins) = answer(&cassie, &session, sql);

    // Assert
    assert_eq!(
        rows,
        [
            vec![text("financing"), Value::Int64(0), Value::Null],
            vec![text("operating"), Value::Int64(550), Value::Int64(0)],
            vec![Value::Null, Value::Int64(270), Value::Int64(550)],
        ]
    );
    assert_eq!(joins, 0);
}

#[test]
fn should_group_the_rows_visible_to_the_session_transaction() {
    // Arrange
    let (cassie, session) = ledger();
    for sql in ["BEGIN", "INSERT INTO postings VALUES (11, 4, 2, 1000, 0)"] {
        cassie.execute_sql(&session, sql, vec![]).expect("staged");
    }
    let sql = "SELECT a.kind, SUM(p.debit) \
        FROM postings p JOIN accounts a ON a.id = p.account_id \
        GROUP BY a.kind ORDER BY a.kind";

    // Act
    let (rows, joins) = answer(&cassie, &session, sql);

    // Assert
    assert_eq!(
        rows,
        [
            vec![text("asset"), Value::Int64(500)],
            vec![text("expense"), Value::Int64(1250)],
            vec![text("revenue"), Value::Int64(0)],
        ]
    );
    assert_eq!(joins, 0);
}

#[test]
fn should_count_nullable_inputs_after_filtering_on_an_unselected_field() {
    // Arrange
    let (cassie, session) = ledger();
    let sql = "SELECT j.activity, COUNT(*), COUNT(p.account_id) \
        FROM postings p JOIN journals j ON j.id = p.journal_id \
        WHERE p.credit BETWEEN 0 AND 0 \
        GROUP BY j.activity HAVING COUNT(*) > 1 ORDER BY 1";

    // Act
    let (rows, joins) = answer(&cassie, &session, sql);

    // Assert
    assert_eq!(
        rows,
        [
            vec![text("operating"), Value::Int64(3), Value::Int64(2)],
            vec![Value::Null, Value::Int64(2), Value::Int64(2)],
        ]
    );
    assert_eq!(joins, 0);
}

/// 200 facts, 199 in region 1 and one in region 2, behind a region index.
fn regional_facts() -> (crate::app::Cassie, crate::app::CassieSession) {
    let (cassie, session) = ledger();
    let facts = (1..=200)
        .map(|id| format!("({id}, {}, {})", if id == 200 { 2 } else { 1 }, id % 3))
        .collect::<Vec<_>>()
        .join(", ");
    for sql in [
        "CREATE TABLE regional (id INTEGER PRIMARY KEY, region INTEGER NOT NULL, kind INTEGER NOT NULL)"
            .to_owned(),
        "CREATE TABLE kinds (id INTEGER PRIMARY KEY, label TEXT NOT NULL)".to_owned(),
        "INSERT INTO kinds VALUES (0, 'zero'), (1, 'one'), (2, 'two')".to_owned(),
        format!("INSERT INTO regional VALUES {facts}"),
        "CREATE INDEX regional_region ON regional (region)".to_owned(),
    ] {
        cassie.execute_sql(&session, &sql, vec![]).expect("fixture");
    }
    (cassie, session)
}

const REGIONAL: &str = "SELECT k.label, COUNT(*) FROM regional r \
    JOIN kinds k ON k.id = r.kind WHERE r.region = $1 GROUP BY k.label ORDER BY k.label";

#[test]
fn should_scan_instead_of_seeking_an_index_anchor_that_selects_most_rows() {
    // Arrange
    let (cassie, session) = regional_facts();
    let sql = REGIONAL.replace("$1", "1");

    // Act
    let (rows, joins) = answer(&cassie, &session, &sql);

    // Assert
    assert_eq!(
        rows,
        [
            vec![text("one"), Value::Int64(67)],
            vec![text("two"), Value::Int64(66)],
            vec![text("zero"), Value::Int64(66)],
        ]
    );
    assert_eq!(joins, 0);
}

#[test]
fn should_keep_a_selective_index_anchor_on_the_indexed_chain() {
    // Arrange
    let (cassie, session) = regional_facts();
    let sql = REGIONAL.replace("$1", "2");
    let before = cassie.runtime.snapshot().read_paths;

    // Act
    let (rows, _) = answer(&cassie, &session, &sql);
    let after = cassie.runtime.snapshot().read_paths;

    // Assert
    assert_eq!(rows, [vec![text("two"), Value::Int64(1)]]);
    assert_eq!(after.collection_scan_rows, before.collection_scan_rows);
}
