//! Physical ownership and retirement of the two-key local reader.

use super::super::{Pause, WorkerBoundary};
use super::{
    assert_complete, assert_suspended, refuse_next_local_sort_workspace, run_test, send_execute,
    Cassie, Client, Server, PORTAL, ROWS, STATEMENT,
};
use std::fs;
use std::path::{Path, PathBuf};

const QUERY: &str = "SELECT account, message FROM event_sort ORDER BY message, account";

async fn bind_pair(client: &mut Client) {
    client.simple(b"BEGIN\0").await;
    assert_complete(&client.through_ready().await, b"BEGIN\0");
    let mut parse = STATEMENT.to_vec();
    parse.extend_from_slice(QUERY.as_bytes());
    parse.extend_from_slice(&[0; 3]);
    client.send(b'P', &parse).await;
    let mut bind = PORTAL.to_vec();
    bind.extend_from_slice(STATEMENT);
    bind.extend_from_slice(&[0; 6]);
    client.send(b'B', &bind).await;
    client.send(b'S', &[]).await;
    let reply = client.through_ready().await;
    assert_eq!(
        reply.iter().map(|frame| frame.0).collect::<Vec<_>>(),
        *b"12Z"
    );
}

pub(super) fn owner_run_bytes(directory: &Path) -> u64 {
    fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "run"))
        .map(|path| path.metadata().unwrap().len())
        .sum()
}

fn live_owner(server: &Server) -> PathBuf {
    let root = server.directory.0.join("txn/ordered-scratch");
    let mut owners = fs::read_dir(root).unwrap();
    let owner = owners.next().unwrap().unwrap().path();
    assert!(owners.next().is_none());
    let bytes = owner_run_bytes(&owner);
    let limits = server.cassie.runtime().limits().pgwire_sort_spill.unwrap();
    assert!((1..=limits.disk_bytes.get()).contains(&bytes));
    assert!(server
        .cassie
        .runtime()
        .try_acquire_pgwire_sort_spill()
        .is_err());
    owner
}

fn persisted_rows(cassie: &Cassie) -> Vec<Vec<crate::types::Value>> {
    let session = cassie.create_session("root", None);
    cassie
        .execute_sql(&session, QUERY, vec![])
        .unwrap()
        .rows()
        .to_vec()
}

/// Refs #1674.
#[test]
fn should_retire_two_key_runs_given_a_suspended_portal_when_closing_or_disconnecting() {
    run_test(async {
        for close in [true, false] {
            // Arrange
            let mut config = Server::config(None);
            config.limits.pgwire_max_connections = 1;
            let server = Server::bind_with(config.clone(), |directory, config| {
                Cassie::new_local_with_data_dir_and_config(directory, config)
            })
            .await;
            let expected = persisted_rows(&server.cassie);
            assert_eq!(expected.len(), ROWS);
            let mut client = server.connect().await;
            bind_pair(&mut client).await;
            let pressure = refuse_next_local_sort_workspace(&server.cassie);
            let mut worker = Pause::install(
                &server.cassie,
                "pgwire_extended_query",
                WorkerBoundary::Before,
            );
            send_execute(&mut client, 1).await;
            let slots = worker.wait().await.unwrap().upgrade().unwrap();
            worker.release();
            let first = client.through_ready().await;
            drop(pressure);
            assert_suspended(&first, 1);
            let owner = live_owner(&server);

            // Act
            if close {
                client.send(b'C', b"Psorted\0").await;
                client.send(b'S', &[]).await;
                let closed = client.through_ready().await;
                assert_eq!(closed, [(b'3', vec![]), (b'Z', b"T".to_vec())]);
                assert!(!owner.exists());
            }
            drop(client);
            let permit = slots.acquire().await.unwrap();

            // Assert
            assert!(!owner.exists());
            assert_eq!(server.run_count(), 0);
            assert!(server
                .cassie
                .runtime()
                .try_acquire_pgwire_sort_spill()
                .unwrap()
                .is_some());
            drop(permit);
            drop(worker);

            let Server {
                shutdown,
                task,
                cassie,
                directory,
                ..
            } = server;
            shutdown.request();
            task.await.unwrap().unwrap();
            cassie.shutdown();
            drop(cassie);
            let reopened =
                Cassie::new_local_with_data_dir_and_config(&directory.0, config).unwrap();
            reopened.startup().unwrap();
            assert_eq!(persisted_rows(&reopened), expected);
            assert!(!owner.exists());
            reopened.shutdown();
        }
    });
}
