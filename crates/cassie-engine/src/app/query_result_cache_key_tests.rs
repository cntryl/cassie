use cassie_runtime::cache::ExecutionMode;
use std::path::PathBuf;
use std::time::Instant;

use crate::config::CassieRuntimeLimits;
use cassie_runtime::controls::QueryExecutionControls;

use super::Cassie;

struct Fixture {
    cassie: Option<Cassie>,
    path: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("cassie-result-key-{}", uuid::Uuid::new_v4()));
        let cassie = Cassie::new_with_data_dir(&path).expect("Cassie fixture");
        Self {
            cassie: Some(cassie),
            path,
        }
    }

    fn cassie(&self) -> &Cassie {
        self.cassie.as_ref().expect("live fixture")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        drop(self.cassie.take());
        if self.path.exists() {
            std::fs::remove_dir_all(&self.path).expect("retired store cleanup");
        }
    }
}

fn controls(budget: usize) -> QueryExecutionControls {
    QueryExecutionControls::from_limits(
        &CassieRuntimeLimits {
            query_memory_budget_bytes: budget,
            query_timeout_ms: 0,
            ..CassieRuntimeLimits::default()
        },
        Instant::now(),
    )
}

#[test]
fn should_retain_transient_result_cache_key_admission_until_context_retirement() {
    // Arrange
    let fixture = Fixture::new();
    let cassie = fixture.cassie();
    let session = cassie.create_session("tester", Some("key_database".to_owned()));
    session.set_search_path(vec!["public".to_owned(), "key_schema".repeat(32)]);
    let parsed = crate::sql::parser::parse_statement("SELECT 1").expect("parsed SQL");
    let controls = controls(64 * 1024);

    // Act
    let context = cassie
        .query_cache_context_with_controls(
            &session,
            &parsed,
            crate::runtime::sql_fingerprint(&parsed),
            &[],
            (ExecutionMode::SimpleQuery, &[]),
            &controls,
        )
        .expect("baseline context construction");
    let live = controls.current_query_memory_bytes();
    let preserved = context.exec_cache_key.as_ref().is_some_and(|key| {
        key.user == session.user
            && key.database == session.database
            && key.search_path == session.search_path()
    });
    drop(context);
    let released = controls.current_query_memory_bytes();
    let peak = controls.peak_query_memory_bytes();
    drop(fixture);

    // Assert
    assert!(preserved);
    assert!(
        live > 0,
        "the nested transient lookup key must be admitted while owned"
    );
    assert!(peak >= live);
    assert_eq!(released, 0);
}

#[test]
fn should_bypass_optional_result_cache_key_given_no_memory() {
    // Arrange
    let fixture = Fixture::new();
    let cassie = fixture.cassie();
    let session = cassie.create_session("tester", None);
    let parsed = crate::sql::parser::parse_statement("SELECT 1").expect("parsed SQL");
    let controls = controls(0);
    let before = cassie
        .runtime
        .snapshot()
        .execution_result_cache
        .bypass_reasons
        .get("memory_budget")
        .copied()
        .unwrap_or_default();

    // Act
    let context = cassie
        .query_cache_context_with_controls(
            &session,
            &parsed,
            crate::runtime::sql_fingerprint(&parsed),
            &[],
            (ExecutionMode::SimpleQuery, &[]),
            &controls,
        )
        .expect("baseline context construction");
    let bypassed = context.exec_cache_key.is_none();
    let eligible = context.is_select && context.cache_key.is_some();
    let after = cassie
        .runtime
        .snapshot()
        .execution_result_cache
        .bypass_reasons
        .get("memory_budget")
        .copied()
        .unwrap_or_default();
    drop(context);
    let released = controls.current_query_memory_bytes();
    drop(fixture);

    // Assert
    assert!(
        bypassed,
        "an optional key cannot allocate against an exhausted query budget"
    );
    assert!(
        eligible,
        "result-cache denial must preserve query and planner eligibility"
    );
    assert_eq!(after, before + 1);
    assert_eq!(released, 0);
}

fn without_result_cache() -> Cassie {
    let mut config = crate::config::CassieRuntimeConfig::default();
    config.limits.execution_result_cache_enabled =
        crate::config::ExecutionResultCacheEnabled::disabled();
    Cassie::new_in_memory_with_config(config).expect("disabled result cache fixture")
}

