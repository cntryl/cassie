//! Rebuildable plan epochs cannot bypass the new concrete integer signatures.
use super::*;
use crate::runtime::query_cache;
use crate::sql::ast::{BinaryOp, Expr, SelectItem};
use crate::types::Value;
use cassie_runtime::cache::ExecutionMode;
use std::sync::Arc;
use std::time::Instant;

struct Fixture {
    cassie: Option<Cassie>,
}
impl Fixture {
    fn new() -> Self {
        let mut config = crate::config::CassieRuntimeConfig::default();
        config.limits.cf2_plan_ttl_seconds = 60;
        let cassie = Cassie::new_in_memory_with_config(config)
            .expect("Cassie");
        cassie.startup().expect("startup");
        Self { cassie: Some(cassie) }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        drop(self.cassie.take());
    }
}
struct Evidence {
    legacy_rows: Vec<Vec<Value>>,
    error: CassieError,
    misses: u64,
    live_bytes: usize,
    legacy_readable: bool,
}

fn without_integer_signature(expr: &Expr) -> Expr {
    let mut expr = expr.map_children(without_integer_signature);
    if let Expr::Binary { op, .. } = &mut expr {
        if matches!(op, BinaryOp::Integer { .. }) {
            *op = BinaryOp::Add;
        }
    }
    expr
}

fn probe(persisted: bool) -> Evidence {
    let fixture = Fixture::new();
    let cassie = fixture.cassie.as_ref().expect("live Cassie");
    let session = cassie.create_session("tester", None);
    let parsed = crate::sql::parse_statement("SELECT 2147483647::INT+1 AS n").expect("parse");
    let fingerprint = crate::runtime::sql_fingerprint(&parsed);
    let controls = cassie.runtime.query_controls(Instant::now());
    let current = cassie
        .compile_physical_plan(parsed.clone(), Some(&session), Some(&controls))
        .expect("compile");
    let mut logical = current.logical.clone();
    for item in &mut logical.projection {
        if let SelectItem::Expr { expr, .. } = item {
            *expr = without_integer_signature(expr);
        }
    }
    let legacy = Arc::<crate::planner::physical::PhysicalPlan>::new(
        cassie_planner::physical::build(logical),
    );
    let legacy_rows = cassie
        .execute_physical_statement(&session, &legacy, Vec::new(), &controls)
        .expect("old int8 behavior")
        .rows()
        .to_vec();
    let mut key = cassie.plan_cache_key_from_fingerprint(
        fingerprint,
        &[],
        ExecutionMode::ExtendedQuery,
        session.database.clone(),
        &session.search_path(),
    );
    key.cost_model_version = 4;
    if persisted {
        let outcome = query_cache::observe_non_durable_plan_usage(
            &cassie.midge,
            &cassie.runtime,
            &key,
            &legacy,
            true,
        )
        .expect("persist legacy plan");
        assert!(matches!(
            outcome,
            query_cache::NonDurablePlanOutcome::Durable
        ));
    } else {
        cassie
            .runtime
            .plan_cache_store(key.clone(), Arc::clone(&legacy), true);
    }
    let before = cassie.runtime.snapshot().plan_cache.misses;
    let error = cassie
        .validate_pgwire_bind_with_controls(&session, parsed, fingerprint, &[], &[], &controls)
        .expect_err("current int4 signature overflows");
    let legacy_readable = if persisted {
        query_cache::lookup_plan(&cassie.midge, &cassie.runtime, &key)
            .expect("legacy derived record")
            .is_some()
    } else {
        cassie.runtime.plan_cache_lookup(&key).is_some()
    };
    Evidence {
        legacy_rows,
        error,
        misses: cassie.runtime.snapshot().plan_cache.misses - before,
        live_bytes: controls.current_query_memory_bytes(),
        legacy_readable,
    }
}

#[test]
fn should_reject_legacy_l1_integer_plans_given_bind_validation_when_current_signatures_overflow() {
    // Arrange
    let persisted = false;
    // Act
    let evidence = probe(persisted);
    // Assert
    assert_eq!(
        evidence.legacy_rows,
        vec![vec![Value::Int64(2_147_483_648)]]
    );
    assert_eq!(evidence.error.descriptor().sql_state, "22003");
    assert!(evidence.misses > 0);
    assert_eq!(evidence.live_bytes, 0);
    assert!(evidence.legacy_readable);
}

