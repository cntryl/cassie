use std::{hint::black_box, time::Instant};

use cassie_bench_support::{performance_benchmarks::FixtureClass, stress};
use cassie_storage::column_batch_format_v1::{
    decode_alp_scaled, decode_numeric_column_chunk, decode_selected_column_chunk,
    encode_column_chunk, scale_alp_value, Codec, EncodedChunk, LogicalType, NumericValues,
};
use serde_json::Value;

const BATCH: u64 = 64;
const NULLABLE_ROWS: usize = 144;
const FALLBACK_ROWS: usize = 129;

fn should_scale_exact_decimal_bits(inputs: &[(Value, u8)], expected: &[Option<i64>]) {
    // Arrange
    assert_eq!(inputs.len(), expected.len());
    // Act
    let actual = inputs
        .iter()
        .map(|(value, scale)| scale_alp_value(value, *scale))
        .collect::<Vec<_>>();
    // Assert
    assert_eq!(actual, expected);
}

fn should_choose_codec_and_preserve_numeric_lanes(
    chunk: &EncodedChunk,
    expected: &[Option<f64>],
    codec: Codec,
) {
    // Arrange
    let rows = expected.len();
    let expected_bits = expected.iter().map(|value| value.map(f64::to_bits));
    // Act
    let decoded = decode_numeric_column_chunk(&chunk.bytes, rows).expect("decode numeric fixture");
    // Assert
    assert_eq!(chunk.codec, codec);
    assert_eq!(decoded.codec, codec);
    assert_eq!(decoded.logical_type, LogicalType::Float64);
    assert_eq!(
        decoded.null_count,
        expected.iter().filter(|value| value.is_none()).count()
    );
    let NumericValues::Float(values) = decoded.values else {
        panic!("expected numeric float lanes");
    };
    assert!(values
        .iter()
        .map(|value| value.map(f64::to_bits))
        .eq(expected_bits));
    if codec == Codec::Alp {
        let scaled = decode_alp_scaled(&chunk.bytes).expect("scaled ALP fixture");
        let lanes = (0..rows).map(nullable_hundredths);
        assert_eq!(scaled.scale, 2);
        assert!(scaled.values.into_iter().eq(lanes));
    }
}

fn should_preserve_selected_null_and_float_positions(
    chunk: &EncodedChunk,
    selection: &[bool],
    expected: &[Option<f64>],
) {
    // Arrange
    assert_eq!(selection.len(), expected.len());
    let selected =
        expected.iter().zip(selection).map(
            |(value, keep)| {
                if *keep {
                    value.map(f64::to_bits)
                } else {
                    None
                }
            },
        );
    // Act
    let decoded =
        decode_selected_column_chunk(&chunk.bytes, selection).expect("decode selected fixture");
    // Assert
    assert_eq!(decoded.codec, Codec::Alp);
    assert!(decoded
        .values
        .iter()
        .map(|value| value.as_f64().map(f64::to_bits))
        .eq(selected));
}

fn nullable_hundredths(index: usize) -> Option<i64> {
    (!index.is_multiple_of(10)).then(|| i64::try_from(index).expect("fixture index fits") - 72)
}

fn decimal_scale(value: f64, scale: u8) -> Option<i64> {
    if scale > 18 || !value.is_finite() || value == 0.0 && value.is_sign_negative() {
        return None;
    }
    let factor = 10_f64.powi(i32::from(scale));
    let product = value * factor;
    let scaled = format!("{product:.0}").parse::<i64>().ok()?;
    let round_trip = scaled.to_string().parse::<f64>().ok()? / factor;
    (round_trip.to_bits() == value.to_bits()).then_some(scaled)
}

fn make_case(workload: &str, scale: &str, fixture: &'static str) -> stress::StressCase {
    stress::StressCase::new(workload, scale).runtime_contract(
        stress::FixtureDeclaration::new(FixtureClass::Kernel, 0, fixture),
        stress::OperationUnit::Operation,
    )
}

fn measure_scale(runner: &mut stress::CassieStressRunner, variant: &'static str) {
    let case = make_case(
        "storage_alp_scale",
        variant,
        "tier1_hotpath_row_codec/storage_alp_scale",
    );
    if !runner.is_enabled(&case) {
        return;
    }
    let started = Instant::now();
    let pairs = if variant == "boundaries" {
        [
            (-0.0, 2),
            (0.0, 18),
            (0.125, 3),
            (0.125, 2),
            (-0.125, 2),
            (0.1, 19),
            (1e-18, 18),
            (1e-19, 18),
            (9_007_199_254_740_991.0, 0),
            (9_007_199_254_740_992.0, 0),
            (-9_223_372_036_854_775_808.0, 0),
            (9_223_372_036_854_775_808.0, 0),
            (9_223_372_036_854_774_784.0, 0),
            (f64::MAX, 18),
            (f64::MIN_POSITIVE, 1),
            (0.333_333_333_333_333_3, 18),
        ]
        .into_iter()
        .cycle()
        .take(usize::try_from(BATCH).expect("batch fits"))
        .collect::<Vec<_>>()
    } else {
        (-32..32)
            .map(|value| (f64::from(value) / 100.0, 2))
            .collect()
    };
    let oracle = pairs
        .iter()
        .map(|(value, scale)| decimal_scale(*value, *scale))
        .collect::<Vec<_>>();
    let inputs = pairs
        .into_iter()
        .map(|(value, scale)| (Value::from(value), scale))
        .collect::<Vec<_>>();
    should_scale_exact_decimal_bits(&inputs, &oracle);
    runner.measure_micro_batch(
        case.metadata(
            "setup_time_ns",
            started.elapsed().as_nanos().max(1).to_string(),
        ),
        BATCH,
        || {
            for (value, scale) in &inputs {
                black_box(scale_alp_value(black_box(value), *scale));
            }
            BATCH
        },
    );
}

