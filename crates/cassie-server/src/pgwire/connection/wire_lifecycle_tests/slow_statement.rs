//! Real pgwire completions under the server's own sampler and loopback exporter.
use super::{assert_row, run_test, Client, WireHarness};
use crate::trace_context::{slow_statement, TRACE_TARGET};
use opentelemetry_proto::tonic::common::v1::{any_value::Value, KeyValue};
use opentelemetry_proto::tonic::trace::v1::Span;
use std::time::Duration;

#[path = "../../../observability/identity.rs"]
mod identity;
#[path = "../../../observability/storage_spans.rs"]
mod storage_spans;
#[path = "../../../observability/trace_export.rs"]
mod trace_export;

static SLOW_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());
const CLIENT_SPAN: u64 = 0x4142;
const SCAN: &str = "SELECT id FROM wire_commit_rows WHERE id = 7 /* private_slow_fixture */";

async fn scan(
    client: &mut Client,
    trace: u128,
    sampled: bool,
    elapsed_ms: u64,
) -> slow_statement::TestReceipt {
    let clock =
        slow_statement::test_clock(Duration::from_millis(5), Duration::from_millis(elapsed_ms));
    let sql = format!(
        "/*traceparent='00-{trace:032x}-{CLIENT_SPAN:016x}-{:02x}'*/ {SCAN}\0",
        u8::from(sampled)
    );
    client.simple(sql.as_bytes()).await;
    assert_row(&client.through_ready().await, b'7');
    clock.receipt()
}

fn attribute<'a>(attributes: &'a [KeyValue], name: &str) -> &'a Value {
    attributes
        .iter()
        .find(|field| field.key == name)
        .and_then(|field| field.value.as_ref())
        .and_then(|value| value.value.as_ref())
        .expect("slow diagnostic attribute")
}

fn assert_summary(attributes: &[KeyValue], elapsed_ms: f64) {
    let mut names: Vec<_> = attributes.iter().map(|field| field.key.as_str()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "cassie.query.bind_ms",
            "cassie.query.commit_ms",
            "cassie.query.duration_ms",
            "cassie.query.execution_ms",
            "cassie.query.memory_budget_bytes",
            "cassie.query.memory_peak_bytes",
            "cassie.query.parse_ms",
            "cassie.query.plan_ms",
            "cassie.query.source_path",
            "cassie.query.source_rows",
            "cassie.query.source_storage",
            "cassie.query.worker_ms",
            "db.operation.name",
            "db.query.summary",
            "db.response.returned_rows",
            "db.system.name",
        ]
    );
    for phase in [
        "cassie.query.worker_ms",
        "cassie.query.commit_ms",
        "cassie.query.bind_ms",
        "cassie.query.parse_ms",
        "cassie.query.plan_ms",
        "cassie.query.execution_ms",
    ] {
        let Value::DoubleValue(millis) = attribute(attributes, phase) else {
            panic!("measured phase");
        };
        assert!(millis.is_finite() && *millis >= 0.0);
    }
    for (name, expected) in [
        ("db.system.name", "cassie"),
        ("db.operation.name", "SELECT"),
        ("db.query.summary", "SELECT"),
        ("cassie.query.source_path", "collection_scan"),
        ("cassie.query.source_storage", "row"),
    ] {
        assert_eq!(
            attribute(attributes, name),
            &Value::StringValue(expected.to_owned())
        );
    }
    assert_eq!(
        attribute(attributes, "cassie.query.duration_ms"),
        &Value::DoubleValue(elapsed_ms)
    );
    assert_eq!(
        attribute(attributes, "cassie.query.source_rows"),
        &Value::IntValue(3)
    );
    assert_eq!(
        attribute(attributes, "db.response.returned_rows"),
        &Value::IntValue(1)
    );
    let Value::IntValue(peak) = attribute(attributes, "cassie.query.memory_peak_bytes") else {
        panic!("peak bytes");
    };
    let Value::IntValue(budget) = attribute(attributes, "cassie.query.memory_budget_bytes") else {
        panic!("budget bytes");
    };
    assert!((1..=*budget).contains(peak));
}

