//! Owner-filtered portal retirement and explicit preparation adoption.

use super::*;
use crate::app::{Cassie, FailureAuthority};
use crate::config::CassieRuntimeConfig;
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::CassieError;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Instant;

fn fixture() -> (Arc<Cassie>, CassieSession, SessionState) {
    let cassie = Arc::new(
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture"),
    );
    cassie.startup().expect("startup");
    let session = cassie.create_session("tester", None);
    let state = SessionState::new(&cassie.runtime().limits());
    (cassie, session, state)
}

fn portal(name: &str) -> Portal {
    Portal {
        name: name.to_owned(),
        statement_name: "source".to_owned(),
        prepared_id: 1,
        params: Vec::new(),
        parameter_memory: Vec::new(),
        result_formats: Vec::new(),
        described: false,
        suspended: None,
        completed_command: None,
    }
}

#[test]
fn should_replace_unnamed_portal_without_growing_full_registries() {
    // Arrange
    let (cassie, session, mut state) = fixture();
    let identity = FailureAuthority::capture(&session)
        .identity()
        .expect("bind owner");
    let bind = |state: &mut SessionState, name: &str, id: u64| {
        let mut item = portal(name);
        item.prepared_id = id;
        state.publish_bound_portal(
            item,
            identity,
            Some(PortalBinding {
                read_view: None,
                statement: PreparedStatement {
                    id,
                    name: "source".into(),
                    query: "".into(),
                    parsed: None,
                    parameter_count: 0,
                    parameter_types: Vec::new().into(),
                    sql_fingerprint: 0,
                    described: false,
                    memory: None,
                },
                trace_parent: None,
            }),
            cassie.runtime(),
            8,
        )
    };
    bind(&mut state, "", 1).expect("unnamed seed");
    let capacity = state.portals.capacity();
    for index in 1..capacity {
        bind(&mut state, &index.to_string(), 1).expect("fill the initial directory");
    }
    assert_eq!(state.portals.len(), capacity);
    assert_eq!(
        state.portal_statements.len(),
        state.portal_statements.capacity()
    );
    let prior_bytes = state.portal_memory_controls.current_query_memory_bytes();
    let pressure = state
        .portal_memory_controls
        .reserve_query_memory(cassie.runtime().limits().query_memory_budget_bytes - prior_bytes)
        .expect("no headroom for directory growth");

    // Act
    bind(&mut state, "", 2).expect("replace without any directory growth");
    drop(pressure);

    // Assert
    assert_eq!(state.portals[""].prepared_id, 2);
    assert_eq!(state.portal_statements[""].id, 2);
    assert_eq!(state.portals.len(), capacity);
    assert_eq!(state.portals.capacity(), capacity);
    assert_eq!(state.portal_statements.capacity(), capacity);
    assert_eq!(
        state.portal_memory_controls.current_query_memory_bytes(),
        prior_bytes
    );
}

#[test]
fn should_share_one_runtime_budget_across_requests_with_retained_portals() {
    // Arrange
    const BUDGET: usize = 64 * 1024;
    let mut config = CassieRuntimeConfig::default();
    config.limits.query_memory_budget_bytes = BUDGET;
    config.limits.shared_query_memory_budget_bytes = NonZeroUsize::new(BUDGET);
    let cassie = Cassie::new_in_memory_with_config(config.clone()).expect("memory fixture");
    let other = Cassie::new_in_memory_with_config(config).expect("independent runtime");
    let session = cassie.create_session("tester", None);
    let mut state = SessionState::for_runtime(cassie.runtime());
    let identity = FailureAuthority::capture(&session)
        .identity()
        .expect("bind owner");
    state
        .publish_bound_portal(portal("retained"), identity, None, cassie.runtime(), 1)
        .expect("retain portal");
    let portal_bytes = state.portal_memory_controls.current_query_memory_bytes();
    assert!(portal_bytes > 0 && portal_bytes < BUDGET);
    let cancellation = QueryCancellationHandle::new();
    let owner = cassie
        .runtime()
        .query_controls_with_cancellation(Instant::now(), cancellation.clone());

    // Act
    let room = BUDGET - portal_bytes;
    let lease = owner
        .reserve_query_memory(room)
        .expect("exact shared limit");
    let overflow = owner.reserve_query_memory(1);
    cancellation.cancel();
    let interruption = owner.check_interruption();
    drop(owner);
    let blocked_query = cassie.execute_sql(&session, "SELECT 1", vec![]);
    let saturated = cassie.runtime().snapshot().query;
    let other_owner = other.runtime().query_controls(Instant::now());
    let independent = other_owner.reserve_query_memory(BUDGET);
    let removed = state.remove_portal("retained");
    let without_portal = cassie.runtime().snapshot().query;
    drop(lease);
    let released = cassie.runtime().snapshot().query;

    // Assert
    assert!(matches!(overflow, Err(CassieError::ResourceLimit(_))));
    assert!(matches!(interruption, Err(CassieError::QueryCanceled)));
    assert!(matches!(blocked_query, Err(CassieError::ResourceLimit(_))));
    assert!(independent.is_ok());
    assert!(removed.is_some());
    assert_eq!(saturated.shared_memory_budget_bytes, Some(BUDGET as u64));
    assert_eq!(
        saturated.shared_current_accounted_memory_bytes,
        BUDGET as u64
    );
    assert_eq!(
        without_portal.shared_current_accounted_memory_bytes,
        room as u64
    );
    assert_eq!(released.shared_current_accounted_memory_bytes, 0);
    assert_eq!(released.shared_peak_accounted_memory_bytes, BUDGET as u64);
}

