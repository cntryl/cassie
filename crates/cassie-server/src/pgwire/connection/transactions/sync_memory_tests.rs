use std::num::NonZeroUsize;

use super::{finish_query, Arc, Cassie, Instant, SessionState};
use crate::config::CassieRuntimeConfig;

#[test]
fn should_charge_implicit_sync_publication_to_shared_query_memory() {
    // Arrange
    const BUDGET: usize = 256 * 1024;
    let mut config = CassieRuntimeConfig::default();
    config.limits.query_memory_budget_bytes = BUDGET;
    config.limits.shared_query_memory_budget_bytes = NonZeroUsize::new(BUDGET);
    let cassie = Arc::new(Cassie::new_in_memory_with_config(config).expect("memory Cassie"));
    cassie.startup().expect("startup");
    let session = cassie.create_session("root", None);
    cassie
        .execute_sql(
            &session,
            "CREATE TABLE sync_test_rows (id INT, alternate INT)",
            vec![],
        )
        .expect("table fixture");
    let stage_index = |sql| {
        session
            .begin_implicit_transaction_for_operation(None)
            .expect("implicit transaction");
        cassie
            .execute_sql(&session, sql, vec![])
            .expect("stage index");
        assert!(session.is_implicit_transaction());
    };
    stage_index("CREATE INDEX denied_idx ON sync_test_rows (id)");
    assert!(cassie
        .midge
        .get_index("sync_test_rows", "denied_idx")
        .expect("durable index lookup")
        .is_none());
    let runtime = cassie.runtime();
    let mut state = SessionState::for_runtime(runtime);
    state.backend_registration = Some(runtime.register_pgwire_backend());
    let shared_used = usize::try_from(
        runtime
            .snapshot()
            .query
            .shared_current_accounted_memory_bytes,
    )
    .expect("accounted bytes");
    let occupied = runtime
        .query_controls(Instant::now())
        .reserve_query_memory(BUDGET - shared_used)
        .expect("fill remaining shared memory to its exact limit");
    assert_eq!(
        runtime
            .snapshot()
            .query
            .shared_current_accounted_memory_bytes,
        BUDGET as u64
    );

    // Act
    let (denied, allowed) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(async {
            let mut denied_frames = Vec::new();
            finish_query(
                Arc::clone(&cassie),
                runtime,
                &mut denied_frames,
                &mut state,
                &session,
                None,
            )
            .await
            .expect("denied Sync reply");

            drop(occupied);
            stage_index("CREATE INDEX allowed_idx ON sync_test_rows (alternate)");
            let mut allowed_frames = Vec::new();
            finish_query(
                Arc::clone(&cassie),
                runtime,
                &mut allowed_frames,
                &mut state,
                &session,
                None,
            )
            .await
            .expect("successful Sync reply");
            (denied_frames, allowed_frames)
        });

    // Assert
    assert!(denied.windows(7).any(|field| field == b"C54000\0"));
    assert!(denied.ends_with(b"Z\0\0\0\x05I"));
    assert_ne!(allowed.first(), Some(&b'E'));
    assert!(allowed.ends_with(b"Z\0\0\0\x05I"));
    assert!(cassie
        .midge
        .get_index("sync_test_rows", "denied_idx")
        .expect("durable index lookup")
        .is_none());
    assert!(cassie
        .midge
        .get_index("sync_test_rows", "allowed_idx")
        .expect("durable index lookup")
        .is_some());
}
