//! Complete equality proofs and the multiplicity of repeated input rows.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use crate::app::{Cassie, CassieSession};
use crate::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use crate::executor::execution::source::source_execution_env;
use crate::midge::adapter::{StatementDataRead, StatementReadScope};
use crate::runtime::QueryExecutionControls;

use super::super::{BatchRow, Chain, Value};
use super::{complete, single_hit, Outcome};

const QUERY: &str = "SELECT f.id, d.label
    FROM probe_facts AS f JOIN probe_dim AS d ON d.k = f.k WHERE d.active = 1";

fn fixture(layout: &str) -> (Cassie, CassieSession) {
    let mut config = CassieRuntimeConfig::default();
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("bootstrap");
    let session = cassie.create_session("root", None);
    let facts = format!("CREATE TABLE probe_facts (id INT PRIMARY KEY, k INT) USING {layout}");
    let dimension = format!(
        "CREATE TABLE probe_dim (
            id INT PRIMARY KEY, k INT, active INT, label TEXT) USING {layout}"
    );
    for sql in [
        facts.as_str(),
        dimension.as_str(),
        "CREATE UNIQUE INDEX dim_key ON probe_dim (k)",
        "INSERT INTO probe_dim VALUES
            (1, 3, 1, 'a'), (2, 5, 0, 'b'), (3, 7, 1, 'c'),
            (4, NULL, 1, 'd'), (5, NULL, 1, 'e')",
        "INSERT INTO probe_facts VALUES
            (1, 3), (2, 5), (3, 6), (4, NULL), (5, 7), (6, 3), (7, 5), (8, 6)",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("seed");
    }
    (cassie, session)
}

#[test]
fn should_probe_each_non_null_key_once_in_driver_order() {
    for layout in ["heap", "columnar"] {
        // Arrange
        let (cassie, session) = fixture(layout);
        let before = cassie.runtime.snapshot();

        // Act
        let result = cassie.execute_sql(&session, QUERY, vec![]).expect("join");
        let after = cassie.runtime.snapshot();

        // Assert
        assert_eq!(
            result.rows(),
            &[
                vec![Value::Int64(1), Value::String("a".into())],
                vec![Value::Int64(5), Value::String("c".into())],
                vec![Value::Int64(6), Value::String("a".into())],
            ]
        );
        assert_eq!(after.joins.last_strategy, "indexed_join_chain");
        // Two matches, one dimension-only rejection and one true miss.
        assert_eq!(
            after.read_paths.index_seek_scans - before.read_paths.index_seek_scans,
            4
        );
        assert_eq!(
            after.joins.right_input_rows_total - before.joins.right_input_rows_total,
            3
        );
        assert_eq!(
            after.joins.output_rows_total - before.joins.output_rows_total,
            3
        );
    }
}

#[test]
fn should_separate_negative_outcomes_from_stale_or_ambiguous_hits() {
    // Arrange
    let row = |key| BatchRow::new(vec![("k".into(), key)]);

    // Act
    let miss = complete(0, None);
    let rejected = complete(1, single_hit(row(Value::Int64(3)), "k", 3, false));
    let accepted = complete(1, single_hit(row(Value::Int64(3)), "k", 3, true));
    let stale = complete(1, single_hit(row(Value::Int64(4)), "k", 3, true));
    let null = complete(1, single_hit(row(Value::Null), "k", 3, false));
    let deleted = complete(1, None);
    let ambiguous = complete(2, single_hit(row(Value::Int64(3)), "k", 3, true));

    // Assert
    assert!(matches!(miss, Some(Outcome::Miss)));
    assert!(matches!(rejected, Some(Outcome::Rejected)));
    assert!(matches!(accepted, Some(Outcome::Matched(_))));
    assert!(stale.is_none());
    assert!(null.is_none());
    assert!(deleted.is_none());
    assert!(ambiguous.is_none());
}

