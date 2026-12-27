use std::sync::Arc;
use std::time::Instant;

use cassie_runtime::controls::{QueryCancellationHandle, QueryExecutionControls};
use cassie_runtime::CassieError;

use crate::app::Cassie;
use crate::config::CassieRuntimeConfig;
use crate::executor::resolve_transaction_conflict_intents;

const UPSERTS: usize = 200;
/// The copies that can hold an entry: one for each version that was made while
/// the entry's part of the list was filling up.
const MAX_COPIES: usize = 64;

#[test]
fn should_not_copy_every_earlier_intent_for_each_upsert() {
    for is_same_row in [true, false] {
        // Arrange
        let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default())
            .expect("memory fixture");
        cassie.startup().expect("startup");
        let session = cassie.create_session("tester", None);
        for sql in ["CREATE TABLE counted (id INT PRIMARY KEY, n INT)", "BEGIN"] {
            cassie.execute_sql(&session, sql, vec![]).expect(sql);
        }

        // Act
        let mut versions = Vec::with_capacity(UPSERTS);
        for upsert in 0..UPSERTS {
            let id = if is_same_row { 0 } else { upsert };
            let sql = format!(
                "INSERT INTO counted VALUES ({id}, 1) \
                 ON CONFLICT (id) DO UPDATE SET n = counted.n + excluded.n"
            );
            cassie.execute_sql(&session, &sql, vec![]).expect(&sql);
            versions.push(session.transaction_conflict_intents());
        }

        // Assert
        for (upsert, version) in versions.iter().enumerate() {
            assert_eq!(
                version.len(),
                upsert + 1,
                "older versions stay as they were"
            );
        }
        let latest = versions.last().expect("the last version");
        let copies = latest.iter().map(Arc::strong_count).max();
        assert!(
            copies <= Some(MAX_COPIES),
            "an intent is held by {copies:?} copies, same row: {is_same_row}"
        );
    }
}

/// Refs #2106.
#[test]
fn should_stop_resolving_lost_races_when_the_commit_is_canceled() {
    // Arrange
    let cassie =
        Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).expect("memory fixture");
    cassie.startup().expect("startup");
    let [loser, winner] = ["loser", "winner"].map(|name| cassie.create_session(name, None));
    let run = |session, sql: &str| cassie.execute_sql(session, sql, vec![]).expect(sql);
    run(&winner, "CREATE TABLE raced (id INT, n INT)");
    run(&winner, "CREATE UNIQUE INDEX raced_id ON raced (id)");
    run(&loser, "BEGIN");
    for id in 0..3 {
        run(
            &loser,
            &format!("INSERT INTO raced VALUES ({id}, 1) ON CONFLICT (id) DO UPDATE SET n = 2"),
        );
    }
    run(&winner, "INSERT INTO raced VALUES (0, 0), (1, 0), (2, 0)");
    let cancellation = QueryCancellationHandle::new();
    let controls = QueryExecutionControls::with_cancellation(
        &cassie.runtime.limits(),
        Instant::now(),
        cancellation.clone(),
    );
    cancellation.cancel();

    // Act
    let resolved = resolve_transaction_conflict_intents(
        &cassie,
        &loser,
        CassieError::Execution("the key is taken".into()),
        Some(&controls),
    );

    // Assert
    assert!(
        matches!(resolved, Err(CassieError::QueryCanceled)),
        "{resolved:?}"
    );
    assert_eq!(loser.transaction_conflict_intents().len(), 3);
}
