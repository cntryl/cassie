//! A cached result is replayed only for the very same parameter value, not for
//! one that merely compares as equal (#2018).

use crate::support_pgwire as wire;
use crate::support_type_metadata_contract as metadata;
use cassie::app::Cassie;
use cassie::config::CassieRuntimeConfig;
use cassie::types::extended::ExtendedType;
use cassie::types::Value;
use std::time::Duration;

const NUMERIC_OID: i32 = 1700;
const INTERVAL_OID: i32 = 1186;
const NUMERIC_ARRAY_OID: i32 = 1231;
const INTERVAL_ARRAY_OID: i32 = 1187;

fn engine() -> Cassie {
    let config = crate::support_sql::with_test_root_password(CassieRuntimeConfig::default());
    let cassie = Cassie::new_in_memory_with_config(config).expect("ephemeral cache fixture");
    cassie.startup().expect("cache fixture startup");
    cassie
}

fn hits(cassie: &Cassie) -> u64 {
    cassie.metrics()["execution_result_cache"]["hits"]
        .as_u64()
        .expect("result cache hits")
}

/// Runs `SELECT $1` once per input on one connection and returns the text of
/// each answer with the number of result-cache hits.
fn answers(oid: i32, format: i16, inputs: &[Vec<u8>]) -> (Vec<String>, u64) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let cassie = engine();
        let server = wire::spawn_server(cassie.clone()).await;
        let socket = tokio::net::TcpStream::connect(server.addr)
            .await
            .expect("session");
        let (mut reader, mut writer) = tokio::io::split(socket);
        wire::complete_startup(&mut reader, &mut writer).await;
        wire::write_frames(
            &mut writer,
            vec![
                wire::parse_frame_with_types("statement", "SELECT $1 AS value", &[oid]),
                wire::sync_frame(),
            ],
        )
        .await;
        let parsed =
            wire::read_frames_until_ready_within(&mut reader, Duration::from_secs(5)).await;
        metadata::assert_success(&parsed);
        let mut texts = Vec::new();
        for input in inputs {
            wire::write_frames(
                &mut writer,
                vec![
                    wire::bind_frame_with_formats(
                        "",
                        "statement",
                        &[format],
                        &[Some(input.as_slice())],
                        &[0],
                    ),
                    wire::execute_frame(""),
                    wire::sync_frame(),
                ],
            )
            .await;
            let execution =
                wire::read_frames_until_ready_within(&mut reader, Duration::from_secs(5)).await;
            metadata::assert_success(&execution);
            let rows = metadata::data_row_payloads(&execution);
            // One row of one column: a two-byte count and a four-byte length.
            texts.push(String::from_utf8(rows[0][6..].to_vec()).expect("text result"));
        }
        let hits = hits(&cassie);
        drop((reader, writer));
        server.stop().await;
        (texts, hits)
    })
}

fn text_inputs(inputs: &[&str]) -> Vec<Vec<u8>> {
    inputs
        .iter()
        .map(|input| input.as_bytes().to_vec())
        .collect()
}

fn binary_inputs(kind: ExtendedType, inputs: &[&str]) -> Vec<Vec<u8>> {
    inputs
        .iter()
        .map(|input| kind.parse_text(input).expect("typed input").send_binary())
        .collect()
}

#[test]
fn should_answer_each_text_interval_parameter_with_its_own_value() {
    // Arrange
    let inputs = text_inputs(&["1 mon", "30 days", "1 day", "24:00:00"]);

    // Act
    let (texts, _) = answers(INTERVAL_OID, 0, &inputs);

    // Assert
    assert_eq!(texts, ["1 mon", "30 days", "1 day", "24:00:00"]);
}

#[test]
fn should_answer_each_binary_interval_parameter_with_its_own_value() {
    // Arrange
    let kind = ExtendedType::Interval { typmod: -1 };
    let inputs = binary_inputs(kind, &["1 mon", "30 days", "1 day", "24:00:00"]);

    // Act
    let (texts, _) = answers(INTERVAL_OID, 1, &inputs);

    // Assert
    assert_eq!(texts, ["1 mon", "30 days", "1 day", "24:00:00"]);
}

#[test]
fn should_answer_each_text_numeric_parameter_with_its_own_scale() {
    // Arrange
    let inputs = text_inputs(&["1.0", "1.00"]);

    // Act
    let (texts, _) = answers(NUMERIC_OID, 0, &inputs);

    // Assert
    assert_eq!(texts, ["1.0", "1.00"]);
}

#[test]
fn should_answer_each_binary_numeric_parameter_with_its_own_scale() {
    // Arrange
    let inputs = binary_inputs(ExtendedType::Numeric(None), &["1.0", "1.00"]);

    // Act
    let (texts, _) = answers(NUMERIC_OID, 1, &inputs);

    // Assert
    assert_eq!(texts, ["1.0", "1.00"]);
}

#[test]
fn should_answer_each_interval_array_parameter_with_its_own_elements() {
    // Arrange
    let inputs = text_inputs(&["{\"1 mon\"}", "{\"30 days\"}"]);

    // Act
    let (texts, _) = answers(INTERVAL_ARRAY_OID, 0, &inputs);

    // Assert
    assert_eq!(texts, ["{\"1 mon\"}", "{\"30 days\"}"]);
}

#[test]
fn should_answer_each_numeric_array_parameter_with_its_own_scale() {
    // Arrange
    let inputs = text_inputs(&["{1.0}", "{1.00}"]);

    // Act
    let (texts, _) = answers(NUMERIC_ARRAY_OID, 0, &inputs);

    // Assert
    assert_eq!(texts, ["{1.0}", "{1.00}"]);
}

#[test]
fn should_replay_the_result_of_an_identical_typed_parameter() {
    // Arrange
    let inputs = text_inputs(&["1.00", "1.00"]);

    // Act
    let (texts, hits) = answers(NUMERIC_OID, 0, &inputs);

    // Assert
    assert_eq!(texts, ["1.00", "1.00"]);
    assert_eq!(hits, 1);
}

#[test]
fn should_keep_embedded_network_results_apart() {
    // Arrange
    let cassie = engine();
    let session = cassie.create_session("root", None);
    let parameter = |kind: ExtendedType| -> Value {
        Value::Typed(kind.parse_text("10.0.0.1/32").expect("network input"))
    };
    let inet = parameter(ExtendedType::Inet);
    let cidr = parameter(ExtendedType::Cidr);

    // Act
    let texts = [inet, cidr].map(|value| {
        let result = cassie
            .execute_sql(&session, "SELECT $1 AS value", vec![value])
            .expect("network parameter");
        match &result.rows()[0][0] {
            Value::String(text) => text.clone(),
            Value::Typed(typed) => typed.text(),
            other => panic!("unexpected network result {other:?}"),
        }
    });

    // Assert
    assert_eq!(texts, ["10.0.0.1", "10.0.0.1/32"]);
}
