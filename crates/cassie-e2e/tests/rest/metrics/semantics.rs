use super::support_sql as support;
use support::*;

async fn login_cookie(client: &reqwest::Client, addr: std::net::SocketAddr) -> String {
    client
        .post(format!("http://{addr}/api/v1/auth/login"))
        .json(&serde_json::json!({
            "username": "root",
            "password": crate::support_sql::test_root_password()
        }))
        .send()
        .await
        .expect("login request")
        .headers()
        .get("set-cookie")
        .expect("session cookie")
        .to_str()
        .expect("session cookie value")
        .split(';')
        .next()
        .expect("session cookie pair")
        .to_string()
}

fn assert_rest_metrics(metrics: &serde_json::Value) {
    assert!(
        metrics["rest"]["requests_total"]
            .as_u64()
            .unwrap_or_default()
            >= 1
    );
    assert!(
        metrics["rest"]["by_method"]["GET"]
            .as_u64()
            .unwrap_or_default()
            >= 1
    );
    assert!(
        metrics["rest"]["by_route"]["/health"]
            .as_u64()
            .unwrap_or_default()
            >= 1
    );
    assert!(
        metrics["rest"]["by_route"]["/liveness"]
            .as_u64()
            .unwrap_or_default()
            >= 1
    );
    assert!(
        metrics["rest"]["by_status_class"]["2xx"]
            .as_u64()
            .unwrap_or_default()
            >= 1
    );
    let routes = metrics["rest"]["by_route"]
        .as_object()
        .expect("route metrics");
    assert!(routes.len() <= 257);
    assert!(routes["<other>"].as_u64().unwrap_or_default() > 0);
}

#[test]
fn should_record_rest_request_metrics_for_http_routes() {
    // Arrange
    let path = data_dir("http_routes");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    runtime.block_on(async {
        let cassie = crate::support_sql::new_in_memory_cassie().unwrap();
        cassie.startup().unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind listener");
        let addr = listener.local_addr().expect("listener address");
        let server = tokio::spawn(cassie::rest::router::run_with_listener(
            listener,
            cassie.clone(),
        ));

        let client = reqwest::Client::new();

        // Act
        let health = client
            .get(format!("http://{addr}/health"))
            .send()
            .await
            .expect("health request");
        assert!(health.status().is_success());

        let liveness = client
            .get(format!("http://{addr}/liveness"))
            .send()
            .await
            .expect("liveness request");
        assert!(liveness.status().is_success());
        for index in 0..300 {
            client
                .get(format!("http://{addr}/unmatched-{index}"))
                .send()
                .await
                .expect("unmatched request");
        }

        let unauthenticated_metrics = client
            .get(format!("http://{addr}/metrics"))
            .send()
            .await
            .expect("unauthenticated metrics request");
        let cookie = login_cookie(&client, addr).await;
        let metrics = client
            .get(format!("http://{addr}/metrics"))
            .header("cookie", cookie)
            .send()
            .await
            .expect("authenticated metrics request")
            .json::<serde_json::Value>()
            .await
            .expect("metrics json");

        // Assert
        assert_eq!(
            unauthenticated_metrics.status(),
            reqwest::StatusCode::UNAUTHORIZED
        );
        assert_rest_metrics(&metrics);

        server.abort();
        let _ = server.await;
        let _ = std::fs::remove_dir_all(path);
    });
}

/// Refs #2760.
#[test]
fn should_report_populated_capacity_through_the_authenticated_capacity_route() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let cassie = support::new_in_memory_cassie().expect("memory fixture");
        cassie.startup().expect("start Cassie");
        let session = cassie.create_session("tester", None);
        cassie
            .execute_sql(
                &session,
                "CREATE TABLE capacity_rows (id INT PRIMARY KEY)",
                vec![],
            )
            .expect("create capacity table");
        cassie
            .execute_sql(&session, "INSERT INTO capacity_rows VALUES (1)", vec![])
            .expect("write capacity row");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind listener");
        let addr = listener.local_addr().expect("listener address");
        let shutdown = std::sync::Arc::new(cassie::shutdown::Shutdown::new());
        let server = tokio::spawn(cassie::rest::router::run_with_listener_and_shutdown(
            listener,
            cassie.clone(),
            shutdown.clone(),
        ));
        let client = reqwest::Client::new();
        let cookie = login_cookie(&client, addr).await;
        let expected = serde_json::json!(cassie.midge.capacity_report(None).expect("capacity"));

        // Act
        let unauthenticated = client
            .get(format!("http://{addr}/metrics/capacity"))
            .send()
            .await
            .expect("unauthenticated capacity request");
        let response: serde_json::Value = client
            .get(format!("http://{addr}/metrics/capacity"))
            .header("cookie", cookie)
            .send()
            .await
            .expect("authenticated metrics request")
            .error_for_status()
            .expect("successful metrics status")
            .json()
            .await
            .expect("metrics JSON");

        // Assert
        assert_eq!(unauthenticated.status(), reqwest::StatusCode::UNAUTHORIZED);
        assert_eq!(response, expected);
        assert_eq!(response["categories"]["row_blobs"]["entries"], 1);

        shutdown.request();
        server
            .await
            .expect("join listener")
            .expect("listener drain");
    });
}
