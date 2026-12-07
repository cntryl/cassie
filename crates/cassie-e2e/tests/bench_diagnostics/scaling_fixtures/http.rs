use std::path::PathBuf;
use std::time::Duration;

use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie_test_support::support_sql::with_test_root_password;
use cassie_test_support::support_temp_dirs::IsolatedDataDir;
use serde_json::json;

use super::workloads::{http_transport_for_listener, http_transport_query, BenchContext};

fn admitted_connections(cassie: &Cassie) -> u64 {
    cassie
        .runtime()
        .snapshot()
        .rest
        .admission_events_total
        .get("connection_admitted")
        .copied()
        .unwrap_or_default()
}

#[test]
fn should_reopen_the_https_pool_at_each_transport_phase_boundary() {
    // Arrange
    let directory = IsolatedDataDir::new("tier5-https-phase-tls");
    std::fs::create_dir(directory.path()).expect("create the HTTPS identity directory");
    let certificate = directory.path().join("cert.pem");
    let key = directory.path().join("key.pem");
    let identity = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()])
        .expect("generate the benchmark-style self-signed TLS identity");
    std::fs::write(&certificate, identity.cert.pem()).expect("write test certificate");
    std::fs::write(&key, identity.signing_key.serialize_pem()).expect("write test key");
    let config = with_test_root_password(CassieRuntimeConfig {
        rest_tls_cert_file: Some(certificate.to_string_lossy().into_owned()),
        rest_tls_key_file: Some(key.to_string_lossy().into_owned()),
        ..CassieRuntimeConfig::default()
    });
    let cassie = Cassie::new_in_memory_with_config(config.clone()).expect("create memory fixture");
    let context = BenchContext::start(cassie, PathBuf::new()).expect("start benchmark fixture");
    context
        .cassie
        .execute_sql(
            &context.session,
            "CREATE TABLE bench_documents (id TEXT, title TEXT)",
            vec![],
        )
        .expect("create the measured query's relation");
    for index in 1..=20 {
        let id = format!("doc-{index}");
        context
            .cassie
            .midge
            .put_document(
                "bench_documents",
                Some(id.clone()),
                json!({"id": id, "title": format!("title-{index}")}),
            )
            .expect("seed a measured query row");
    }

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime");
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(10), async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut http = http_transport_for_listener(&context, listener, &config)
                .await
                .expect("start and authenticate the real HTTPS fixture");
            let setup_connections = admitted_connections(&context.cassie);

            // Act
            let mut phases = Vec::new();
            for _ in 0..2 {
                http.begin_request_phase().expect("create the phase pool");
                let warmup = http_transport_query(&http).await;
                let after_warmup = admitted_connections(&context.cassie);
                let sample = http_transport_query(&http).await;
                let after_sample = admitted_connections(&context.cassie);
                phases.push((warmup, sample, after_warmup, after_sample));
            }
            http.shutdown().await.expect("join the HTTPS listener");

            // Assert
            assert_eq!(
                phases,
                [
                    (1, 1, setup_connections + 1, setup_connections + 1),
                    (1, 1, setup_connections + 2, setup_connections + 2),
                ],
            );
        })
        .await
        .expect("finish authenticated HTTPS queries and cleanup");
    });
}
