//! REST requests beside a document delete that waits for a row: each test shows
//! the right behavior.

use crate::support_waiting_sessions::{answered, reaches};
use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use reqwest::StatusCode;
use serde_json::{json, Value};

/// Refs #2121. The server has one REST worker.
#[test]
fn should_answer_another_rest_request_while_a_document_delete_waits() {
    // Arrange
    let mut config = crate::support_sql::with_test_root_password(CassieRuntimeConfig::default());
    config.limits.rest_max_blocking_workers = 1;
    let cassie = Cassie::new_in_memory_with_config(config).expect("in-memory server");
    cassie.startup().expect("server startup");
    let owner = cassie.create_session("root", None);
    let execute = |sql: &str| {
        cassie.execute_sql(&owner, sql, vec![]).expect(sql);
    };
    execute("CREATE TABLE notes (title TEXT)");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("REST runtime");

    runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind listener");
        let address = listener.local_addr().expect("listener address");
        tokio::spawn(cassie::rest::router::run_with_listener_and_shutdown(
            listener,
            cassie.clone(),
            std::sync::Arc::new(cassie::shutdown::Shutdown::new()),
        ));
        let client = reqwest::Client::new();
        let login = client
            .post(format!("http://{address}/api/v1/auth/login"))
            .json(&json!({
                "username": "root",
                "password": crate::support_sql::test_root_password(),
            }))
            .send()
            .await
            .expect("login");
        let cookie = login.headers()["set-cookie"].to_str().expect("cookie");
        let cookie = cookie.split(';').next().expect("session cookie").to_owned();
        let documents = format!("http://{address}/api/v1/collections/notes/documents");
        let created: Value = client
            .post(&documents)
            .header("cookie", &cookie)
            .json(&json!({"title": "kept"}))
            .send()
            .await
            .expect("create")
            .json()
            .await
            .expect("created id");
        let document = format!("{documents}/{}", created["id"].as_str().expect("id"));
        execute("BEGIN");
        execute("UPDATE notes SET title = 'held'");
        let delete = client.delete(&document).header("cookie", &cookie).send();
        let delete = tokio::spawn(delete);
        let waits =
            reaches(|| cassie.metrics()["transactions"]["unique_waiters"].as_u64() == Some(1));
        assert!(waits.await, "the delete must wait for the row");

        // Act
        let read = answered(
            "another REST request",
            client.get(&document).header("cookie", &cookie).send(),
        )
        .await
        .expect("read");

        // Assert
        let status = read.status();
        execute("COMMIT");
        let deleted = answered("the delete", delete).await;
        assert_eq!(status, StatusCode::OK);
        let deleted = deleted.expect("delete task").expect("delete response");
        assert_eq!(deleted.status(), StatusCode::OK);
    });
}
