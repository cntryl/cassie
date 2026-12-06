//! The captured Bind owner is validated before any replacement becomes visible.

use super::*;
use crate::app::FailureAuthority;
use crate::config::CassieRuntimeConfig;
use crate::pgwire::protocol::PreparedStatement;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
}

#[test]
fn should_reject_stale_bind_without_replacing_a_newer_portal() {
    // Arrange
    let cassie = Arc::new(
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture"),
    );
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    cassie
        .execute_sql(&session, "BEGIN", Vec::new())
        .expect("begin A");
    let operation = session.with_new_wire_operation();
    drop(FailureAuthority::capture_for_operation(&operation));
    cassie
        .execute_sql(&session, "ROLLBACK", Vec::new())
        .expect("rollback A");
    cassie
        .execute_sql(&session, "BEGIN", Vec::new())
        .expect("begin B");
    let mut state = SessionState::new(&cassie.runtime().limits());
    state.prepared_statements.insert(
        "source".to_owned(),
        PreparedStatement {
            id: 1,
            name: "source".into(),
            query: String::new().into(),
            parsed: None,
            sql_fingerprint: 0,
            parameter_count: 0,
            parameter_types: Vec::new().into(),
            described: false,
            memory: None,
        },
    );
    let current = FailureAuthority::capture(&session)
        .identity()
        .expect("owner B");
    state
        .publish_bound_portal(
            Portal {
                name: "p".to_owned(),
                statement_name: "source".to_owned(),
                prepared_id: 1,
                params: Vec::new(),
                parameter_memory: Vec::new(),
                result_formats: Vec::new(),
                described: false,
                suspended: None,
                completed_command: Some("B".to_owned()),
            },
            current,
            None,
            cassie.runtime(),
            1,
        )
        .expect("portal B");
    let mut output = Vec::new();
    // Act
    let result = runtime().block_on(handle_bind(
        Arc::clone(&cassie),
        cassie.runtime(),
        &mut output,
        &mut state,
        &operation,
        BindRequest {
            portal: "p".to_owned(),
            statement: "source".to_owned(),
            parameter_formats: Vec::new(),
            parameters: Vec::new(),
            result_formats: Vec::new(),
            trace_parent: None,
            input_memory: None,
        },
    ));
    // Assert
    assert_eq!(result.expect_err("stale Bind").pg_error.code, "25000");
    assert!(output.is_empty(), "stale Bind must not emit BindComplete");
    assert_eq!(state.portals["p"].completed_command.as_deref(), Some("B"));
    assert_eq!(state.portal_owner_identity("p"), Some(current));
}

