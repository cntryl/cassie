use std::collections::HashMap;
use std::time::Instant;

use super::{require_field, scan, Chain, Demand, QueryError};
use crate::app::{Cassie, CassieSession};
use crate::config::{CassieRuntimeConfig, CassieRuntimeLimits, ExecutionResultCacheEnabled};
use crate::executor::execution::source::source_execution_env;
use crate::types::Value;
use cassie_runtime::CassieError;

#[test]
fn should_borrow_only_canonical_qualified_identifiers() {
    // Arrange
    let plain = ["f.id", "__cassie_relation_alias_75._k2", "a1.b_0"];
    let general = [
        "",
        "x",
        ".a",
        "f.",
        "a.b.c",
        "1f.id",
        "f.1id",
        "F.id",
        "f.Id",
        "ß.id",
        "f.é",
        "f. id",
        "x.y$",
        r#""a.b".id"#,
        r#"f."a""b""#,
    ];

    // Act
    let borrowed = plain.map(super::simple_qualified_field);
    let rejected = general.map(super::simple_qualified_field);

    // Assert
    for (column, parts) in plain.into_iter().zip(borrowed) {
        let (qualifier, field) = parts.expect("simple qualified field");
        let path = crate::sql::ColumnIdentifierPath::parse(column).expect("canonical parse");
        assert_eq!(Some(qualifier), path.namespace_qualifier().as_deref());
        assert_eq!(field, path.field_lookup_key());
        assert_eq!(
            field,
            crate::sql::ColumnIdentifierPath::stored_field_key(field)
        );
    }
    assert!(rejected.iter().all(Option::is_none));
}

