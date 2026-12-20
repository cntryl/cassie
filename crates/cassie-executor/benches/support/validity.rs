use std::{hint::black_box, time::Instant};

use cassie_bench_support::{performance_benchmarks::FixtureClass, stress};
use cassie_core::types::Value;
use cassie_executor::validity::Validity;

const OWNER: &str = "tier1_hotpath_executor";
const CALLS: usize = 64;

fn should_preserve_homogeneous_and_empty_representations() {
    // Arrange
    let mut sparse = vec![false; 2_048];
    let mut dense = vec![true; 2_048];
    sparse[2_047] = true;
    dense[2_047] = false;

    // Act
    let words = Validity::from_words(&[], 0);
    let flags = Validity::from_flags(&[]);
    let values = Validity::from_values(&[]);

    // Assert
    assert!(matches!(words, Some(Validity::AllValid)));
    assert!(matches!(flags, Validity::AllValid));
    assert!(matches!(values, Validity::AllNull));
    should_pack_exact_lanes(&sparse);
    should_pack_exact_lanes(&dense);
}

fn should_pack_exact_lanes(flags: &[bool]) {
    // Arrange
    let expected = expected_words(flags);
    let values = flags
        .iter()
        .map(|flag| if *flag { Value::Int64(1) } else { Value::Null })
        .collect::<Vec<_>>();

    // Act
    let packed = Validity::from_flags(flags);
    let from_values = Validity::from_values(&values);
    let from_words = Validity::from_words(&expected, flags.len()).expect("valid words");

    // Assert
    assert_representation(&packed, flags, &expected, true);
    assert_representation(&from_values, flags, &expected, false);
    assert_representation(&from_words, flags, &expected, true);
}

fn should_reject_wrong_word_count_and_stale_tail_bits() {
    // Arrange
    let malformed = [
        (vec![], 65),
        (vec![0, 0], 64),
        (vec![1, 2], 65),
        (vec![0, u64::MAX], 127),
    ];

    for (words, len) in malformed {
        // Act
        let actual = Validity::from_words(&words, len);
        // Assert
        assert!(actual.is_none(), "{words:?} for {len} lanes");
    }
}

fn expected_words(flags: &[bool]) -> Vec<u64> {
    let mut bytes = vec![[0_u8; 8]; flags.len().div_ceil(64)];
    for (lane, valid) in flags.iter().copied().enumerate() {
        if valid {
            let byte = (lane % 64) / 8;
            bytes[lane / 64][byte] += 1 << (lane % 8);
        }
    }
    bytes.into_iter().map(u64::from_le_bytes).collect()
}

fn assert_representation(validity: &Validity, flags: &[bool], words: &[u64], empty_valid: bool) {
    let valid = flags.iter().filter(|flag| **flag).count();
    if valid == flags.len() && (empty_valid || !flags.is_empty()) {
        assert!(matches!(validity, Validity::AllValid));
    } else if valid == 0 {
        assert!(matches!(validity, Validity::AllNull));
    } else if let Validity::Bitmap(actual) = validity {
        assert_eq!(actual, words);
    } else {
        panic!("expected a mixed bitmap, got {validity:?}");
    }
    for (lane, &expected) in flags.iter().enumerate() {
        assert_eq!(validity.is_valid(lane), expected);
    }
}

#[derive(Clone, Copy)]
enum Layout {
    Mixed,
    Sparse,
    Clustered,
    AllValid,
    AllNull,
}

impl Layout {
    fn flags(self, len: usize, variant: usize) -> Vec<bool> {
        (0..len)
            .map(|lane| match self {
                Self::Mixed => (lane + variant).is_multiple_of(3),
                Self::Sparse => lane == (variant * 127 + 63) % len,
                Self::Clustered => (lane + variant * 17) % len < len / 3,
                Self::AllValid => true,
                Self::AllNull => false,
            })
            .collect()
    }
}

fn case(workload: &str, scale: &str) -> stress::StressCase {
    stress::StressCase::new(workload, scale).runtime_contract(
        stress::FixtureDeclaration::new(FixtureClass::Kernel, 0, format!("{OWNER}/{workload}")),
        stress::OperationUnit::Operation,
    )
}

fn measure_inputs<T, R>(
    runner: &mut stress::CassieStressRunner,
    case: stress::StressCase,
    started: Instant,
    inputs: &[T],
    len: usize,
    operation: impl Fn(&T) -> R,
) {
    let batches: [_; CALLS] = std::array::from_fn(|index| &inputs[index % inputs.len()]);
    let operations = u64::try_from(CALLS).expect("fixture call count fits u64");
    let setup_ns = started.elapsed().as_nanos().max(1);
    runner.measure_micro_batch(
        case.metadata("setup_time_ns", setup_ns.to_string())
            .parameter("lanes_per_bitmap", len.to_string()),
        operations,
        || {
            for input in batches {
                black_box(operation(black_box(input)));
            }
            operations
        },
    );
}

