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
    let describe_key = cassie
        .prepared_dml_plan_cache_key_for_session(
            &session,
            &parsed,
            fingerprint,
            &[20],
        )
        .expect("Describe DML plan key");
    let after_describe = cassie.runtime.snapshot().plan_cache;
    cassie
        .validate_pgwire_bind_with_controls_and_describe_key(
            &session,
            parsed,
            fingerprint,
            &[20],
            &[Value::Int64(3)],
            &controls,
            Some(&describe_key),
        )
        .expect("authoritative Bind");
    let after_bind = cassie.runtime.snapshot().plan_cache;

    // Assert
    assert_eq!(
        after_describe.entries - before.entries,
        1,
        "Describe must add exactly one DML plan entry"
    );
    assert!(
        after_bind.hits - after_describe.hits == 1,
        "authoritative Bind must hit the Describe plan entry"
    );
    assert_eq!(
        after_bind.entries - after_describe.entries,
        0,
        "authoritative Bind must not add a duplicate plan entry"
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
    let describe_key = cassie
        .prepared_dml_plan_cache_key_for_session(
            &session,
            &parsed,
            fingerprint,
            &[20],
        )
        .expect("Describe target key");
    let before_bind = cassie.runtime.snapshot().plan_cache;

    // Act
    session.set_search_path(vec!["authority_shadow".to_owned(), "public".to_owned()]);
    let error = cassie
        .validate_pgwire_bind_with_controls_and_describe_key(
            &session,
            parsed,
            fingerprint,
            &[20],
            &[Value::Int64(3)],
            &controls,
            Some(&describe_key),
        )
        .expect_err("shadow target must fail authoritative Bind");
    let after_bind = cassie.runtime.snapshot().plan_cache;

    // Assert
    assert_eq!(error.descriptor().sql_state, "42601");
    assert_eq!(
        after_bind.hits - before_bind.hits,
        0,
        "shadow target must not reuse the public target plan"
    );
    assert_eq!(
        after_bind.entries - before_bind.entries,
        0,
        "shadow target must not publish a replacement plan entry"
    );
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

#[test]
fn should_reject_prepared_dml_same_search_path_target_replacement_at_authoritative_bind() {
    // Arrange
    let fixture = Fixture::new();
    let cassie = fixture.cassie.as_ref().expect("live Cassie");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE prepared_dml_replaced_target (id INT PRIMARY KEY, n BIGINT)",
            Vec::new(),
        )
        .expect("create original target");
    cassie
        .execute_sql(
            &session,
            "INSERT INTO prepared_dml_replaced_target VALUES (1, 10)",
            Vec::new(),
        )
        .expect("seed original target");
    let parsed =
        crate::sql::parse_statement("UPDATE prepared_dml_replaced_target SET n = n + $1 WHERE id = 1")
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
        .expect("describe original target");
    let describe_key = cassie
        .prepared_dml_plan_cache_key_for_session(
            &session,
            &parsed,
            fingerprint,
            &[20],
        )
        .expect("Describe replacement key");

    // Act
    cassie
        .execute_sql(
            &session,
            "DROP TABLE prepared_dml_replaced_target",
            Vec::new(),
        )
        .expect("drop original target");
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE prepared_dml_replaced_target (id INT PRIMARY KEY, replacement BIGINT)",
            Vec::new(),
        )
        .expect("replace target at the same search path");
    let before_bind = cassie.runtime.snapshot().plan_cache;
    let error = cassie
        .validate_pgwire_bind_with_controls_and_describe_key(
            &session,
            parsed,
            fingerprint,
            &[20],
            &[Value::Int64(3)],
            &controls,
            Some(&describe_key),
        )
        .expect_err("same-name replacement must fail authoritative Bind");
    let after_bind = cassie.runtime.snapshot().plan_cache;

    // Assert
    assert_eq!(error.descriptor().sql_state, "42601");
    assert_eq!(
        after_bind.hits - before_bind.hits,
        0,
        "target replacement must not reuse the old target plan"
    );
    assert_eq!(
        after_bind.entries - before_bind.entries,
        0,
        "target replacement must not publish a stale replacement plan"
    );
    assert_eq!(
        cassie
            .execute_sql(
                &session,
                "SELECT COUNT(*) FROM prepared_dml_replaced_target",
                Vec::new(),
            )
            .expect("replacement target remains unchanged")
            .rows(),
        &[vec![Value::Int64(0)]]
    );
}

