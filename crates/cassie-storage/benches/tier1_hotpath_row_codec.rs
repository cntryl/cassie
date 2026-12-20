#[path = "support/alp_workloads.rs"]
mod alp_workloads;

#[path = "support/sales_rows.rs"]
mod sales_rows;

use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_core::types::{DataType, FieldSchema, Schema};
use cassie_storage::{
    column_batch_format_v1::{decode_column_chunk, encode_column_chunk, LogicalType},
    row_blob::{decode_row, encode_row, RowSchema},
};
use serde_json::json;

const ROWS_PER_SAMPLE: u64 = 64;
const FSST_ENCODINGS: u64 = 4;
const COLUMN_VALUES: usize = 1_024;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier1,
        "tier1_hotpath_row_codec",
    );
    measure_rows(&mut runner);
    measure_sales_rows(&mut runner);

    for (workload, logical_type) in [
        ("column_codec_encode", LogicalType::Int64),
        ("alp_codec_encode", LogicalType::Float64),
        ("fsst_codec_encode", LogicalType::Utf8),
    ] {
        let case = stress::StressCase::new(workload, "micro").runtime_contract(
            stress::FixtureDeclaration::new(
                performance_benchmarks::FixtureClass::Kernel,
                0,
                "tier1_hotpath_row_codec/micro",
            ),
            stress::OperationUnit::Operation,
        );
        let decode_workload = workload.replace("_encode", "_decode");
        let decode_case = stress::StressCase::new(decode_workload, "micro").runtime_contract(
            stress::FixtureDeclaration::new(
                performance_benchmarks::FixtureClass::Kernel,
                0,
                "tier1_hotpath_row_codec/micro",
            ),
            stress::OperationUnit::Operation,
        );
        let encode = runner.is_enabled(&case);
        let decode = runner.is_enabled(&decode_case);
        if !encode && !decode {
            continue;
        }
        let started = Instant::now();
        let values = (0..COLUMN_VALUES)
            .map(|i| match logical_type {
                LogicalType::Int64 => json!(i % 16),
                LogicalType::Float64 => {
                    let value = f64::from(u16::try_from(i).expect("column index fits u16"));
                    json!((value - 512.0) / 100.0)
                }
                LogicalType::Utf8 => {
                    json!(format!("tenant-{}/event-{i}-payload-{}", i % 32, i % 8))
                }
                _ => panic!("unexpected benchmark column"),
            })
            .collect::<Vec<_>>();
        should_prepare_the_selected_column(logical_type, &values);
        let encoded = encode_column_chunk(logical_type, &values).expect("encode column fixture");
        if workload == "alp_codec_encode" {
            assert_eq!(encoded.codec.name(), "alp");
        } else if workload == "fsst_codec_encode" {
            assert_eq!(encoded.codec.name(), "fsst");
        }
        let bytes = encoded.bytes;
        should_round_trip_all_column_values(&bytes, logical_type, &values);
        let setup = started.elapsed().as_nanos().max(1).to_string();
        if encode {
            let case = case.metadata("setup_time_ns", &setup);
            let encode_once = || {
                let result = encode_column_chunk(logical_type, std::hint::black_box(&values))
                    .expect("encode benchmark column");
                std::hint::black_box(result.bytes).len()
            };
            if workload == "fsst_codec_encode" {
                runner.measure_micro_batch(case, FSST_ENCODINGS, || {
                    for _ in 0..FSST_ENCODINGS {
                        encode_once();
                    }
                    FSST_ENCODINGS
                });
            } else {
                runner.measure_micro(case, encode_once);
            }
        }
        if decode {
            runner.measure_micro(decode_case.metadata("setup_time_ns", &setup), || {
                let decoded = decode_column_chunk(&bytes).expect("decode benchmark column");
                std::hint::black_box(decoded.values.len())
            });
        }
    }
    alp_workloads::measure(&mut runner);
    runner.finish();
}