#[test]
fn should_skip_result_key_admission_when_the_cache_is_disabled() {
    // Arrange
    let cassie = without_result_cache();
    let session = cassie.create_session("tester", Some("key_database".to_owned()));
    session.set_search_path(vec!["public".to_owned(), "key_schema".repeat(32)]);
    let simple = crate::sql::parse_statement("SELECT 1").expect("simple SQL");
    let extended = crate::sql::parse_statement("SELECT $1 AS a, $2 AS b").expect("extended SQL");
    let params = [crate::types::Value::Int64(1), crate::types::Value::Int64(2)];
    let cases = [
        (&simple, &[][..], ExecutionMode::SimpleQuery, &[][..]),
        (
            &extended,
            &params[..],
            ExecutionMode::ExtendedQuery,
            &[21, 20][..],
        ),
        (
            &extended,
            &params[..],
            ExecutionMode::ExtendedQuery,
            &[20, 21][..],
        ),
    ];
    let before = cassie
        .runtime
        .snapshot()
        .execution_result_cache
        .bypass_reasons;
    let controls = controls(0);

    // Act
    let contexts = cases.map(|(parsed, values, mode, oids)| {
        let fingerprint = crate::runtime::sql_fingerprint(parsed);
        let expected = cassie.plan_cache_key_from_fingerprint(
            fingerprint,
            oids,
            mode,
            session.database.clone(),
            &cassie.binding_search_path(&session),
        );
        let context = cassie
            .query_cache_context_with_controls(
                &session,
                parsed,
                fingerprint,
                values,
                (mode, oids),
                &controls,
            )
            .expect("disabled cache context");
        (context, expected)
    });
    let after = cassie
        .runtime
        .snapshot()
        .execution_result_cache
        .bypass_reasons;

    // Assert
    for (context, expected) in contexts {
        assert!(context.is_select);
        assert_eq!(context.cache_key, Some(expected));
        assert!(context.exec_cache_key.is_none());
    }
    assert_eq!(controls.peak_query_memory_bytes(), 0);
    assert_eq!(controls.request_memory().budget_refusal_revision(), 0);
    assert_eq!(controls.current_query_memory_bytes(), 0);
    assert_eq!(after, before);
}

#[test]
fn should_report_disabled_result_cache_at_the_execution_boundary() {
    // Arrange
    use crate::types::Value;

    let cassie = without_result_cache();
    let session = cassie.create_session("tester", None);
    let simple = "SELECT 7 AS answer";
    let extended =
        crate::sql::parse_statement("SELECT $1::BIGINT AS answer").expect("extended SQL");
    let fingerprint = crate::runtime::sql_fingerprint(&extended);
    let before = cassie.runtime.snapshot();

    // Act
    let results = [11, 13].map(|value| {
        let simple_rows = cassie
            .execute_sql(&session, simple, vec![])
            .expect("simple query");
        let controls = cassie.runtime.query_controls(Instant::now());
        let extended_rows = cassie
            .execute_parsed_statement_core_with_parameter_oids(
                &session,
                extended.clone(),
                fingerprint,
                (vec![Value::Int64(value)], &[20]),
                ExecutionMode::ExtendedQuery,
                &controls,
            )
            .expect("typed extended query");
        (simple_rows.rows().to_vec(), extended_rows.rows().to_vec())
    });
    let after = cassie.runtime.snapshot();

    // Assert
    assert_eq!(
        results,
        [
            (vec![vec![Value::Int64(7)]], vec![vec![Value::Int64(11)]]),
            (vec![vec![Value::Int64(7)]], vec![vec![Value::Int64(13)]]),
        ]
    );
    let before_result = &before.execution_result_cache;
    let after_result = &after.execution_result_cache;
    let bypass = |cache: &crate::runtime::ExecutionResultCacheSnapshot, reason| {
        cache
            .bypass_reasons
            .get(reason)
            .copied()
            .unwrap_or_default()
    };
    assert_eq!(
        bypass(after_result, "disabled") - bypass(before_result, "disabled"),
        4
    );
    assert_eq!(
        bypass(after_result, "memory_budget"),
        bypass(before_result, "memory_budget")
    );
    assert_eq!(after_result.hits, before_result.hits);
    assert_eq!(after_result.misses, before_result.misses);
    assert_eq!(after_result.entries, before_result.entries);
    assert!(after.plan_cache.hits - before.plan_cache.hits >= 2);
}

#[test]
fn should_reject_interrupted_disabled_result_cache_contexts() {
    // Arrange
    let cassie = without_result_cache();
    let session = cassie.create_session("tester", None);
    let statement = crate::sql::parse_statement("SELECT 1").expect("SQL");
    let cancellation = cassie_runtime::controls::QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &CassieRuntimeLimits::default(),
        Instant::now(),
        cancellation.clone(),
    );
    cancellation.cancel();

    // Act
    let result = cassie.query_cache_context_with_controls(
        &session,
        &statement,
        crate::runtime::sql_fingerprint(&statement),
        &[],
        (ExecutionMode::SimpleQuery, &[]),
        &controls,
    );

    // Assert
    assert!(matches!(
        result,
        Err(cassie_runtime::CassieError::QueryCanceled)
    ));
    assert_eq!(controls.peak_query_memory_bytes(), 0);
}

#[test]
fn should_admit_an_enabled_result_key_at_zero_store_capacity() {
    // Arrange
    let mut config = crate::config::CassieRuntimeConfig::default();
    config.limits.execution_result_cache_max_entries = 0;
    let cassie = Cassie::new_in_memory_with_config(config).expect("enabled result cache fixture");
    let session = cassie.create_session("tester", None);
    let statement = crate::sql::parse_statement("SELECT 1").expect("SQL");
    let controls = controls(4096);

    // Act
    let context = cassie
        .query_cache_context_with_controls(
            &session,
            &statement,
            crate::runtime::sql_fingerprint(&statement),
            &[],
            (ExecutionMode::SimpleQuery, &[]),
            &controls,
        )
        .expect("enabled cache context");

    // Assert
    assert!(context.exec_cache_key.is_some());
    assert!(controls.current_query_memory_bytes() > 0);
    drop(context);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}