#[test]
fn should_reject_prepared_dml_same_name_replacement_in_repeatable_snapshot_at_bind() {
    // Arrange
    let fixture = Fixture::new();
    let cassie = fixture.cassie.as_ref().expect("live Cassie");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE prepared_dml_repeatable_replaced_target (id INT PRIMARY KEY, n BIGINT)",
            Vec::new(),
        )
        .expect("create original target");
    cassie
        .execute_sql(
            &session,
            "INSERT INTO prepared_dml_repeatable_replaced_target VALUES (1, 10)",
            Vec::new(),
        )
        .expect("seed original target");
    cassie
        .execute_sql(
            &session,
            "BEGIN ISOLATION LEVEL REPEATABLE READ READ WRITE",
            Vec::new(),
        )
        .expect("begin repeatable snapshot");
    cassie
        .execute_sql(
            &session,
            "SELECT n FROM prepared_dml_repeatable_replaced_target",
            Vec::new(),
        )
        .expect("capture repeatable snapshot");
    let parsed =
        crate::sql::parse_statement(
            "UPDATE prepared_dml_repeatable_replaced_target SET n = n + $1 WHERE id = 1",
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
        .expect("Describe retains the original snapshot target");
    let describe_key =
        cassie.prepared_dml_plan_cache_key_for_session(&session, &parsed, fingerprint, &[20]);
    assert!(describe_key.is_none());

    let writer = cassie.create_session("tester", None);
    cassie
        .execute_sql(
            &writer,
            "DROP TABLE prepared_dml_repeatable_replaced_target",
            Vec::new(),
        )
        .expect("drop original target outside the snapshot");
    cassie
        .execute_sql(
            &writer,
            "CREATE TABLE prepared_dml_repeatable_replaced_target (id INT PRIMARY KEY, replacement BIGINT)",
            Vec::new(),
        )
        .expect("replace target at the same name outside the snapshot");
    let before_bind = cassie.runtime.snapshot().plan_cache;

    // Act
    let error = cassie
        .validate_pgwire_bind_with_controls_and_describe_key(
            &session,
            parsed,
            fingerprint,
            &[20],
            &[Value::Int64(3)],
            &controls,
            None,
        )
        .expect_err("same-name live replacement must not escape the repeatable snapshot");
    let after_bind = cassie.runtime.snapshot().plan_cache;

    // Assert
    assert_eq!(error.descriptor().sql_state, "42601");
    assert_eq!(
        after_bind.hits - before_bind.hits,
        0,
        "same-name replacement must not hit a live DML plan"
    );
    assert_eq!(
        after_bind.entries - before_bind.entries,
        0,
        "same-name replacement must not publish a live DML plan"
    );
}

#[test]
fn should_reject_prepared_dml_parameter_oid_mismatch_at_authoritative_bind() {
    // Arrange
    let fixture = Fixture::new();
    let cassie = fixture.cassie.as_ref().expect("live Cassie");
    let session = cassie.create_session("tester", None);
    cassie
            .execute_sql(
                &session,
                "CREATE TABLE prepared_dml_oid_mismatch (id INT PRIMARY KEY, n BIGINT)",
                Vec::new(),
            )
            .expect("create target");
    let parsed =
            crate::sql::parse_statement("UPDATE prepared_dml_oid_mismatch SET n = n + $1 WHERE id = 1")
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
            .expect("describe with BIGINT parameter");
    let describe_key = cassie
            .prepared_dml_plan_cache_key_for_session(
                &session,
                &parsed,
                fingerprint,
                &[20],
            )
            .expect("Describe OID key");
    let before_bind = cassie.runtime.snapshot().plan_cache;

    // Act
    let error = cassie
            .validate_pgwire_bind_with_controls_and_describe_key(
                &session,
                parsed,
                fingerprint,
                &[21],
                &[Value::Int64(3)],
                &controls,
                Some(&describe_key),
            )
            .expect_err("different parameter OID must not reuse the Describe plan");
    let after_bind = cassie.runtime.snapshot().plan_cache;

    // Assert
    assert_eq!(error.descriptor().sql_state, "42601");
    assert_eq!(
            after_bind.hits - before_bind.hits,
            0,
            "parameter OID mismatch must not reuse the Describe plan"
    );
    assert_eq!(
            after_bind.entries - before_bind.entries,
            0,
            "parameter OID mismatch must not publish a live DML plan entry"
    );
}

