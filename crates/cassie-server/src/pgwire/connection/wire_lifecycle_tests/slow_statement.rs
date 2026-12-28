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
            "cassie.query.duration_ms",
            "cassie.query.memory_budget_bytes",
            "cassie.query.memory_peak_bytes",
            "cassie.query.source_path",
            "cassie.query.source_rows",
            "cassie.query.source_storage",
            "db.operation.name",
            "db.response.returned_rows",
            "db.system.name",
        ]
    );
    for (name, expected) in [
        ("db.system.name", "cassie"),
        ("db.operation.name", "SELECT"),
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
    run_test(async {
        // Arrange
        let (server, mut client) = WireHarness::bind(1).await;
        server
            .query("INSERT INTO wire_commit_rows VALUES (3), (7), (9)")
            .unwrap();
        let before = slow_statement::crossings();

        // Act
        let (spans, (sampled, unsampled, below)) = trace_export::export_traces(0.0, false, async {
            let sampled = scan(&mut client, 0x1101, true, 6).await;
            let unsampled = scan(&mut client, 0x1102, false, 5).await;
            let below = scan(&mut client, 0x1103, true, 4).await;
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
            (sampled, unsampled, below)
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
        assert!(statement(&spans, 0x1104).events.is_empty());
        assert_eq!(
            [sampled.millis, unsampled.millis, below.millis].map(f64::to_bits),
            [6.0, 5.0, 4.0].map(f64::to_bits)
        );
        let diagnostic = format!("{spans:?}");
        assert!(!diagnostic.contains("wire_commit_rows"));
        assert!(!diagnostic.contains("private_slow_fixture"));
        assert!(!diagnostic.contains("SELECT id"));
    });
}
