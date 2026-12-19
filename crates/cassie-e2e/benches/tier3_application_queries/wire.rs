//! The application statements over a loopback pgwire connection.
//!
//! The server and client share the benchmark process, so a sample covers
//! what an application pays beyond the embedded call: protocol framing,
//! the server's statement handling and row encoding, and the client read.
//! The listener is bound before the server starts; no startup sleep.

use std::sync::Arc;
use std::time::Instant;

use cassie_runtime::CassieError;
use tokio::net::TcpListener;
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;
use tokio_postgres::{Client, SimpleQueryMessage};

use super::fixture::{Database, Query};
use super::pgwire_listener::PgwireListener;

pub(super) struct Wire {
    runtime: Runtime,
    client: Option<Client>,
    server: PgwireListener,
    connection: Option<JoinHandle<()>>,
}

impl Wire {
    pub(super) fn start(db: &Database) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("pgwire benchmark runtime");
        let search_path = format!("SET search_path TO {}", db.schema());
        let (server, client, connection, ()) = runtime.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind loopback pgwire listener");
            PgwireListener::start_with_setup(
                listener,
                Arc::new(db.cassie.clone()),
                db.config(),
                async |client: &Client, _port| {
                    client
                        .batch_execute(&search_path)
                        .await
                        .map_err(|error| CassieError::Execution(error.to_string()))
                },
            )
            .await
            .unwrap_or_else(|error| panic!("start pgwire server: {error}"))
        });
        Self {
            runtime,
            client: Some(client),
            server,
            connection: Some(connection),
        }
    }

    /// Runs one simple-protocol statement and checks every returned row;
    /// only the round trip is timed.
    pub(super) fn request(&self, query: &Query) -> u128 {
        let client = self.client.as_ref().expect("open pgwire client");
        let started = Instant::now();
        let messages = self
            .runtime
            .block_on(client.simple_query(&query.sql))
            .unwrap_or_else(|error| panic!("{} over pgwire: {error}", query.name));
        let elapsed = started.elapsed().as_nanos();
        let rows = messages
            .iter()
            .filter_map(|message| match message {
                SimpleQueryMessage::Row(row) => Some(
                    (0..row.len())
                        .map(|column| row.get(column).map(str::to_owned))
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            })
            .collect::<Vec<_>>();
        query
            .verify_text(&rows)
            .unwrap_or_else(|error| panic!("{error}"));
        elapsed
    }

    /// One unchecked round trip, for the profiled loop. The answer was
    /// already checked by `request`; checking it here would charge the
    /// harness's text comparison to the query.
    pub(super) fn round_trip(&self, query: &Query) {
        let client = self.client.as_ref().expect("open pgwire client");
        let messages = self
            .runtime
            .block_on(client.simple_query(&query.sql))
            .unwrap_or_else(|error| panic!("{} over pgwire: {error}", query.name));
        drop(std::hint::black_box(messages));
    }
}

impl Drop for Wire {
    fn drop(&mut self) {
        drop(self.client.take());
        if let Some(connection) = self.connection.take() {
            connection.abort();
            let _ = self.runtime.block_on(connection);
        }
        let _ = self.runtime.block_on(self.server.shutdown());
    }
}