#[test]
fn should_reject_prepared_dml_missing_column_after_describe_at_authoritative_bind() {
    // Arrange
    let fixture = Fixture::new();
    let cassie = fixture.cassie.as_ref().expect("live Cassie");
    let session = cassie.create_session("tester", None);
    for sql in [
            "CREATE TABLE prepared_dml_missing_column (id INT PRIMARY KEY, n BIGINT)",
            "INSERT INTO prepared_dml_missing_column VALUES (1, 10)",
    ] {
            cassie.execute_sql(&session, sql, Vec::new()).expect(sql);
    }
    let parsed =
            crate::sql::parse_statement("UPDATE prepared_dml_missing_column SET n = n + $1 WHERE id = 1")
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
            .expect("describe before column drop");
    let describe_key = cassie
            .prepared_dml_plan_cache_key_for_session(
                &session,
                &parsed,
                fingerprint,
                &[20],
            )
            .expect("Describe target key");

    // Act
    cassie
            .execute_sql(
                &session,
                "ALTER TABLE prepared_dml_missing_column DROP COLUMN n",
                Vec::new(),
            )
            .expect("drop live target column");
    let error = cassie
            .validate_pgwire_bind_with_controls_and_describe_key(
                &session,
                parsed,
                fingerprint,
                &[20],
                &[Value::Int64(3)],
                &controls,
                Some(&describe_key),
            )
            .expect_err("missing target column must fail Bind");
    let rows = cassie
            .execute_sql(
                &session,
                "SELECT id FROM prepared_dml_missing_column",
                Vec::new(),
            )
            .expect("read unchanged target")
            .rows()
            .to_vec();

    // Assert
    assert_eq!(error.descriptor().sql_state, "42601");
    assert_eq!(rows, vec![vec![Value::Int64(1)]]);
}

#[test]
fn should_reject_prepared_dml_catalog_epoch_change_without_reuse() {
    // Arrange
    let fixture = Fixture::new();
    let cassie = fixture.cassie.as_ref().expect("live Cassie");
    let session = cassie.create_session("tester", None);
    cassie
            .execute_sql(
                &session,
                "CREATE TABLE prepared_dml_catalog_epoch (id INT PRIMARY KEY, n BIGINT)",
                Vec::new(),
            )
            .expect("create target");
    let parsed =
            crate::sql::parse_statement("UPDATE prepared_dml_catalog_epoch SET n = n + $1 WHERE id = 1")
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
            .expect("describe target");
    let describe_key = cassie
            .prepared_dml_plan_cache_key_for_session(
                &session,
                &parsed,
                fingerprint,
                &[20],
            )
            .expect("Describe catalog key");

    // Act
    cassie
            .execute_sql(
                &session,
                "CREATE TABLE unrelated_catalog_epoch_witness (id INT)",
                Vec::new(),
            )
            .expect("advance live catalog epoch");
    let after_catalog_change = cassie.runtime.snapshot().plan_cache;
    cassie
            .validate_pgwire_bind_with_controls_and_describe_key(
                &session,
                parsed,
                fingerprint,
                &[20],
                &[Value::Int64(3)],
                &controls,
                Some(&describe_key),
            )
            .expect("live catalog epoch replan");
    let after_bind = cassie.runtime.snapshot().plan_cache;

    // Assert
    assert_eq!(
            after_bind.hits - after_catalog_change.hits,
            0,
            "catalog epoch change must not reuse the old Describe plan"
    );
    assert_eq!(
            after_bind.entries - after_catalog_change.entries,
            1,
            "catalog epoch change must publish one live plan entry"
    );
}

