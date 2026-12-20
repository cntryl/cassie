use std::{collections::BTreeMap, hint::black_box, time::Instant};

use cassie_bench_support::{
    performance_benchmarks::FixtureClass,
    stress::{CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase},
};
use cassie_runtime::{
    accounted::{
        compact_json,
        json::tree_estimate,
        json_arena::{raw_decode, raw_number},
    },
    controls::QueryExecutionControls,
};
use serde_json::{json, Value};

#[path = "common.rs"]
mod common;

fn should_match_kernel_result<T, R>(
    input: &T,
    execute: &impl Fn(&T, &QueryExecutionControls) -> R,
    verify: impl FnOnce(&T, &R),
) {
    // Arrange
    let controls = common::controls(None);

    // Act
    let actual = execute(input, &controls);

    // Assert
    verify(input, &actual);
    drop(actual);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

fn micro<T, R>(
    runner: &mut CassieStressRunner,
    name: &str,
    calls: u64,
    prepare: impl FnOnce() -> T,
    execute: impl Fn(&T, &QueryExecutionControls) -> R,
    verify: impl FnOnce(&T, &R),
) {
    let case = StressCase::new(name, "micro").runtime_contract(
        FixtureDeclaration::new(FixtureClass::Kernel, 0, "tier1_hotpath_runtime/error_class"),
        OperationUnit::Operation,
    );
    if !runner.is_enabled(&case) {
        return;
    }
    let start = Instant::now();
    let input = prepare();
    should_match_kernel_result(&input, &execute, verify);
    let controls = common::controls(None);
    runner.measure_micro_batch(
        common::setup_time(case, start).metadata("validated_micro", "true"),
        calls,
        || {
            for _ in 0..calls {
                drop(black_box(execute(black_box(&input), &controls)));
            }
            calls
        },
    );
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

fn strings(runner: &mut CassieStressRunner) {
    micro(
        runner,
        "runtime_json_raw_utf8",
        128,
        || format!("\"{}é\"", "界".repeat(512)),
        |text, controls| raw_decode::decode(text, controls).expect("UTF-8 text"),
        |text, actual| {
            assert_eq!(
                *actual.get(),
                serde_json::from_str::<String>(text).expect("serde oracle")
            );
        },
    );
    micro(
        runner,
        "runtime_json_raw_escaped",
        512,
        || r#""a\r\n\t\/\u00e9\uD834\uDD1E""#,
        |text, controls| raw_decode::decode(text, controls).expect("quoted escapes"),
        |_, actual| assert_eq!(actual.get(), "a\r\n\t/é𝄞"),
    );
    micro(
        runner,
        "runtime_json_raw_invalid",
        512,
        || {
            let source = "{\n \"é\": 0,\n \"\\ud800\": true}";
            let offset = source.find(r#""\ud800""#).expect("invalid key");
            (source, offset)
        },
        |(source, offset), controls| {
            raw_decode::decode_at(
                source,
                raw_decode::RawPosition {
                    offset: *offset,
                    line: 3,
                    column: 1,
                },
                controls,
            )
            .expect_err("unpaired surrogate")
        },
        |(source, _), error| {
            let expected =
                serde_json::from_str::<BTreeMap<String, Box<serde_json::value::RawValue>>>(source)
                    .expect_err("unpaired surrogate");
            assert_eq!(error.to_string(), expected.to_string());
        },
    );
}

fn numbers(runner: &mut CassieStressRunner) {
    for (name, token, expected) in [
        ("runtime_jsonb_number_plain", "-12345.6700", "-12345.6700"),
        ("runtime_jsonb_number_exponent", "1.125e-7", "0.0000001125"),
    ] {
        micro(
            runner,
            name,
            1024,
            || token,
            |text, controls| {
                raw_number::format(text, controls).unwrap_or_else(|_| panic!("valid number"))
            },
            |_, actual| assert_eq!(actual.get(), expected),
        );
    }
    micro(
        runner,
        "runtime_jsonb_number_overflow",
        1024,
        || "1e-16384",
        |text, controls| {
            matches!(
                raw_number::format(text, controls),
                Err(raw_number::RawNumberError::Overflow)
            )
        },
        |_, rejected| assert!(*rejected),
    );
}

fn nested() -> Value {
    let mut doc = json!({ "number": 1.125, "array": [null, true, "abcd\n𝄞", 17] });
    for depth in 0..10 {
        doc = json!({ "depth": depth, "child": doc });
    }
    doc
}

fn output(runner: &mut CassieStressRunner) {
    micro(
        runner,
        "runtime_json_count",
        64,
        nested,
        |value, controls| compact_json::count(value, controls).expect("compact JSON size"),
        |value, actual| assert_eq!(*actual, value.to_string().len()),
    );
    micro(
        runner,
        "runtime_json_serialize",
        64,
        nested,
        |value, controls| compact_json::serialize(value, controls).expect("compact JSON text"),
        |value, actual| assert_eq!(actual.as_str(), value.to_string()),
    );
    micro(
        runner,
        "runtime_json_estimate",
        128,
        nested,
        |value, controls| tree_estimate::estimate(value, controls).expect("retained estimate"),
        |value, actual| {
            let expected = cassie_core::request::accounted::json::retained_bytes(value)
                .expect("recursive retained estimate");
            assert_eq!(*actual, expected);
        },
    );
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    strings(runner);
    numbers(runner);
    output(runner);
}