fn statement(spans: &[Span], trace: u128) -> &Span {
    let matching: Vec<_> = spans
        .iter()
        .filter(|span| span.name == "pgwire.simple_query" && span.trace_id == trace.to_be_bytes())
        .collect();
    let [span] = matching.as_slice() else {
        panic!("expected one joined statement");
    };
    assert_eq!(span.parent_span_id, CLIENT_SPAN.to_be_bytes());
    span
}

/// Refs #1614.
#[test]
fn should_export_slow_scan_evidence_given_parent_sampling_when_ratio_is_zero() {
    let _serial = SLOW_TESTS.lock().expect("slow test isolation");
    run_test(async {
        // Arrange
        // Repeated requests must each execute the scan under the same SQL.
        let mut config = crate::config::CassieRuntimeConfig::default();
        config.limits.execution_result_cache_enabled =
            crate::config::ExecutionResultCacheEnabled::disabled();
        let (server, mut client) = WireHarness::bind_with_config(1, config).await;
        server
            .query("INSERT INTO wire_commit_rows VALUES (3), (7), (9)")
            .unwrap();
        let before = slow_statement::crossings();

        // Act
        let (spans, (sampled, unsampled, below, quiet)) =
            trace_export::export_traces(0.0, false, async {
                let sampled = scan(&mut client, 0x1101, true, 6).await;
                let unsampled = scan(&mut client, 0x1102, false, 5).await;
                let below = scan(&mut client, 0x1103, true, 4).await;
                let quiet = scan(&mut client, 0x1105, false, 4).await;
                client
                    .simple(
                        format!(
                            "/*traceparent='00-{:032x}-{CLIENT_SPAN:016x}-01'*/ {SCAN}\0",
                            0x1104
                        )
                        .as_bytes(),
                    )
                    .await;
                assert_row(&client.through_ready().await, b'7');
                drop(client);
                server.stop().await;
                (sampled, unsampled, below, quiet)
            })
            .await;

        // Assert
        assert_eq!(slow_statement::crossings() - before, 2);
        let joined = statement(&spans, 0x1101);
        assert_eq!(joined.span_id, sampled.span_id);
        let [event] = joined.events.as_slice() else {
            panic!("expected exactly one slow event");
        };
        assert_eq!(event.name, "cassie.query.slow");
        assert_summary(&event.attributes, 6.0);
        for field in &joined.attributes {
            assert_eq!(
                attribute(&joined.attributes, &field.key),
                attribute(&event.attributes, &field.key)
            );
        }
        let response = spans
            .iter()
            .filter(|span| {
                span.name == "pgwire.response.write"
                    && span.trace_id == joined.trace_id
                    && span.parent_span_id == joined.span_id
            })
            .count();
        assert_eq!(response, 1);
        assert!(spans
            .iter()
            .all(|span| span.trace_id != 0x1102_u128.to_be_bytes()));
        let roots: Vec<_> = spans
            .iter()
            .filter(|span| span.name == slow_statement::ROOT_NAME)
            .collect();
        let [root] = roots.as_slice() else {
            panic!("expected one independent root");
        };
        assert!(root.parent_span_id.is_empty());
        assert_ne!(root.trace_id, unsampled.trace_id);
        let [link] = root.links.as_slice() else {
            panic!("expected one link");
        };
        assert_eq!(link.trace_id, unsampled.trace_id);
        assert_eq!(link.span_id, unsampled.span_id);
        assert_ne!(link.span_id, CLIENT_SPAN.to_be_bytes());
        assert_summary(&root.attributes, 5.0);
        assert!(statement(&spans, 0x1103).events.is_empty());
        let disabled = statement(&spans, 0x1104);
        assert!(disabled.events.is_empty());
        assert!(disabled
            .attributes
            .iter()
            .all(|field| !field.key.ends_with("_ms")));
        assert!(spans.iter().all(|span| span.trace_id != quiet.trace_id));
        assert_eq!(
            [sampled.millis, unsampled.millis, below.millis].map(f64::to_bits),
            [6.0, 5.0, 4.0].map(f64::to_bits)
        );
        assert_eq!(
            attribute(&statement(&spans, 0x1101).attributes, "db.query.summary"),
            &Value::StringValue("SELECT".to_owned())
        );
        let diagnostic = format!("{spans:?}");
        assert!(!diagnostic.contains("wire_commit_rows"));
        assert!(!diagnostic.contains("private_slow_fixture"));
        assert!(!diagnostic.contains("SELECT id"));
    });
}