#[test]
fn should_reuse_prepared_dml_plan_across_repeated_data_epochs() {
    // Arrange
    let fixture = Fixture::new();
    let cassie = fixture.cassie.as_ref().expect("live Cassie");
    let session = cassie.create_session("tester", None);
    cassie
            .execute_sql(
                &session,
                "CREATE TABLE prepared_dml_data_epoch (id INT PRIMARY KEY, n BIGINT)",
                Vec::new(),
            )
            .expect("create target");
    cassie
            .execute_sql(
                &session,
                "INSERT INTO prepared_dml_data_epoch VALUES (1, 10)",
                Vec::new(),
            )
            .expect("seed target");
    let parsed =
            crate::sql::parse_statement("UPDATE prepared_dml_data_epoch SET n = n + $1 WHERE id = 1")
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
            .expect("describe target");
    let describe_key = cassie
            .prepared_dml_plan_cache_key_for_session(
                &session,
                &parsed,
                fingerprint,
                &[20],
            )
            .expect("Describe DML key");
    cassie
            .validate_pgwire_bind_with_controls_and_describe_key(
                &session,
                parsed.clone(),
                fingerprint,
                &[20],
                &[Value::Int64(3)],
                &controls,
                Some(&describe_key),
            )
            .expect("Bind target");
    let before_executes = cassie.runtime.snapshot().plan_cache;
    let before_data_epoch = cassie.runtime.data_epoch();

    // Act
    cassie
            .execute_sql_with_controls(
                &session,
                "UPDATE prepared_dml_data_epoch SET n = n + $1 WHERE id = 1",
                vec![Value::Int64(3)],
                ExecutionMode::ExtendedQuery,
                &controls,
            )
            .expect("first live DML execution");
    let after_first = cassie.runtime.snapshot().plan_cache;
    let after_first_data_epoch = cassie.runtime.data_epoch();
    let key_after_first = cassie
            .prepared_dml_plan_cache_key_for_session(
                &session,
                &parsed,
                fingerprint,
                &[20],
            )
            .expect("live key after first DML execution");
    assert_eq!(
            &describe_key,
            &key_after_first,
            "DML physical plan key must remain stable across row-only data epochs"
    );
    cassie
            .execute_sql_with_controls(
                &session,
                "UPDATE prepared_dml_data_epoch SET n = n + $1 WHERE id = 1",
                vec![Value::Int64(4)],
                ExecutionMode::ExtendedQuery,
                &controls,
            )
            .expect("second live DML execution");
    let after_second = cassie.runtime.snapshot().plan_cache;
    let rows = cassie
            .execute_sql(
                &session,
                "SELECT n FROM prepared_dml_data_epoch",
                Vec::new(),
            )
            .expect("read repeated DML result")
            .rows()
            .to_vec();

    // Assert
    assert!(after_first_data_epoch > before_data_epoch);
    assert_eq!(
            after_first.hits - before_executes.hits,
            1,
            "first execution must reuse the prepared DML plan"
    );
    assert_eq!(
            after_second.hits - after_first.hits,
            1,
            "second execution must reuse the same plan after a data epoch change"
    );
    assert_eq!(
            after_second.entries - before_executes.entries,
            0,
            "repeated executions must not add plan entries"
    );
    assert_eq!(rows, vec![vec![Value::Int64(17)]]);
}