#[test]
fn should_keep_per_owner_limits_when_shared_accounting_is_unset() {
    // Arrange
    const BUDGET: usize = 64 * 1024;
    let mut config = CassieRuntimeConfig::default();
    config.limits.query_memory_budget_bytes = BUDGET;
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
    let session = cassie.create_session("tester", None);
    let mut state = SessionState::for_runtime(cassie.runtime());
    let identity = FailureAuthority::capture(&session)
        .identity()
        .expect("bind owner");
    state
        .publish_bound_portal(portal("retained"), identity, None, cassie.runtime(), 1)
        .expect("retain portal");
    let owner = cassie.runtime().query_controls(Instant::now());

    // Act
    let at_local_limit = owner.reserve_query_memory(BUDGET);
    let over_local_limit = owner.reserve_query_memory(1);
    let metrics = cassie.runtime().snapshot().query;

    // Assert
    assert!(state.portal_memory_controls.current_query_memory_bytes() > 0);
    assert!(at_local_limit.is_ok());
    assert!(matches!(
        over_local_limit,
        Err(CassieError::ResourceLimit(_))
    ));
    assert_eq!(metrics.shared_memory_budget_bytes, None);
    assert_eq!(metrics.shared_current_accounted_memory_bytes, 0);
    assert_eq!(metrics.shared_peak_accounted_memory_bytes, 0);
}

#[test]
fn should_retire_old_portals_without_clearing_the_replacement_transaction() {
    // Arrange
    let (cassie, session, mut state) = fixture();
    cassie
        .execute_sql(&session, "BEGIN", Vec::new())
        .expect("begin A");
    let old = FailureAuthority::capture(&session)
        .identity()
        .expect("owner A");
    state
        .publish_bound_portal(portal("old"), old, None, cassie.runtime(), 2)
        .expect("portal A");
    cassie
        .execute_sql(&session, "ROLLBACK", Vec::new())
        .expect("rollback A");
    cassie
        .execute_sql(&session, "BEGIN", Vec::new())
        .expect("begin B");
    let current = FailureAuthority::capture(&session)
        .identity()
        .expect("owner B");
    state
        .publish_bound_portal(portal("current"), current, None, cassie.runtime(), 2)
        .expect("portal B");
    // Act
    state.clear_portals_owned_by(old, cassie.runtime());
    // Assert
    assert!(!state.portals.contains_key("old"));
    assert!(state.portals.contains_key("current"));
    assert_eq!(state.portal_owner_identity("current"), Some(current));
    state.remove_portal("current");
    assert_eq!(state.portal_memory_controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_retain_idle_bound_portals_only_for_their_own_implicit_start() {
    // Arrange
    let (cassie, session, mut state) = fixture();
    let operation = session.with_new_wire_operation();
    let authority = FailureAuthority::capture_for_operation(&operation);
    let before = authority.identity().expect("preparation owner");
    state
        .publish_bound_portal(portal("bound"), before, None, cassie.runtime(), 1)
        .expect("idle portal");
    operation
        .begin_implicit_transaction_for_operation(Some(&authority))
        .expect("own implicit start");
    let after = authority.identity().expect("implicit owner");
    // Act
    state.adopt_operation_portals(&authority);
    state.reconcile_portals(after, cassie.runtime());
    // Assert
    assert!(state.portals.contains_key("bound"));
    assert!(state.portal_owners.belongs_to("bound", after));
    session.rollback_transaction();
    session
        .begin_implicit_transaction_for_operation(None)
        .expect("unrelated implicit start");
    let replacement = FailureAuthority::capture(&session)
        .identity()
        .expect("replacement owner");
    state.reconcile_portals(replacement, cassie.runtime());
    assert!(state.portals.is_empty());
    assert_eq!(state.portal_memory_controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_release_portal_owner_metadata_when_a_prepared_statement_closes() {
    // Arrange
    let (cassie, session, mut state) = fixture();
    let owner = FailureAuthority::capture(&session)
        .identity()
        .expect("preparation owner");
    state
        .publish_bound_portal(portal("p"), owner, None, cassie.runtime(), 1)
        .expect("portal");
    // Act
    let removed = state.remove_portals_for_prepared_id(1);
    // Assert
    assert_eq!(removed, 1);
    assert!(state.portals.is_empty());
    assert!(!state.portal_owners.belongs_to("p", owner));
    assert_eq!(state.portal_memory_controls.current_query_memory_bytes(), 0);
}