#[test]
fn should_keep_opposite_predicates_independent_for_same_table_aliases() {
    // Arrange
    let (cassie, session) = fixture("heap");
    let sql = "SELECT f.id FROM probe_facts AS f
        JOIN probe_dim AS a ON a.k = f.k JOIN probe_dim AS b ON f.k = b.k
        WHERE a.active = 1 AND b.active = 0";
    let before = cassie.runtime.snapshot().read_paths;

    // Act
    let result = cassie.execute_sql(&session, sql, vec![]).expect("aliases");
    let after = cassie.runtime.snapshot().read_paths;

    // Assert
    assert_eq!(result.rows(), &[] as &[Vec<Value>]);
    assert_eq!(after.index_seek_scans - before.index_seek_scans, 6);
}

#[test]
fn should_repeat_every_downstream_prefix_for_each_replayed_input() {
    for index in [
        "CREATE INDEX fan_by_k ON probe_fan (k)",
        "CREATE UNIQUE INDEX fan_by_k ON probe_fan (k, seq)",
    ] {
        // Arrange
        let (cassie, session) = fixture("heap");
        for sql in [
            "CREATE TABLE probe_fan (k INT NOT NULL, seq INT NOT NULL)",
            index,
            "INSERT INTO probe_fan VALUES (3, 1), (3, 2), (7, 3)",
        ] {
            cassie.execute_sql(&session, sql, vec![]).expect("fanout");
        }
        let query = "SELECT f.id, x.seq FROM probe_facts AS f
            JOIN probe_dim AS d ON f.k = d.k
            JOIN probe_fan AS x ON d.k = x.k WHERE d.active = 1 ORDER BY f.id, x.seq";
        let before = cassie.runtime.snapshot();

        // Act
        let result = cassie.execute_sql(&session, query, vec![]).expect("join");
        let after = cassie.runtime.snapshot();

        // Assert
        let expected = [(1, 1), (1, 2), (5, 3), (6, 1), (6, 2)]
            .map(|(id, seq)| vec![Value::Int64(id), Value::Int64(seq)]);
        assert_eq!(result.rows(), &expected);
        assert_eq!(
            after.read_paths.index_seek_scans - before.read_paths.index_seek_scans,
            7
        );
        assert_eq!(
            after.joins.right_input_rows_total - before.joins.right_input_rows_total,
            8
        );
        assert_eq!(
            after.joins.output_rows_total - before.joins.output_rows_total,
            5
        );
    }
}

fn pinned_probe_available(
    cassie: &Cassie,
    session: &CassieSession,
    controls: &QueryExecutionControls,
    owner: &Arc<StatementDataRead>,
) -> bool {
    let parsed = crate::sql::parse_statement(QUERY).expect("parse");
    let bound = crate::sql::bind(parsed, &cassie.catalog).expect("bind");
    let plan = crate::planner::logical::plan(&bound).expect("plan");
    let functions = HashMap::new();
    let env = source_execution_env(cassie, Some(session), &functions, &[], controls);
    let mut chain = Chain::from_plan(&env, &plan).expect("unique probe");
    let probe = &mut chain.probes[0];
    let _scope = StatementReadScope::enter(Some(owner));
    probe
        .relation
        .verify_index_locator(&env, Some(&mut probe.index))
        .expect("check pinned definition")
}

#[test]
fn should_decline_a_newer_dimension_schema_or_recreated_unique_index() {
    for statements in [
        &["ALTER TABLE probe_dim ADD COLUMN extra INT"][..],
        &[
            "DROP INDEX dim_key",
            "CREATE UNIQUE INDEX dim_key ON probe_dim (k)",
        ][..],
    ] {
        // Arrange
        let (cassie, session) = fixture("heap");
        let controls = cassie.runtime.query_controls(Instant::now());
        let pin = || {
            StatementDataRead::capture(&cassie.midge, &cassie.default_database, &controls)
                .expect("pin")
        };
        let before = pin();
        for sql in statements {
            cassie
                .execute_sql(&session, sql, vec![])
                .expect("change schema");
        }
        let after = pin();

        // Act
        let stale = pinned_probe_available(&cassie, &session, &controls, &before);
        let current = pinned_probe_available(&cassie, &session, &controls, &after);
        let result = cassie
            .execute_sql(&session, QUERY, vec![])
            .expect("new statement");

        // Assert
        assert!(!stale);
        assert!(current);
        assert_eq!(result.row_count(), 3);
    }
}