fn measure_flags(runner: &mut stress::CassieStressRunner) {
    let shapes = [
        ("tiny-mixed", 3, Layout::Mixed),
        ("63-mixed", 63, Layout::Mixed),
        ("64-mixed", 64, Layout::Mixed),
        ("65-mixed", 65, Layout::Mixed),
        ("2048-sparse", 2_048, Layout::Sparse),
        ("2048-clustered", 2_048, Layout::Clustered),
        ("2048-all-valid", 2_048, Layout::AllValid),
        ("2048-all-null", 2_048, Layout::AllNull),
    ];
    for (scale, len, layout) in shapes {
        let case = case("executor_validity_flags", scale);
        if runner.is_enabled(&case) {
            let started = Instant::now();
            let inputs = (0..3)
                .map(|variant| layout.flags(len, variant))
                .collect::<Vec<_>>();
            should_preserve_homogeneous_and_empty_representations();
            for flags in &inputs {
                should_pack_exact_lanes(flags);
            }
            let parameter = match layout {
                Layout::AllValid | Layout::AllNull => "input_replicas",
                _ => "input_variants",
            };
            let case = case.parameter(parameter, inputs.len().to_string());
            measure_inputs(runner, case, started, &inputs, len, |flags| {
                Validity::from_flags(flags)
            });
        }
    }
}

fn measure_words(runner: &mut stress::CassieStressRunner) {
    for (scale, malformed) in [("65-word-mixed", false), ("65-tail-refusal", true)] {
        let case = case("executor_validity_words", scale);
        if runner.is_enabled(&case) {
            let started = Instant::now();
            let inputs = (0..3)
                .map(|variant| {
                    let flags = Layout::Mixed.flags(65, variant);
                    should_pack_exact_lanes(&flags);
                    let mut words = expected_words(&flags);
                    if malformed {
                        words[1] |= 1_u64 << (variant + 1);
                    }
                    assert_eq!(Validity::from_words(&words, 65).is_none(), malformed);
                    words
                })
                .collect::<Vec<_>>();
            should_reject_wrong_word_count_and_stale_tail_bits();
            let case = case.parameter("input_variants", inputs.len().to_string());
            if malformed {
                measure_tail_refusal(runner, case, started, &inputs);
            } else {
                measure_inputs(runner, case, started, &inputs, 65, |words| {
                    Validity::from_words(words, 65)
                });
            }
        }
    }
}

fn measure_tail_refusal(
    runner: &mut stress::CassieStressRunner,
    case: stress::StressCase,
    started: Instant,
    inputs: &[Vec<u64>],
) {
    let batches: [_; CALLS] = std::array::from_fn(|index| inputs[index % inputs.len()].as_slice());
    let operations = u64::try_from(CALLS).expect("fixture call count fits u64");
    let setup_ns = started.elapsed().as_nanos().max(1);
    runner.measure_micro_batch(
        case.metadata("setup_time_ns", setup_ns.to_string())
            .metadata("validated_micro", "true")
            .metadata("micro_validation", "varied_inputs_accumulated_output")
            .parameter("lanes_per_bitmap", "65"),
        operations,
        || {
            let mut rejected = 0_u64;
            for words in batches {
                rejected = rejected.wrapping_add(u64::from(
                    Validity::from_words(black_box(words), 65).is_none(),
                ));
            }
            black_box(rejected)
        },
    );
}

fn measure_values(runner: &mut stress::CassieStressRunner) {
    let case = case("executor_validity_values", "2048-mixed");
    if runner.is_enabled(&case) {
        let started = Instant::now();
        let inputs = (0..3)
            .map(|variant| {
                let flags = Layout::Mixed.flags(2_048, variant);
                should_pack_exact_lanes(&flags);
                flags
                    .into_iter()
                    .map(|flag| if flag { Value::Int64(1) } else { Value::Null })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let case = case.parameter("input_variants", inputs.len().to_string());
        measure_inputs(runner, case, started, &inputs, 2_048, |values| {
            Validity::from_values(values)
        });
    }
}

pub(super) fn measure(runner: &mut stress::CassieStressRunner) {
    measure_flags(runner);
    measure_words(runner);
    measure_values(runner);
}