/// Refs #1614.
#[test]
fn should_distinguish_typed_grouped_success_given_a_declined_aggregate() {
    let _serial = SLOW_TESTS.lock().expect("slow test isolation");
    run_test(async {
        // Arrange
        let (server, mut client) = WireHarness::bind(1).await;
        server
            .query("INSERT INTO wire_commit_rows VALUES (3), (7), (9)")
            .unwrap();
        let queries = [
            (
                0x1201_u128,
                "SELECT SUM(id) FROM wire_commit_rows",
                "typed_aggregate",
            ),
            (
                0x1202,
                "SELECT id, COUNT(*) FROM wire_commit_rows GROUP BY id",
                "typed_grouped_aggregate",
            ),
            (
                0x1203,
                "SELECT SUM(DISTINCT id) FROM wire_commit_rows",
                "typed_aggregate",
            ),
        ];

        // Act
        let (spans, ()) = trace_export::export_traces(0.0, false, async {
            for (trace, sql, _) in queries {
                let clock =
                    slow_statement::test_clock(Duration::from_millis(5), Duration::from_millis(6));
                let sql =
                    format!("/*traceparent='00-{trace:032x}-{CLIENT_SPAN:016x}-01'*/ {sql}\0");
                client.simple(sql.as_bytes()).await;
                let messages = client.through_ready().await;
                assert!(messages.iter().all(|(tag, _)| *tag != b'E'));
                assert_eq!(clock.receipt().trace_id, trace.to_be_bytes());
            }
            drop(client);
            server.stop().await;
        })
        .await;

        // Assert
        for (trace, _, prefix) in queries {
            let span = statement(&spans, trace);
            let [event] = span.events.as_slice() else {
                panic!("one slow event");
            };
            for attrs in [&span.attributes, &event.attributes] {
                let declined = trace == 0x1203;
                for (key, count) in [
                    ("attempts", 1),
                    ("declines", i64::from(declined)),
                    ("completions", i64::from(!declined)),
                ] {
                    let name = format!("cassie.query.{prefix}_{key}");
                    assert_eq!(attribute(attrs, &name), &Value::IntValue(count));
                }
                assert_eq!(
                    attribute(attrs, "cassie.query.source_rows"),
                    &Value::IntValue(3)
                );
                assert_eq!(
                    attribute(attrs, "db.response.returned_rows"),
                    &Value::IntValue(if trace == 0x1202 { 3 } else { 1 })
                );
                assert_eq!(
                    attrs
                        .iter()
                        .filter(|field| field.key.contains("aggregate_"))
                        .count(),
                    3
                );
                if declined {
                    assert!(!attrs
                        .iter()
                        .any(|field| field.key == "cassie.query.typed_input_rows"));
                } else {
                    for (name, rows) in [
                        ("cassie.query.typed_input_rows", 3),
                        ("cassie.query.typed_selected_rows", 3),
                        (
                            "cassie.query.typed_output_rows",
                            if trace == 0x1202 { 3 } else { 1 },
                        ),
                    ] {
                        assert_eq!(attribute(attrs, name), &Value::IntValue(rows));
                    }
                }
            }
        }
    });
}