#[test]
fn should_reject_legacy_l2_integer_plans_given_bind_validation_when_current_signatures_overflow() {
    // Arrange
    let persisted = true;
    // Act
    let evidence = probe(persisted);
    // Assert
    assert_eq!(
        evidence.legacy_rows,
        vec![vec![Value::Int64(2_147_483_648)]]
    );
    assert_eq!(evidence.error.descriptor().sql_state, "22003");
    assert!(evidence.misses > 0);
    assert_eq!(evidence.live_bytes, 0);
    assert!(evidence.legacy_readable);
}

#[test]
fn should_reuse_prepared_dml_describe_plan_at_authoritative_bind() {
    // Arrange
    let fixture = Fixture::new();
    let cassie = fixture.cassie.as_ref().expect("live Cassie");
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE TABLE prepared_dml_reuse (id INT PRIMARY KEY, n BIGINT)",
        "INSERT INTO prepared_dml_reuse VALUES (1, 10)",
    ] {
        cassie.execute_sql(&session, sql, Vec::new()).expect(sql);
    }
    let parsed =
        crate::sql::parse_statement("UPDATE prepared_dml_reuse SET n = n + $1 WHERE id = 1")
            .expect("parse prepared DML");
    let fingerprint = crate::runtime::sql_fingerprint(&parsed);
    let controls = cassie.runtime.query_controls(Instant::now());
    let before = cassie.runtime.snapshot().plan_cache;

    // Act
    cassie
        .describe_pgwire_parsed_statement_for_session(
            &session,
            parsed.clone(),
            fingerprint,
            &[20],
        )
        .expect("describe prepared DML");
    let after_describe = cassie.runtime.snapshot().plan_cache;
    cassie
        .validate_pgwire_bind_with_controls(
            &session,
            parsed,
            fingerprint,
            &[20],
            &[Value::Int64(3)],
            &controls,
        )
        .expect("authoritative Bind");
    let after_bind = cassie.runtime.snapshot().plan_cache;

    // Assert
    assert!(
        after_describe.misses > before.misses,
        "Describe must enter a DML plan in the cache"
    );
    assert_eq!(
        after_describe.entries,
        1,
        "Describe must publish one DML plan entry"
    );
    assert!(
        after_bind.hits > after_describe.hits,
        "authoritative Bind must hit the Describe plan entry"
    );
}

#[test]
fn should_reject_prepared_dml_shadow_target_change_at_authoritative_bind() {
    // Arrange
    let fixture = Fixture::new();
    let cassie = fixture.cassie.as_ref().expect("live Cassie");
    let session = cassie.create_session("tester", None);
    for sql in [
        "CREATE SCHEMA authority_shadow",
        "CREATE TABLE public.prepared_dml_authority_target (id INT PRIMARY KEY, n BIGINT)",
        "CREATE TABLE authority_shadow.prepared_dml_authority_target (id INT PRIMARY KEY, shadow_n BIGINT)",
        "INSERT INTO public.prepared_dml_authority_target VALUES (1, 10)",
        "INSERT INTO authority_shadow.prepared_dml_authority_target VALUES (1, 20)",
    ] {
        cassie.execute_sql(&session, sql, Vec::new()).expect(sql);
    }
    session.set_search_path(vec!["public".to_owned()]);
    let parsed = crate::sql::parse_statement(
        "UPDATE prepared_dml_authority_target SET n = n + $1 WHERE id = 1",
    )
    .expect("parse prepared DML");
    let fingerprint = crate::runtime::sql_fingerprint(&parsed);
    let controls = cassie.runtime.query_controls(Instant::now());
    cassie
        .describe_pgwire_parsed_statement_for_session(
            &session,
            parsed.clone(),
            fingerprint,
            &[20],
        )
        .expect("describe public target");

    // Act
    session.set_search_path(vec!["authority_shadow".to_owned(), "public".to_owned()]);
    let error = cassie
        .validate_pgwire_bind_with_controls(
            &session,
            parsed,
            fingerprint,
            &[20],
            &[Value::Int64(3)],
            &controls,
        )
        .expect_err("shadow target must fail authoritative Bind");

    // Assert
    assert_eq!(error.descriptor().sql_state, "42601");
    assert_eq!(
        cassie
            .execute_sql(
                &session,
                "SELECT n FROM public.prepared_dml_authority_target",
                Vec::new(),
            )
            .expect("public rows")
            .rows(),
        &[vec![Value::Int64(10)]]
    );
    assert_eq!(
        cassie
            .execute_sql(
                &session,
                "SELECT shadow_n FROM authority_shadow.prepared_dml_authority_target",
                Vec::new(),
            )
            .expect("shadow rows")
            .rows(),
        &[vec![Value::Int64(20)]]
    );
}
