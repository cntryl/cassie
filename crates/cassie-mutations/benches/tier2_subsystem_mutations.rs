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
    let case = stress::StressCase::new("insert_payload_batch", "128").runtime_contract(
        stress::FixtureDeclaration::new(
            performance_benchmarks::FixtureClass::Subsystem,
            ROWS,
            "tier2_subsystem_mutations/128",
        ),
        stress::OperationUnit::Row,
    );
    if runner.is_enabled(&case) {
        let setup_started = Instant::now();
        let fields = (0..ROWS)
            .map(|index| (format!("field_{index}"), DataType::Int))
            .collect::<Vec<_>>();
        let row = (0..ROWS)
            .map(|index| {
                InsertValue::Value(Value::Int64(
                    i64::try_from(index).expect("mutation bench row index fits i64"),
                ))
            })
            .collect::<Vec<_>>();
        runner.measure_counted(
            case.metadata(
                "setup_time_ns",
                setup_started.elapsed().as_nanos().max(1).to_string(),
            ),
            || {
                let payload = build_insert_payload(
                    &fields,
                    &row,
                    |field| field.0.as_str(),
                    |field| &field.1,
                    |_, value, _| {
                        Ok::<_, ()>(match value {
                            Value::Int64(value) => serde_json::json!(value),
                            _ => serde_json::Value::Null,
                        })
                    },
                    |payload, _| Ok::<_, ()>(payload),
                )
                .expect("benchmark INSERT payload should build");
                std::hint::black_box(&payload);
                u64::try_from(ROWS).unwrap_or(0)
            },
        );
    }
    runner.finish();
}