fn measure_rows(runner: &mut stress::CassieStressRunner) {
    let row_case = stress::StressCase::new("row_encode_decode", "micro").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Kernel,
            0,
            "tier1_hotpath_row_codec/micro",
        ),
        stress::OperationUnit::Row,
    );
    let started = Instant::now();
    if !runner.is_enabled(&row_case) {
        return;
    }
    let schema = row_schema();
    let row = json!({"id": "doc-1", "title": "alpha", "score": 42});
    let encoded_row = encode_row(&schema, &row).expect("encode Tier 1 row fixture");
    assert_eq!(
        decode_row(&schema, &encoded_row, decode_fixture_json).expect("decode row fixture"),
        row
    );
    let setup_time_ns = started.elapsed().as_nanos().max(1).to_string();
    runner.measure_micro_batch(
        row_case.metadata("setup_time_ns", setup_time_ns),
        ROWS_PER_SAMPLE,
        || {
            for _ in 0..ROWS_PER_SAMPLE {
                let bytes = encode_row(&schema, &row).expect("encode benchmark row");
                std::hint::black_box(
                    decode_row(&schema, &bytes, decode_fixture_json).expect("decode benchmark row"),
                );
            }
            ROWS_PER_SAMPLE
        },
    );
}

type SalesFold = fn(&sales_rows::SalesRows, usize, usize) -> (i64, u64);

fn measure_sales_rows(runner: &mut stress::CassieStressRunner) {
    let kernels: [(&str, SalesFold); 4] = [
        (
            "sales_row_projected_document",
            sales_rows::SalesRows::fold_projected_document,
        ),
        (
            "sales_row_planned_document",
            sales_rows::SalesRows::fold_planned_document,
        ),
        (
            "sales_row_full_document",
            sales_rows::SalesRows::fold_full_document,
        ),
        (
            "sales_row_record_fields",
            sales_rows::SalesRows::fold_record_fields,
        ),
    ];
    let cases = kernels.map(|(workload, kernel)| {
        let case = stress::StressCase::new(workload, "sales_rows_12k").runtime_contract(
            stress::FixtureDeclaration::new(
                performance_benchmarks::FixtureClass::Kernel,
                0,
                "tier1_hotpath_row_codec/sales_rows_12k",
            ),
            stress::OperationUnit::Row,
        );
        (case, kernel)
    });
    if !cases.iter().any(|(case, _)| runner.is_enabled(case)) {
        return;
    }
    let started = Instant::now();
    let sales = sales_rows::SalesRows::generate();
    let setup_time_ns = started.elapsed().as_nanos().max(1).to_string();
    let encoded_bytes = sales.encoded_bytes().to_string();
    let rows = u64::try_from(sales_rows::ROWS).expect("row count fits u64");
    for (case, kernel) in cases {
        if runner.is_enabled(&case) {
            runner.measure_micro_batch(
                case.metadata("setup_time_ns", setup_time_ns.clone())
                    .parameter("encoded_bytes", encoded_bytes.clone()),
                rows,
                || {
                    let (sum, matched) = kernel(&sales, 0, sales_rows::ROWS);
                    std::hint::black_box(sum);
                    matched
                },
            );
        }
    }
}

fn decode_fixture_json(bytes: &[u8]) -> serde_json::Result<serde_json::Value> {
    serde_json::from_slice(bytes)
}

fn row_schema() -> RowSchema {
    RowSchema::from_schema(&Schema {
        fields: vec![
            FieldSchema {
                name: "id".to_owned(),
                data_type: DataType::Text,
                nullable: false,
            },
            FieldSchema {
                name: "title".to_owned(),
                data_type: DataType::Text,
                nullable: true,
            },
            FieldSchema {
                name: "score".to_owned(),
                data_type: DataType::Int,
                nullable: true,
            },
        ],
    })
}

fn should_round_trip_all_column_values(
    bytes: &[u8],
    logical_type: LogicalType,
    expected: &[serde_json::Value],
) {
    // Arrange
    assert_eq!(expected.len(), COLUMN_VALUES);
    // Act
    let decoded = decode_column_chunk(bytes).expect("decode column fixture");
    // Assert
    assert_eq!(decoded.logical_type, logical_type);
    assert_eq!(decoded.values, expected);
}

fn should_prepare_the_selected_column(logical_type: LogicalType, values: &[serde_json::Value]) {
    // Arrange
    let expected = match logical_type {
        LogicalType::Int64 => json!(0),
        LogicalType::Float64 => json!(-5.12),
        LogicalType::Utf8 => json!("tenant-0/event-0-payload-0"),
        _ => panic!("unexpected benchmark column"),
    };
    // Act
    let first = values.first();
    // Assert
    assert_eq!(first, Some(&expected));
}