/// Refs #1614.
#[test]
fn should_link_only_the_fresh_prepared_scan_given_unsampled_execute() {
    let _serial = SLOW_TESTS.lock().expect("slow test isolation");
    run_test(async {
        // Arrange
        let (server, mut client) = WireHarness::bind(1).await;
        server
            .query("INSERT INTO wire_commit_rows VALUES (3), (7), (9)")
            .unwrap();

        // Act
        let (spans, receipt) = trace_export::export_traces(0.0, false, async {
            let clock =
                slow_statement::test_clock(Duration::from_millis(5), Duration::from_millis(6));
            client.extended(SCAN.as_bytes()).await;
            assert_row(&client.through_ready().await, b'7');
            let receipt = clock.receipt();
            drop(client);
            server.stop().await;
            receipt
        })
        .await;

        // Assert
        let [root] = spans.as_slice() else {
            panic!("one linked root");
        };
        assert_eq!(root.name, slow_statement::ROOT_NAME);
        assert_eq!(
            attribute(&root.attributes, "db.query.summary"),
            &Value::StringValue("SELECT".to_owned())
        );
        assert_eq!(root.links.len(), 1);
        assert_eq!(root.links[0].trace_id, receipt.trace_id);
        assert_eq!(root.links[0].span_id, receipt.span_id);
        assert_eq!(
            attribute(&root.attributes, "cassie.query.source_rows"),
            &Value::IntValue(3)
        );
        assert_eq!(
            attribute(&root.attributes, "db.response.returned_rows"),
            &Value::IntValue(1)
        );
        for phase in [
            "cassie.query.worker_ms",
            "cassie.query.bind_ms",
            "cassie.query.plan_ms",
            "cassie.query.execution_ms",
        ] {
            assert!(matches!(
                attribute(&root.attributes, phase),
                Value::DoubleValue(_)
            ));
        }
        assert!(!root
            .attributes
            .iter()
            .any(|field| field.key == "cassie.query.parse_ms"));
        assert!(!format!("{spans:?}").contains("private_slow_fixture"));
    });
}

/// Refs #1614.
#[test]
fn should_attribute_commit_time_only_to_the_statement_owning_publication() {
    let _serial = SLOW_TESTS.lock().expect("slow test isolation");
    run_test(async {
        // Arrange
        let (server, mut client) = WireHarness::bind(1).await;
        let queries = [
            (0x1301_u128, "INSERT INTO wire_commit_rows VALUES (1)"),
            (0x1302_u128, "INSERT INTO wire_commit_rows VALUES (2)"),
        ];

        // Act
        let (spans, ()) = trace_export::export_traces(0.0, false, async {
            for (trace, sql) in queries {
                if trace == 0x1302 {
                    client.simple(b"BEGIN\0").await;
                    assert_eq!(client.through_ready().await.last().unwrap().1, b"T");
                }
                let clock =
                    slow_statement::test_clock(Duration::from_millis(5), Duration::from_millis(6));
                let sql =
                    format!("/*traceparent='00-{trace:032x}-{CLIENT_SPAN:016x}-01'*/ {sql}\0");
                client.simple(sql.as_bytes()).await;
                let messages = client.through_ready().await;
                assert!(messages.iter().any(|(tag, _)| *tag == b'C'));
                assert!(messages.iter().all(|(tag, _)| *tag != b'E'));
                assert_eq!(clock.receipt().trace_id, trace.to_be_bytes());
            }
            client.simple(b"ROLLBACK\0").await;
            assert_eq!(client.through_ready().await.last().unwrap().1, b"I");
            drop(client);
            server.stop().await;
        })
        .await;

        // Assert
        assert_eq!(
            spans
                .iter()
                .filter(|span| span.name == "pgwire.simple_query")
                .count(),
            2
        );
        for (trace, _) in queries {
            let span = statement(&spans, trace);
            let [event] = span.events.as_slice() else {
                panic!("one slow event");
            };
            for attrs in [&span.attributes, &event.attributes] {
                assert!(matches!(
                    attribute(attrs, "cassie.query.worker_ms"),
                    Value::DoubleValue(_)
                ));
                assert_eq!(
                    attrs
                        .iter()
                        .any(|field| field.key == "cassie.query.commit_ms"),
                    trace == 0x1301
                );
                assert!(attrs
                    .iter()
                    .all(|field| !field.key.starts_with("cassie.query.source_")));
            }
        }
    });
}