#[test]
fn should_publish_an_idle_bind_without_starting_a_mutation_transaction() {
    // Arrange
    let cassie = Arc::new(
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture"),
    );
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    let operation = session.with_new_wire_operation();
    let owner = FailureAuthority::capture_for_operation(&operation)
        .identity()
        .expect("idle owner");
    let mut state = SessionState::new(&cassie.runtime().limits());
    state.prepared_statements.insert(
        "source".to_owned(),
        PreparedStatement {
            id: 1,
            name: "source".into(),
            query: String::new().into(),
            parsed: None,
            sql_fingerprint: 0,
            parameter_count: 0,
            parameter_types: Vec::new().into(),
            described: false,
            memory: None,
        },
    );
    let mut output = Vec::new();
    // Act
    runtime()
        .block_on(handle_bind(
            Arc::clone(&cassie),
            cassie.runtime(),
            &mut output,
            &mut state,
            &operation,
            BindRequest {
                portal: "p".to_owned(),
                statement: "source".to_owned(),
                parameter_formats: Vec::new(),
                parameters: Vec::new(),
                result_formats: Vec::new(),
                trace_parent: None,
                input_memory: None,
            },
        ))
        .expect("idle Bind");
    // Assert
    assert_eq!(output, vec![b'2', 0, 0, 0, 4]);
    assert_eq!(session.transaction_status(), "idle");
    assert!(state.portal_owners.belongs_to("p", owner));
    assert!(state.portal_memory_controls.current_query_memory_bytes() > 0);
    state.remove_portal("p");
    assert_eq!(state.portal_memory_controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_share_one_statement_allocation_with_its_portal() {
    // Arrange
    let cassie = Arc::new(
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture"),
    );
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    let operation = session.with_new_wire_operation();
    drop(FailureAuthority::capture_for_operation(&operation));
    let mut state = SessionState::new(&cassie.runtime().limits());
    state.prepared_statements.insert(
        "source".to_owned(),
        PreparedStatement {
            id: 1,
            name: "source".into(),
            query: "SELECT 1".into(),
            parsed: None,
            sql_fingerprint: 0,
            parameter_count: 0,
            parameter_types: Vec::new().into(),
            described: false,
            memory: None,
        },
    );
    let named_query = state.prepared_statements["source"].query.as_ptr();
    let mut output = Vec::new();

    // Act
    runtime()
        .block_on(handle_bind(
            Arc::clone(&cassie),
            cassie.runtime(),
            &mut output,
            &mut state,
            &operation,
            BindRequest {
                portal: "p".to_owned(),
                statement: "source".to_owned(),
                parameter_formats: Vec::new(),
                parameters: Vec::new(),
                result_formats: Vec::new(),
                trace_parent: None,
                input_memory: None,
            },
        ))
        .expect("Bind");
    let retained = state.portal_statements["p"].query.as_ptr();
    state.prepared_statements.remove("source");

    // Assert
    assert_eq!(
        retained, named_query,
        "the portal must share, not copy, the statement"
    );
    assert_eq!(&*state.portal_statements["p"].query, "SELECT 1");
}

#[test]
fn should_keep_decoded_bind_names_with_portals_until_released_or_replaced() {
    // Arrange
    const SHARED_BYTES: usize = 64 * 1024;
    let mut config = CassieRuntimeConfig::default();
    config.limits.shared_query_memory_budget_bytes = std::num::NonZeroUsize::new(SHARED_BYTES);
    let cassie = Arc::new(Cassie::new_in_memory_with_config(config).expect("memory fixture"));
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    let operation = session.with_new_wire_operation();
    drop(FailureAuthority::capture_for_operation(&operation));
    let mut state = SessionState::for_runtime(cassie.runtime());
    let runtime = runtime();
    let wide = "s".repeat(128);
    for statement in ["short", &wide] {
        state.prepared_statements.insert(
            statement.to_owned(),
            PreparedStatement {
                id: 1,
                name: statement.into(),
                query: "".into(),
                parsed: None,
                sql_fingerprint: 0,
                parameter_count: 0,
                parameter_types: Vec::new().into(),
                described: false,
                memory: None,
            },
        );
    }

    let controls = state.portal_memory_controls.clone();
    let run = |state: &mut SessionState, name: &str, statement: &str, formats: Vec<i16>| {
        let bytes = name.len() + statement.len() + formats.len() * std::mem::size_of::<i16>();
        let request = BindRequest {
            portal: name.to_owned(),
            statement: statement.to_owned(),
            parameter_formats: Vec::new(),
            parameters: Vec::new(),
            result_formats: formats,
            trace_parent: None,
            input_memory: Some(controls.reserve_query_memory(bytes).expect("decoded input")),
        };
        runtime.block_on(handle_bind(
            Arc::clone(&cassie),
            cassie.runtime(),
            &mut Vec::new(),
            state,
            &operation,
            request,
        ))
    };
    let assert_live = |expected| {
        assert_eq!(controls.current_query_memory_bytes(), expected);
        assert_eq!(
            cassie
                .runtime()
                .snapshot()
                .query
                .shared_current_accounted_memory_bytes,
            u64::try_from(expected).expect("small fixture"),
        );
    };

    // Act
    let named = "p".repeat(192);
    run(&mut state, &named, &wide, Vec::new()).expect("named Bind");
    let named_live = controls.current_query_memory_bytes();
    // Assert
    // The portal and its two name-index keys all own their name strings.
    assert!(named_live >= named.len() * 3 + wide.len());
    assert_live(named_live);
    drop(state.remove_portal(&named));
    assert_live(0);

    run(&mut state, "", &wide, Vec::new()).expect("unnamed Bind");
    let wide_live = controls.current_query_memory_bytes();
    assert_live(wide_live);
    let rejected = run(&mut state, "", "short", vec![2]).expect_err("invalid format");
    assert_eq!(rejected.pg_error.code, "08P01");
    assert_eq!(state.portals[""].statement_name, wide);
    assert_live(wide_live);

    let pressure = controls
        .reserve_query_memory(SHARED_BYTES - wide_live - "short".len())
        .expect("only the decoded statement name fits");
    let rejected = run(&mut state, "", "short", Vec::new()).expect_err("replacement admission");
    assert_eq!(rejected.pg_error.code, "54000");
    assert_eq!(state.portals[""].statement_name, wide);
    drop(pressure);
    assert_live(wide_live);

    run(&mut state, "", "short", Vec::new()).expect("replace unnamed Bind");
    assert_eq!(state.portals[""].statement_name, "short");
    assert_live(wide_live - wide.len() + "short".len());
    drop(state.remove_portal(""));
    assert_live(0);
}

#[test]
fn should_admit_both_empty_portal_directories_before_publishing_bind() {
    // Arrange
    use crate::executor::retained_memory::hash_table_bytes;

    const BUDGET: usize = 16 * 1024;
    let mut config = CassieRuntimeConfig::default();
    config.limits.query_memory_budget_bytes = BUDGET;
    config.limits.shared_query_memory_budget_bytes = std::num::NonZeroUsize::new(BUDGET);
    let cassie = Arc::new(Cassie::new_in_memory_with_config(config).expect("memory fixture"));
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    let operation = session.with_new_wire_operation();
    drop(FailureAuthority::capture_for_operation(&operation));
    let mut state = SessionState::for_runtime(cassie.runtime());
    state.prepared_statements.insert(
        String::new(),
        PreparedStatement {
            id: 1,
            name: "".into(),
            query: "".into(),
            parsed: None,
            sql_fingerprint: 0,
            parameter_count: 0,
            parameter_types: Vec::new().into(),
            described: false,
            memory: None,
        },
    );
    let required = hash_table_bytes::<(String, Portal)>(1).expect("portal directory")
        + hash_table_bytes::<(String, PreparedStatement)>(1).expect("statement directory");
    let controls = state.portal_memory_controls.clone();
    let pressure = controls
        .reserve_query_memory(BUDGET - required + 1)
        .expect("one byte short");
    let request = || BindRequest {
        portal: String::new(),
        statement: String::new(),
        parameter_formats: Vec::new(),
        parameters: Vec::new(),
        result_formats: Vec::new(),
        trace_parent: None,
        input_memory: None,
    };
    let runtime = runtime();
    let mut output = Vec::new();

    // Act
    let refused = runtime.block_on(handle_bind(
        Arc::clone(&cassie),
        cassie.runtime(),
        &mut output,
        &mut state,
        &operation,
        request(),
    ));

    // Assert
    assert_eq!(
        refused.expect_err("directory admission").pg_error.code,
        "54000"
    );
    assert_eq!(output, [0_u8; 0]);
    assert_eq!(state.portals.capacity(), 0);
    assert_eq!(state.portal_statements.capacity(), 0);
    assert_eq!(controls.current_query_memory_bytes(), pressure.bytes());
    drop(pressure);

    runtime
        .block_on(handle_bind(
            Arc::clone(&cassie),
            cassie.runtime(),
            &mut output,
            &mut state,
            &operation,
            request(),
        ))
        .expect("Bind with directory headroom");
    assert_eq!(output, [b'2', 0, 0, 0, 4]);
    assert!(controls.current_query_memory_bytes() >= required);
    drop(state.remove_portal(""));
    assert_eq!(state.portals.capacity(), 0);
    assert_eq!(state.portal_statements.capacity(), 0);
    assert_eq!(controls.current_query_memory_bytes(), 0);
    assert_eq!(
        cassie
            .runtime()
            .snapshot()
            .query
            .shared_current_accounted_memory_bytes,
        0
    );
}
