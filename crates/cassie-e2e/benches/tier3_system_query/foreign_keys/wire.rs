//! #1872. One checked request on a fresh pgwire connection, separate from
//! paired external timings. Gate and native times are part of worker service.

use std::sync::Arc;
use std::time::Instant;

use cassie::config::CassieRuntimeConfig;
use cassie_test_support::support_sql::with_test_root_password;
use serde_json::json;
use tokio::net::TcpListener;
use tokio_postgres::SimpleQueryMessage;

use super::{Fixture, Write};
use crate::workloads::pgwire_listener::PgwireListener;

pub(super) async fn profile(users: usize) {
    let config = with_test_root_password(CassieRuntimeConfig::default());
    let db = Fixture::with_config(users, false, config.clone());
    let work = db.preflight(Write::Insert);
    db.reset();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind pgwire");
    let cassie = Arc::new(db.cassie.clone());
    let (mut server, client, driver) = PgwireListener::start(listener, cassie, &config)
        .await
        .expect("start pgwire");
    let runtime = db.cassie.runtime();
    let before = runtime.pgwire_worker_observations();
    let start = Instant::now();
    let result = client
        .simple_query(&db.insert)
        .await
        .expect("membership INSERT");
    let elapsed = start.elapsed();
    let after = runtime.pgwire_worker_observations();
    assert!(matches!(
        result.as_slice(),
        [SimpleQueryMessage::CommandComplete(250)]
    ));
    for operation in [
        "pgwire_copy_parse",
        "pgwire_simple_query",
        "pgwire_implicit_commit",
    ] {
        assert!(
            !before.contains_key(operation),
            "unexpected startup work for {operation}"
        );
        assert_eq!(after[operation].workers, 1);
        assert_eq!(after[operation].workers_without_observation, 0);
    }
    drop(client);
    driver.await.expect("client shutdown");
    server.shutdown().await.expect("server shutdown");
    db.check();
    println!(
        "foreign_key_wire_profile={}",
        json!({
            "users": users, "storage": "memory", "client_elapsed_ns": elapsed.as_nanos(),
            "preflight_parent_probes": work[0], "preflight_parent_scans": work[1],
            "preflight_decoded_rows": work[2], "preflight_retained_bytes": work[3],
            "workers": after,
        })
    );
}