#[test]
fn should_charge_parser_scratch_only_for_general_field_spellings() {
    // Arrange
    let (cassie, session) = fixture_with_access_method("heap");
    let controls = cassie_runtime::controls::QueryExecutionControls::from_limits(
        &CassieRuntimeLimits {
            query_memory_budget_bytes: 8192,
            ..CassieRuntimeLimits::default()
        },
        Instant::now(),
    );
    let functions = HashMap::new();
    let env = source_execution_env(&cassie, Some(&session), &functions, &[], &controls);
    let parsed = crate::sql::parse_statement(
        "SELECT d.category FROM projected_facts AS f
         JOIN projected_products AS d ON d.id = f.product_id WHERE f.id = 1",
    )
    .expect("parse");
    let bound = crate::sql::bind(parsed, &cassie.catalog).expect("bind");
    let plan = crate::planner::logical::plan(&bound).expect("plan");
    let chain = Chain::from_plan(&env, &plan).expect("indexed join");
    let mut demand = [Demand {
        relation: &chain.first,
        fields: Vec::with_capacity(chain.first.schema.fields.len()),
    }];
    let probe_column = chain.probes[0].left;
    let quoted = format!(r#"{}."product_id""#, chain.first.qualifier);
    let scratch = scan::identifier_scratch_bytes(quoted.len(), None).expect("scratch");
    let budget = controls.query_memory_budget_bytes;
    let mut pressure = controls.reserve_query_memory(budget).expect("fill budget");

    // Act
    let borrowed = require_field(&env, &mut demand, probe_column);
    let wrong_alias = require_field(&env, &mut demand, chain.probes[0].right);
    pressure.shrink_to(budget - scratch + 1);
    let short = require_field(&env, &mut demand, &quoted);
    pressure.shrink_to(budget - scratch);
    let admitted = require_field(&env, &mut demand, &quoted);
    drop(pressure);

    // Assert
    assert!(borrowed.expect("bound alias needs no parser"));
    assert!(!wrong_alias.expect("unrelated qualifier"));
    assert!(matches!(
        short,
        Err(QueryError::Cassie(CassieError::ResourceLimit(_)))
    ));
    assert!(admitted.expect("exact parser budget"));
    assert_eq!(demand[0].fields, ["product_id"]);
    assert_eq!(controls.request_memory().budget_refusal_revision(), 1);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_omit_unused_text_from_a_unique_heap_driver_before_fanout() {
    // Arrange
    let (cassie, session) = fixture_with_access_method("heap");
    cassie
        .execute_sql(
            &session,
            "CREATE INDEX facts_by_product ON projected_facts(product_id)",
            vec![],
        )
        .expect("probe index");
    let controls = cassie.runtime.query_controls(Instant::now());
    let functions = HashMap::new();
    let env = source_execution_env(&cassie, Some(&session), &functions, &[], &controls);
    let parsed = crate::sql::parse_statement(
        "SELECT f.id FROM projected_products AS d
         JOIN projected_facts AS f ON d.id = f.product_id WHERE d.id = 10",
    )
    .expect("parse");
    let bound = crate::sql::bind(parsed, &cassie.catalog).expect("bind");
    let plan = crate::planner::logical::plan(&bound).expect("plan");
    let mut chain = Chain::from_plan(&env, &plan).expect("indexed join");

    // Act
    chain.project_fields(&env, &plan).expect("field demand");

    // Assert
    assert!(chain.anchor.is_some());
    assert_eq!(
        chain
            .first
            .projection
            .as_ref()
            .expect("omit category")
            .fields,
        ["id"]
    );
    assert!(controls.current_query_memory_bytes() > 0);
    drop(chain);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

fn fixture() -> (Cassie, CassieSession) {
    fixture_with_access_method("columnar")
}

fn fixture_with_access_method(access_method: &str) -> (Cassie, CassieSession) {
    let mut config = CassieRuntimeConfig::default();
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    cassie.startup().expect("bootstrap");
    let session = cassie.create_session("root", None);
    let create_facts = format!(
        "CREATE TABLE projected_facts (
            id INTEGER PRIMARY KEY, product_id INTEGER NOT NULL, amount INTEGER, padding INTEGER
        ) USING {access_method}"
    );
    for sql in [
        create_facts.as_str(),
        "CREATE TABLE projected_products (id INTEGER PRIMARY KEY, category TEXT NOT NULL)",
        "INSERT INTO projected_facts VALUES (1, 10, 20, 55), (2, 10, NULL, 60)",
        "INSERT INTO projected_products VALUES (10, 'tools')",
    ] {
        cassie.execute_sql(&session, sql, vec![]).expect("seed");
    }
    (cassie, session)
}

#[test]
fn should_read_only_demanded_column_fields_for_an_indexed_join() {
    // Arrange
    let (cassie, session) = fixture();
    let query = "SELECT d.category, SUM(f.amount)
        FROM projected_facts AS f JOIN projected_products AS d ON d.id = f.product_id
        WHERE f.id = 1 GROUP BY d.category ORDER BY d.category";
    let wide_query = query.replace("SUM(f.amount)", "SUM(f.amount), SUM(f.padding)");
    let before = cassie.midge.query_scan_entries_for_diagnostics();

    // Act
    let narrow = cassie.execute_sql(&session, query, vec![]).expect("narrow");
    let after_narrow = cassie.midge.query_scan_entries_for_diagnostics();
    let wide = cassie
        .execute_sql(&session, &wide_query, vec![])
        .expect("wide");
    let after_wide = cassie.midge.query_scan_entries_for_diagnostics();

    // Assert
    assert_eq!(
        narrow.rows(),
        &[vec![Value::String("tools".into()), Value::Int64(20)]]
    );
    assert_eq!(
        wide.rows(),
        &[vec![
            Value::String("tools".into()),
            Value::Int64(20),
            Value::Int64(55)
        ]]
    );
    assert_eq!(
        cassie.runtime.snapshot().joins.last_strategy,
        "indexed_join_chain"
    );
    assert_eq!((after_wide - after_narrow) - (after_narrow - before), 1);
}

#[test]
fn should_preserve_nullable_aggregate_inputs_after_filtering_on_an_unselected_field() {
    // Arrange
    let (cassie, session) = fixture();

    // Act
    // A computed aggregate input keeps this join on the chain: the typed
    // star folds plain column inputs only.
    let result = cassie
        .execute_sql(
            &session,
            "SELECT d.category, COUNT(*), COUNT(f.amount + 0)
             FROM projected_facts AS f JOIN projected_products AS d ON d.id = f.product_id
             WHERE f.padding BETWEEN 55 AND 60
             GROUP BY d.category HAVING COUNT(*) > 1 ORDER BY d.category",
            vec![],
        )
        .expect("grouped");

    // Assert
    assert_eq!(
        result.rows(),
        &[vec![
            Value::String("tools".into()),
            Value::Int64(2),
            Value::Int64(1)
        ]]
    );
    assert_eq!(
        cassie.runtime.snapshot().joins.last_strategy,
        "indexed_join_chain"
    );
}

#[test]
fn should_prune_join_fields_when_order_ordinals_reference_projection_aliases() {
    // Arrange
    let (cassie, session) = fixture();
    let before = cassie.runtime.snapshot().read_paths;

    // Act
    // A computed aggregate input keeps this join on the chain: the typed
    // star folds plain column inputs only.
    let result = cassie
        .execute_sql(
            &session,
            "SELECT d.category, GROUPING(d.category) AS is_total, SUM(f.amount + 0)
             FROM projected_facts AS f JOIN projected_products AS d ON d.id = f.product_id
             WHERE f.padding BETWEEN 55 AND 60
             GROUP BY ROLLUP(d.category) ORDER BY 2, 1 NULLS LAST",
            vec![],
        )
        .expect("rollup");
    let after = cassie.runtime.snapshot().read_paths;

    // Assert
    assert_eq!(
        result.rows(),
        &[
            vec![
                Value::String("tools".into()),
                Value::Int64(0),
                Value::Int64(20)
            ],
            vec![Value::Null, Value::Int64(1), Value::Int64(20)]
        ]
    );
    assert_eq!(
        after.collection_scan_fields - before.collection_scan_fields,
        3
    );
}

#[test]
fn should_decode_all_fields_for_an_unanchored_heap_rollup() {
    // Arrange
    let (cassie, session) = fixture_with_access_method("heap");
    let before = cassie.runtime.snapshot().read_paths;

    // Act
    // A computed aggregate input keeps this join on the chain: the typed
    // star folds plain column inputs only.
    let result = cassie
        .execute_sql(
            &session,
            "SELECT d.category, GROUPING(d.category) AS is_total, SUM(f.amount + 0)
             FROM projected_facts AS f JOIN projected_products AS d ON d.id = f.product_id
             WHERE f.padding BETWEEN 55 AND 60
             GROUP BY ROLLUP(d.category) ORDER BY 2, 1 NULLS LAST",
            vec![],
        )
        .expect("heap rollup");
    let after = cassie.runtime.snapshot().read_paths;

    // Assert
    assert_eq!(
        result.rows(),
        &[
            vec![
                Value::String("tools".into()),
                Value::Int64(0),
                Value::Int64(20)
            ],
            vec![Value::Null, Value::Int64(1), Value::Int64(20)]
        ]
    );
    assert_eq!(
        cassie.runtime.snapshot().joins.last_strategy,
        "indexed_join_chain"
    );
    assert_eq!(
        after.collection_scan_fields - before.collection_scan_fields,
        4
    );
}
