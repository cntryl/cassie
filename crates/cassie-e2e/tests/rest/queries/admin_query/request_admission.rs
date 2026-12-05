use super::{login_cookie, spawn_rest_server, stop_rest_server};
use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie::runtime::RuntimeState;
use reqwest::{Client, StatusCode};
use std::num::NonZeroUsize;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const GUARD: Duration = Duration::from_secs(5);
const BUDGET: usize = 16 * 1024;

#[test]
fn should_release_a_fragmented_rest_request_on_disconnect_and_readmit_json_decode() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let mut config =
            crate::support_sql::with_test_root_password(CassieRuntimeConfig::default());
        config.limits.query_memory_budget_bytes = BUDGET;
        config.limits.shared_query_memory_budget_bytes = NonZeroUsize::new(BUDGET);
        let cassie = Cassie::new_in_memory_with_config(config).expect("memory fixture");
        cassie.startup().expect("startup");
        let (base_url, shutdown, server) = spawn_rest_server(cassie.clone()).await;
        let client = Client::new();
        let cookie = login_cookie(&client, &base_url).await;
        let sql = format!("{}SELECT 42 AS answer", " ".repeat(1800));
        let body = serde_json::json!({"database": "postgres", "sql": sql});
        let url = format!("{base_url}/api/v1/admin/query/validate");
        let initial = validate(&client, &url, &cookie, &body).await;
        wait_for_bytes(cassie.runtime(), 0).await;
        let mut holder = open_partial_request(&base_url, &cookie).await;
        write_chunk(&mut holder, &[b' '; 4096]).await;
        wait_for_bytes(cassie.runtime(), 4096).await;
        write_chunk(&mut holder, b" ").await;
        wait_for_bytes(cassie.runtime(), 8192).await;

        // Act
        let denied = validate(&client, &url, &cookie, &body).await;
        wait_for_bytes(cassie.runtime(), 8192).await;
        drop(holder);
        wait_for_bytes(cassie.runtime(), 0).await;
        let retried = validate(&client, &url, &cookie, &body).await;
        wait_for_bytes(cassie.runtime(), 0).await;

        // Assert
        assert_eq!(initial.0, StatusCode::OK);
        assert_eq!(initial.1["valid"], true);
        assert_eq!(initial.1["columns"][0]["name"], "answer");
        assert_eq!(denied.0, StatusCode::BAD_REQUEST);
        assert!(
            denied.1["error"]
                .as_str()
                .expect("memory error")
                .contains("query memory budget exceeded")
        );
        assert_eq!(retried, initial);
        stop_rest_server(shutdown, server).await;
    });
}

async fn validate(
    client: &Client,
    url: &str,
    cookie: &str,
    body: &serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let response = client
        .post(url)
        .header("cookie", cookie)
        .json(body)
        .send()
        .await
        .expect("validation response");
    (
        response.status(),
        response.json().await.expect("JSON response"),
    )
}

async fn open_partial_request(base_url: &str, cookie: &str) -> TcpStream {
    const CONTINUE: &[u8] = b"HTTP/1.1 100 Continue\r\n\r\n";
    let host = base_url.strip_prefix("http://").expect("loopback HTTP");
    let mut stream = TcpStream::connect(host).await.expect("connect");
    stream
        .write_all(
            format!(
                "POST /api/v1/admin/query/validate HTTP/1.1\r\nHost: {host}\r\nCookie: {cookie}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nExpect: 100-continue\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .expect("partial request headers");
    let mut reply = [0; CONTINUE.len()];
    tokio::time::timeout(GUARD, stream.read_exact(&mut reply))
        .await
        .expect("authenticated header acknowledgement")
        .expect("read acknowledgement");
    assert_eq!(reply, CONTINUE);
    stream
}

async fn write_chunk(stream: &mut TcpStream, bytes: &[u8]) {
    stream
        .write_all(format!("{:x}\r\n", bytes.len()).as_bytes())
        .await
        .expect("chunk header");
    stream.write_all(bytes).await.expect("chunk bytes");
    stream.write_all(b"\r\n").await.expect("chunk end");
}

async fn wait_for_bytes(runtime: &RuntimeState, bytes: u64) {
    tokio::time::timeout(GUARD, async {
        while runtime
            .snapshot()
            .query
            .shared_current_accounted_memory_bytes
            != bytes
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("REST request reached the intended ownership boundary");
}
