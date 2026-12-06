//! Compare prepared scalar-index bounds with heap and literal reads.

use crate::support_pgwire as wire;
use cassie::app::Cassie;
use cassie::config::{CassieRuntimeConfig, ExecutionResultCacheEnabled};
use cassie::types::extended::ExtendedType;
use std::time::Duration;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};

const KIND_TIME: ExtendedType = ExtendedType::Time { precision: None };
const KIND_TIMESTAMP: ExtendedType = ExtendedType::Timestamp { precision: None };

struct BoundCase<'a> {
    predicate: &'a str,
    literal: &'a str,
    inputs: &'a [&'a str],
    ids: &'a [i32],
    counter: &'a str,
}

struct Observation<'a> {
    predicate: &'a str,
    expected: &'a [i32],
    literals: Vec<i32>,
    binds: Vec<(Vec<i32>, u64)>,
}

async fn read_ids(
    reader: &mut OwnedReadHalf,
    writer: &mut OwnedWriteHalf,
    frames: Vec<Vec<u8>>,
) -> Vec<i32> {
    wire::write_frames(writer, frames).await;
    let replies = wire::read_frames_until_ready_within(reader, Duration::from_secs(5)).await;
    assert_eq!(
        wire::error_code(&replies),
        None,
        "wire replies: {replies:?}"
    );
    wire::data_rows(&replies)
        .into_iter()
        .map(|row| {
            row[0]
                .as_deref()
                .expect("non-null row id")
                .parse::<i32>()
                .expect("integer row id")
        })
        .collect()
}

fn bound_query(kind: ExtendedType, sql: &str, inputs: &[&str], format: i16) -> Vec<Vec<u8>> {
    let oid = i32::try_from(kind.type_oid()).expect("built-in OID");
    let encoded: Vec<_> = inputs
        .iter()
        .map(|text| {
            if format == 0 {
                text.as_bytes().to_vec()
            } else {
                kind.parse_text(text)
                    .expect("fixture parameter")
                    .send_binary()
            }
        })
        .collect();
    let parameters: Vec<_> = encoded.iter().map(|value| Some(value.as_slice())).collect();
    vec![
        wire::parse_frame_with_types("", sql, &vec![oid; inputs.len()]),
        wire::bind_frame_with_formats("", "", &[format], &parameters, &[]),
        wire::execute_frame(""),
        wire::sync_frame(),
    ]
}

async fn observe_paths<'a>(
    kind: ExtendedType,
    table_values: &str,
    cases: &[BoundCase<'a>],
) -> [Vec<Observation<'a>>; 2] {
    let mut config = CassieRuntimeConfig::from_env().expect("runtime config");
    crate::support_sql::test_root_password().clone_into(&mut config.password);
    config.limits.execution_result_cache_enabled = ExecutionResultCacheEnabled::disabled();
    let cassie = Cassie::new_in_memory_with_config(config).expect("memory Cassie");
    cassie.startup().expect("start Cassie");
    let session = cassie.create_session("root", None);
    for sql in [
        format!(
            "CREATE TABLE scalar_bound_rows (id INTEGER PRIMARY KEY, x {})",
            kind.name()
        ),
        format!("INSERT INTO scalar_bound_rows VALUES {table_values}"),
    ] {
        cassie
            .execute_sql(&session, &sql, Vec::new())
            .expect("seed rows");
    }
    let server = wire::spawn_server(cassie.clone()).await;
    let socket = tokio::net::TcpStream::connect(server.addr)
        .await
        .expect("connect");
    let (mut reader, mut writer) = socket.into_split();
    wire::complete_startup(&mut reader, &mut writer).await;
    let mut observations = [Vec::new(), Vec::new()];
    for (indexed, observations) in [false, true].into_iter().zip(&mut observations) {
        if indexed {
            cassie
                .execute_sql(
                    &session,
                    "CREATE INDEX scalar_bound_idx ON scalar_bound_rows (x) INCLUDE (id)",
                    Vec::new(),
                )
                .expect("create scalar index");
        }
        for case in cases {
            let literal_sql = format!("SELECT id FROM scalar_bound_rows WHERE {}", case.literal);
            let literals = read_ids(
                &mut reader,
                &mut writer,
                vec![wire::simple_query_frame(&literal_sql)],
            )
            .await;
            let bound_sql = format!("SELECT id FROM scalar_bound_rows WHERE {}", case.predicate);
            let mut binds = Vec::new();
            for format in [0, 1] {
                let before = cassie.metrics()["read_paths"][case.counter]
                    .as_u64()
                    .expect("read-path counter");
                let ids = read_ids(
                    &mut reader,
                    &mut writer,
                    bound_query(kind, &bound_sql, case.inputs, format),
                )
                .await;
                let after = cassie.metrics()["read_paths"][case.counter]
                    .as_u64()
                    .expect("read-path counter");
                binds.push((ids, after - before));
            }
            observations.push(Observation {
                predicate: case.predicate,
                expected: case.ids,
                literals,
                binds,
            });
        }
    }
    drop(reader);
    drop(writer);
    server.stop().await;
    observations
}

