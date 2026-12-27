//! Complete collections, including key construction, allocation and release.
//! One completed operation is one processed collection at the declared scale.
use std::{hint::black_box, time::Instant};

use cassie_bench_support::{
    performance_benchmarks::FixtureClass,
    stress::{CassieStressRunner, FixtureDeclaration, OperationUnit, StressCase},
};
use cassie_core::{
    catalog::scope::{name_matches, RelationId},
    types::{
        extended::{numeric::Numeric, temporal},
        semantic::{compare_values, SemanticValue},
        ExtendedType, TypedValue, Value,
    },
};

fn should_return_checked_collection<I, R>(
    rows: usize,
    prepare: impl FnOnce(usize) -> Vec<I>,
    operation: &impl Fn(&[I]) -> R,
    verify: impl FnOnce(usize, &R),
) -> Vec<I> {
    // Arrange
    let inputs = prepare(rows);
    // Act
    let output = operation(&inputs);
    // Assert
    assert_eq!(inputs.len(), rows);
    verify(rows, &output);
    inputs
}

fn collection<I, R>(
    runner: &mut CassieStressRunner,
    workload: &str,
    prepare: impl Fn(usize) -> Vec<I>,
    operation: impl Fn(&[I]) -> R,
    verify: impl Fn(usize, &R),
) {
    for rows in [8, 128, 1024] {
        let case = StressCase::new(workload, rows.to_string()).runtime_contract(
            FixtureDeclaration::new(
                FixtureClass::Subsystem,
                rows,
                "tier2_subsystem_core/request_memory",
            ),
            OperationUnit::Batch,
        );
        if !runner.is_enabled(&case) {
            continue;
        }
        let start = Instant::now();
        let inputs = should_return_checked_collection(rows, &prepare, &operation, &verify);
        runner.measure_counted_batch(
            case.metadata(
                "setup_time_ns",
                start.elapsed().as_nanos().max(1).to_string(),
            ),
            1024 / rows,
            || {
                let _ = black_box(operation(black_box(&inputs)));
                1
            },
        );
    }
}

pub(super) fn run(runner: &mut CassieStressRunner) {
    collection(
        runner,
        "core_semantic_groups",
        mixed_values,
        group,
        |rows, groups| verify_groups(rows, groups),
    );
    collection(
        runner,
        "core_typed_rows",
        typed_inputs,
        roundtrip,
        |rows, result| verify_typed(rows, result),
    );
    collection(
        runner,
        "core_catalog_resolution",
        catalog_names,
        resolve,
        |rows, result| verify_catalog(rows, result),
    );
    collection(runner, "core_text_min_max", labels, extrema, verify_labels);
    collection(
        runner,
        "core_timestamp_min_max",
        timestamps,
        extrema,
        verify_timestamps,
    );
}

// Each block contributes one NULL, three zeroes and four spellings of
// a distinct positive integer. Reverse the block order to force sorting.
fn mixed_values(rows: usize) -> Vec<Value> {
    (0..rows)
        .rev()
        .map(|index| {
            let n = u16::try_from(index / 8 + 1).expect("bounded group count");
            match index % 8 {
                0 => Value::Null,
                1 => Value::Float64(-0.0),
                2 | 3 => Value::Int64(0),
                4 => Value::Int64(i64::from(n)),
                5 => Value::Float64(f64::from(n)),
                6 => Value::Typed(TypedValue::Numeric(Numeric::from_i64(i64::from(n)))),
                _ => Value::Typed(TypedValue::Real(f32::from(n))),
            }
        })
        .collect()
}

fn group(input: &[Value]) -> Vec<(SemanticValue, usize)> {
    let mut keys: Vec<SemanticValue> = input.iter().map(SemanticValue::from_value).collect();
    keys.sort_unstable();
    let mut groups: Vec<(SemanticValue, usize)> = Vec::new();
    for key in keys {
        if let Some((_, count)) = groups.last_mut().filter(|(previous, _)| *previous == key) {
            *count += 1;
        } else {
            groups.push((key, 1));
        }
    }
    groups
}

fn verify_groups(rows: usize, groups: &[(SemanticValue, usize)]) {
    let blocks = rows / 8;
    assert_eq!(groups.len(), blocks + 2);
    assert_eq!(groups[0], (SemanticValue::Null, blocks));
    for (index, (key, count)) in groups[1..].iter().enumerate() {
        let n = i64::try_from(index).expect("small integer");
        assert_eq!(*key, SemanticValue::from_value(&Value::Int64(n)));
        assert_eq!(*count, if index == 0 { 3 * blocks } else { 4 });
    }
}