#[test]
fn should_compile_prepared_dml_against_repeatable_read_snapshot_without_live_plan_key_reuse() {
    // Arrange
    let fixture = Fixture::new();
    let cassie = fixture.cassie.as_ref().expect("live Cassie");
    let session = cassie.create_session("tester", None);
    let controls = cassie.runtime.query_controls(Instant::now());
    for sql in [
        "CREATE TABLE prepared_dml_repeatable_snapshot (id INT PRIMARY KEY, n BIGINT)",
        "INSERT INTO prepared_dml_repeatable_snapshot VALUES (1, 10)",
        "BEGIN ISOLATION LEVEL REPEATABLE READ READ WRITE",
        "SELECT n FROM prepared_dml_repeatable_snapshot",
    ] {
        cassie.execute_sql(&session, sql, Vec::new()).expect(sql);
    }
    assert!(session.transaction_catalog_snapshot().is_some());
    let parsed = crate::sql::parse_statement(
        "UPDATE prepared_dml_repeatable_snapshot SET n = n + $1 WHERE id = 1",
    )
    .expect("parse snapshot DML");
    let fingerprint = crate::runtime::sql_fingerprint(&parsed);
    let before = cassie.runtime.snapshot().plan_cache;

    // Act
    let snapshot_key = cassie
        .prepared_dml_plan_cache_key_for_session(
            &session,
            &parsed,
            fingerprint,
            &[20],
        );
    cassie
        .describe_pgwire_parsed_statement_for_session(
            &session,
            parsed.clone(),
            fingerprint,
            &[20],
        )
        .expect("Describe must use the retained snapshot catalog");
    cassie
        .validate_pgwire_bind_with_controls_and_describe_key(
            &session,
            parsed,
            fingerprint,
            &[20],
            &[Value::Int64(3)],
            &controls,
            snapshot_key.as_ref(),
        )
        .expect("Bind must compile cold against the retained snapshot catalog");
    let after = cassie.runtime.snapshot().plan_cache;
    let snapshot_rows = cassie
        .execute_sql(
            &session,
            "SELECT n FROM prepared_dml_repeatable_snapshot",
            Vec::new(),
        )
        .expect("snapshot catalog and row view remain readable")
        .rows()
        .to_vec();

    // Assert
    assert!(snapshot_key.is_none());
    assert_eq!(
        after.hits - before.hits,
        0,
        "snapshot-bound DML must not reuse a live plan"
    );
    assert_eq!(
        after.entries - before.entries,
        0,
        "snapshot-bound DML must not publish a live plan key"
    );
    assert_eq!(snapshot_rows, vec![vec![Value::Int64(10)]]);
}

#[test]
fn should_keep_utility_and_session_objects_out_of_prepared_dml_plan_cache() {
    // Arrange
    let fixture = Fixture::new();
    let cassie = fixture.cassie.as_ref().expect("live Cassie");
    let session = cassie.create_session("tester", None);
    let controls = cassie.runtime.query_controls(Instant::now());
    let before = cassie.runtime.snapshot().plan_cache;

    // Act
    for (sql, oids) in [
            ("SET search_path TO public", &[][..]),
            ("PREPARE cold_session_plan AS SELECT 1", &[][..]),
    ] {
            let parsed = crate::sql::parse_statement(sql).expect("parse non-DML statement");
            let fingerprint = crate::runtime::sql_fingerprint(&parsed);
            cassie
                .describe_pgwire_parsed_statement_for_session(
                    &session,
                    parsed.clone(),
                    fingerprint,
                    oids,
                )
                .expect("describe non-DML object");
            cassie
                .validate_pgwire_bind_with_controls(
                    &session,
                    parsed,
                    fingerprint,
                    oids,
                    &[],
                    &controls,
                )
                .expect("Bind non-DML object");
    }
    let after = cassie.runtime.snapshot().plan_cache;

    // Assert
    assert_eq!(
            after.entries - before.entries,
            0,
            "utility/session objects must remain cold"
    );
}

#[test]
fn should_keep_transaction_catalog_overlay_out_of_prepared_dml_plan_cache() {
    // Arrange
    let fixture = Fixture::new();
    let cassie = fixture.cassie.as_ref().expect("live Cassie");
    let session = cassie.create_session("tester", None);
    cassie
            .execute_sql(
                &session,
                "CREATE TABLE prepared_dml_overlay_cold (id INT PRIMARY KEY, n BIGINT)",
                Vec::new(),
            )
            .expect("create target");
    session.begin_transaction(None).expect("begin");
    cassie
            .execute_sql(
                &session,
                "ALTER TABLE prepared_dml_overlay_cold ADD COLUMN extra TEXT",
                Vec::new(),
            )
            .expect("create catalog overlay");
    assert!(session.transaction_catalog_overlay().is_some());
    let parsed = crate::sql::parse_statement(
            "UPDATE prepared_dml_overlay_cold SET n = n + $1 WHERE id = 1",
    )
    .expect("parse overlay DML");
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
            .expect("Describe overlay DML");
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
            .expect("Bind overlay DML");
    let after_bind = cassie.runtime.snapshot().plan_cache;

    // Assert
    assert_eq!(
            after_describe.entries - before.entries,
            0,
            "Describe must not cache a transaction catalog overlay"
    );
    assert_eq!(
            after_bind.entries - after_describe.entries,
            0,
            "Bind must not cache a transaction catalog overlay"
    );
}