fn assert_paths(paths: [Vec<Observation<'_>>; 2]) {
    for (indexed, path) in [false, true].into_iter().zip(paths) {
        for observation in path {
            assert_eq!(
                observation.literals, observation.expected,
                "literal {}",
                observation.predicate
            );
            for (format, (ids, scans)) in [0, 1].into_iter().zip(observation.binds) {
                assert_eq!(
                    ids, observation.literals,
                    "indexed={indexed}, format={format}, predicate={}",
                    observation.predicate
                );
                assert_eq!(
                    scans,
                    u64::from(indexed),
                    "actual index execution, format={format}, predicate={}",
                    observation.predicate
                );
            }
        }
    }
}

#[test]
fn should_intersect_native_numeric_index_bounds_by_value() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let cases = [
        BoundCase {
            predicate: "x BETWEEN $1 AND $2 ORDER BY x LIMIT 4",
            literal: "x BETWEEN 2 AND 10 ORDER BY x LIMIT 4",
            inputs: &["2", "10"],
            ids: &[2, 3, 4, 5],
            counter: "range_scans",
        },
        BoundCase {
            predicate: "x >= $1 AND x >= $2 ORDER BY x",
            literal: "x >= 2 AND x >= 10 ORDER BY x",
            inputs: &["2", "10"],
            ids: &[5, 6],
            counter: "range_scans",
        },
        BoundCase {
            predicate: "x = $1 AND x = $2 ORDER BY x",
            literal: "x = 2 AND x = 2.0 ORDER BY x",
            inputs: &["2", "2.0"],
            ids: &[2],
            counter: "index_seek_scans",
        },
    ];

    // Act
    let paths = runtime.block_on(observe_paths(
        ExtendedType::Numeric(None),
        "(1,1),(2,2),(3,3),(4,9),(5,10),(6,11),(7,NULL)",
        &cases,
    ));

    // Assert
    assert_paths(paths);
}

#[test]
fn should_use_native_time_and_timestamp_parameters_as_scalar_index_bounds() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let temporal_fixtures = [
        (KIND_TIME, "01:02:03", "01:02:03.1", "01:02:04"),
        (
            KIND_TIMESTAMP,
            "2025-01-01 01:02:03",
            "2025-01-01 01:02:03.1",
            "2025-01-01 01:02:04",
        ),
    ];

    for (kind, whole, fraction, later) in temporal_fixtures {
        let whole_literal = format!("x = '{whole}'");
        let fraction_literal = format!("x = '{fraction}'");
        let between_literal = format!("x BETWEEN '{whole}' AND '{fraction}' ORDER BY x");
        let cases = [
            BoundCase {
                predicate: "x = $1",
                literal: &whole_literal,
                inputs: &[whole],
                ids: &[1],
                counter: "index_seek_scans",
            },
            BoundCase {
                predicate: "x = $1",
                literal: &fraction_literal,
                inputs: &[fraction],
                ids: &[2],
                counter: "index_seek_scans",
            },
            BoundCase {
                predicate: "x BETWEEN $1 AND $2 ORDER BY x",
                literal: &between_literal,
                inputs: &[whole, fraction],
                ids: &[1, 2],
                counter: "range_scans",
            },
        ];
        let values = format!("(1,'{whole}'),(2,'{fraction}'),(3,'{later}')");

        // Act
        let paths = runtime.block_on(observe_paths(kind, &values, &cases));

        // Assert
        assert_paths(paths);
    }
}
