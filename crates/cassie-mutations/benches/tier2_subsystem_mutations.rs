#[path = "mutation_workloads/mod.rs"]
mod mutation_workloads;

use std::time::Instant;

use cassie_bench_support::{performance_benchmarks, stress};
use cassie_core::types::{DataType, Value};
use cassie_mutations::{build_insert_payload, InsertValue};

const ROWS: usize = 128;

fn main() {
    let mut runner = stress::runner(
        performance_benchmarks::BenchmarkTier::Tier2,
        "tier2_subsystem_mutations",
    );
    let case = stress::StressCase::new("insert_payload_rows", "128").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Subsystem,
            ROWS,
            "tier2_subsystem_mutations/128",
        ),
        stress::OperationUnit::Row,
    );
    if runner.is_enabled(&case) {
        let setup_started = Instant::now();
        let rows = (0..ROWS)
            .map(|index| {
                let id = i64::try_from(index).expect("fixture ID fits");
                [
                    InsertValue::Value(Value::Int64(id)),
                    InsertValue::Value(Value::Int64(id % 8)),
                    InsertValue::Value(Value::String(format!("projection-{index}"))),
                ]
            })
            .collect::<Vec<_>>();
        should_count_each_built_row_once(&rows);
        runner.measure_counted_batch(
            case.metadata(
                "setup_time_ns",
                setup_started.elapsed().as_nanos().max(1).to_string(),
            )
            .parameter("fields_per_row", FIELDS.len().to_string()),
            32,
            || {
                build_batch(&rows, |payload| {
                    std::hint::black_box(payload);
                })
            },
        );
    }
    mutation_workloads::run(&mut runner, performance_benchmarks::BenchmarkTier::Tier2);
    runner.finish();
}

fn should_count_each_built_row_once(rows: &[Row]) {
    // Arrange
    let mut payloads = Vec::new();
    // Act
    let completed = build_batch(rows, |payload| payloads.push(payload));
    // Assert
    assert_eq!(payloads.len(), ROWS);
    assert_eq!(
        completed,
        u64::try_from(payloads.len()).expect("payload count fits")
    );
    for (index, payload) in payloads.iter().enumerate() {
        assert_eq!(
            payload,
            &serde_json::json!({"id":index,"tenant":index%8,"title":format!("projection-{index}")})
        );
    }
}

const WIDTH: usize = 3;
static FIELDS: [(&str, DataType); WIDTH] = [
    ("id", DataType::BigInt),
    ("tenant", DataType::BigInt),
    ("title", DataType::Text),
];
type Row = [InsertValue; WIDTH];

fn build_batch(rows: &[Row], mut consume: impl FnMut(serde_json::Value)) -> u64 {
    let mut completed = 0;
    for row in rows {
        let payload = build_insert_payload(
            &FIELDS,
            row,
            |field| field.0,
            |field| &field.1,
            |_, value, _| {
                Ok::<_, ()>(match value {
                    Value::Int64(value) => serde_json::Value::from(*value),
                    Value::String(value) => serde_json::Value::String(value.clone()),
                    _ => panic!("unexpected input type"),
                })
            },
            |payload, _| Ok(payload),
        )
        .expect("typed row should build");
        consume(payload);
        completed += 1;
    }
    completed
}