type Field = (ExtendedType, &'static str);

fn typed_inputs(rows: usize) -> Vec<Field> {
    let fields = [
        (ExtendedType::Numeric(None), "12.3400"),
        (ExtendedType::Inet, "192.0.2.12/24"),
        (ExtendedType::Date, "2000-02-29"),
        (
            ExtendedType::Timestamp { precision: None },
            "2000-01-02 01:02:03.123",
        ),
        (ExtendedType::Real, "-1.25"),
        (ExtendedType::VarBit { length: None }, "101101001"),
        (ExtendedType::PgLsn, "1/FF"),
        (ExtendedType::Numeric(None), "-12345678901234567890.0001"),
    ];
    fields.into_iter().cycle().take(rows).collect()
}

fn roundtrip(fields: &[Field]) -> Vec<String> {
    fields
        .iter()
        .map(|&(kind, input)| {
            let value = kind.parse_text(input).expect("typed input");
            let frame = value.send_binary();
            kind.receive_binary(&frame).expect("valid frame").text()
        })
        .collect()
}

fn verify_typed(rows: usize, output: &[String]) {
    let expected = typed_inputs(rows);
    assert!(output
        .iter()
        .map(String::as_str)
        .eq(expected.into_iter().map(|(_, s)| s)));
}

fn catalog_names(rows: usize) -> Vec<String> {
    (0..rows)
        .map(|i| match i % 4 {
            0 => format!("db.s{i}.orders"),
            1 => format!("db.s{i}.orders_archive"),
            2 => format!(r#"db."East.{i}".orders"#),
            _ => format!(r#"db.s{i}."Orders""#),
        })
        .collect()
}

fn resolve(names: &[String]) -> Vec<RelationId> {
    names
        .iter()
        .filter(|name| name_matches(name, "ORDERS"))
        .map(|name| RelationId::parse_canonical(name).expect("qualified name"))
        .collect()
}

fn verify_catalog(rows: usize, matches: &[RelationId]) {
    let expected = (0..rows).step_by(2).map(|index| {
        let schema = if index % 4 == 0 {
            format!("s{index}")
        } else {
            format!("East.{index}")
        };
        RelationId::new("db", schema, "orders")
    });
    assert_eq!(matches, expected.collect::<Vec<_>>());
}

// Mirror just the extrema component of column_batch_field_summary. The
// storage reader also decodes rows and builds distinct sets separately.
fn extrema(values: &[Value]) -> (Option<Value>, Option<Value>) {
    let mut min = None;
    let mut max = None;
    for value in values.iter().filter(|v| !v.is_null()) {
        if min
            .as_ref()
            .is_none_or(|current| compare_values(value, current).is_lt())
        {
            min = Some(value.clone());
        }
        if max
            .as_ref()
            .is_none_or(|current| compare_values(value, current).is_gt())
        {
            max = Some(value.clone());
        }
    }
    (min, max)
}

fn labels(rows: usize) -> Vec<Value> {
    (0..rows)
        .map(|i| {
            if i % 8 == 1 {
                Value::Null
            } else {
                Value::from(format!("東京/warehouse/active/customer/{i:06}"))
            }
        })
        .collect()
}

fn verify_labels(rows: usize, result: &(Option<Value>, Option<Value>)) {
    assert_eq!(
        *result,
        (
            Some(Value::from("東京/warehouse/active/customer/000000")),
            Some(Value::from(format!(
                "東京/warehouse/active/customer/{:06}",
                rows - 1
            ))),
        )
    );
}

fn timestamp(text: &str) -> Value {
    let micros = temporal::parse_timestamptz(text, temporal::default_session(), None)
        .expect("valid benchmark timestamp");
    Value::Typed(TypedValue::TimestampTz(micros))
}

fn timestamps(rows: usize) -> Vec<Value> {
    // Repeated and unordered. Raw byte order reverses both extrema.
    let values = [
        timestamp("2024-02-29T12:34:56.001Z"),
        Value::Null,
        timestamp("2024-02-29T12:34:56.100000Z"),
        timestamp("2024-02-29T12:34:56Z"),
        timestamp("2024-02-29T12:34:56.25Z"),
        Value::Null,
        timestamp("2024-02-29T12:34:56.900000Z"),
        timestamp("2024-02-29T12:34:56.1Z"),
    ];
    values.into_iter().cycle().take(rows).collect()
}

fn verify_timestamps(_: usize, result: &(Option<Value>, Option<Value>)) {
    assert_eq!(
        *result,
        (
            Some(timestamp("2024-02-29T12:34:56Z")),
            Some(timestamp("2024-02-29T12:34:56.900000Z")),
        )
    );
}