const CHUNK_FIXTURE: &str = "tier1_hotpath_row_codec/storage_alp_chunk";

fn encode_chunk(input: &[Value]) -> EncodedChunk {
    encode_column_chunk(LogicalType::Float64, input).expect("encode benchmark FLOAT values")
}

fn measure_nullable(runner: &mut stress::CassieStressRunner) {
    let [encode, decode, selected] = ["encode", "decode", "selected"].map(|verb| {
        make_case(
            &format!("storage_alp_chunk_{verb}"),
            "nullable-144",
            CHUNK_FIXTURE,
        )
    });
    if ![&encode, &decode, &selected]
        .into_iter()
        .any(|case| runner.is_enabled(case))
    {
        return;
    }
    let started = Instant::now();
    let expected = (0..NULLABLE_ROWS)
        .map(|index| {
            nullable_hundredths(index)
                .map(|scaled| f64::from(i32::try_from(scaled).expect("fixture fits")) / 100.0)
        })
        .collect::<Vec<_>>();
    let input = expected
        .iter()
        .map(|value| value.map_or(Value::Null, Value::from))
        .collect::<Vec<_>>();
    let selection = (0..NULLABLE_ROWS)
        .map(|index| index.is_multiple_of(5) || index == NULLABLE_ROWS - 1)
        .collect::<Vec<_>>();
    let encoded = encode_chunk(&input);
    assert_eq!(encoded.value_count - encoded.null_count, 129);
    should_choose_codec_and_preserve_numeric_lanes(&encoded, &expected, Codec::Alp);
    should_preserve_selected_null_and_float_positions(&encoded, &selection, &expected);
    let setup = started.elapsed().as_nanos().max(1).to_string();
    let attach = |case: stress::StressCase| {
        case.metadata("setup_time_ns", &setup)
            .parameter("encoded_bytes", encoded.bytes.len().to_string())
            .parameter("non_null_values", "129")
    };
    if runner.is_enabled(&encode) {
        runner.measure_micro(attach(encode), || {
            black_box(encode_chunk(black_box(&input))).value_count
        });
    }
    if runner.is_enabled(&decode) {
        runner.measure_micro(attach(decode), || {
            let decoded = decode_numeric_column_chunk(black_box(&encoded.bytes), NULLABLE_ROWS)
                .expect("decode numeric benchmark chunk");
            black_box(decoded.values).len()
        });
    }
    if runner.is_enabled(&selected) {
        runner.measure_micro(attach(selected), || {
            let subset =
                decode_selected_column_chunk(black_box(&encoded.bytes), black_box(&selection))
                    .expect("decode selected benchmark chunk");
            black_box(subset.values).len()
        });
    }
}

fn measure_fallback(runner: &mut stress::CassieStressRunner) {
    let case = make_case("storage_alp_chunk_encode", "fallback-129", CHUNK_FIXTURE);
    if !runner.is_enabled(&case) {
        return;
    }
    let started = Instant::now();
    let expected = (0..FALLBACK_ROWS)
        .map(|index| {
            Some(if index == 0 {
                -0.0
            } else {
                f64::from(u16::try_from(index).expect("index fits")) + 0.5
            })
        })
        .collect::<Vec<_>>();
    let input = expected
        .iter()
        .map(|value| Value::from(value.expect("non-null value")))
        .collect::<Vec<_>>();
    let encoded = encode_chunk(&input);
    should_choose_codec_and_preserve_numeric_lanes(&encoded, &expected, Codec::Plain);
    runner.measure_micro(
        case.metadata(
            "setup_time_ns",
            started.elapsed().as_nanos().max(1).to_string(),
        )
        .parameter("encoded_bytes", encoded.bytes.len().to_string()),
        || black_box(encode_chunk(black_box(&input))).value_count,
    );
}

pub fn measure(runner: &mut stress::CassieStressRunner) {
    measure_scale(runner, "exact-hundredths");
    measure_scale(runner, "boundaries");
    measure_nullable(runner);
    measure_fallback(runner);
}
