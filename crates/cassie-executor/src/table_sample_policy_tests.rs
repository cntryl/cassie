use super::{SampleMethod, SamplePercentage, TableSamplePolicy};
use std::num::NonZeroU32;

fn rows_per_block() -> NonZeroU32 {
    NonZeroU32::new(2).expect("positive block size")
}

fn ordinal(value: u32) -> NonZeroU32 {
    NonZeroU32::new(value).expect("positive ordinal")
}

fn percentage(value: f64) -> SamplePercentage {
    SamplePercentage::new(value).expect("valid percentage")
}

#[test]
fn should_round_percentage_to_float4_before_checking_its_range() {
    // Arrange
    let accepted_after_rounding = 100.000_000_1_f64;
    let rejected_after_rounding = 100.000_01_f64;

    // Act
    let full = SamplePercentage::new(accepted_after_rounding);
    let invalid = SamplePercentage::new(rejected_after_rounding);

    // Assert
    assert!(full.is_ok());
    assert!(invalid.is_err());
}

#[test]
fn should_skip_hashing_at_sampling_endpoints() {
    // Arrange
    let none = TableSamplePolicy::new(SampleMethod::Bernoulli, percentage(0.0), 1.25);
    let negative_zero = TableSamplePolicy::new(SampleMethod::System, percentage(-0.0), 1.25);
    let all = TableSamplePolicy::new(SampleMethod::System, percentage(100.0), 1.25);

    // Act
    let none_selected = none.selects(ordinal(1), rows_per_block(), |_| panic!("no hash"));
    let negative_selected =
        negative_zero.selects(ordinal(1), rows_per_block(), |_| panic!("no hash"));
    let all_selected = all.selects(ordinal(1), rows_per_block(), |_| panic!("no hash"));

    // Assert
    assert!(!none_selected);
    assert!(!negative_selected);
    assert!(all_selected);
}

#[test]
fn should_build_method_specific_hash_coordinates_in_little_endian_order() {
    // Arrange
    let bernoulli = TableSamplePolicy::new(SampleMethod::Bernoulli, percentage(50.0), 0.0);
    let system = TableSamplePolicy::new(SampleMethod::System, percentage(50.0), 0.0);
    let mut bernoulli_inputs = Vec::new();
    let mut system_inputs = Vec::new();

    // Act
    let bernoulli_selected = bernoulli.selects(ordinal(3), rows_per_block(), |bytes| {
        bernoulli_inputs.push(bytes.to_vec());
        0
    });
    let bernoulli_next_selected = bernoulli.selects(ordinal(4), rows_per_block(), |bytes| {
        bernoulli_inputs.push(bytes.to_vec());
        0
    });
    let system_selected = system.selects(ordinal(3), rows_per_block(), |bytes| {
        system_inputs.push(bytes.to_vec());
        0
    });
    let system_next_selected = system.selects(ordinal(4), rows_per_block(), |bytes| {
        system_inputs.push(bytes.to_vec());
        0
    });

    // Assert
    assert!(bernoulli_selected);
    assert!(bernoulli_next_selected);
    assert!(system_selected);
    assert!(system_next_selected);
    assert_eq!(
        bernoulli_inputs,
        vec![
            vec![1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0],
            vec![1, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0],
        ]
    );
    assert_eq!(
        system_inputs,
        vec![vec![1, 0, 0, 0, 0, 0, 0, 0], vec![1, 0, 0, 0, 0, 0, 0, 0]]
    );
}

#[test]
fn should_normalize_a_repeatable_nan_seed_before_hashing() {
    // Arrange
    let seed = f64::from_bits(0x7ff8_0000_0000_0001);
    let mut seed_inputs = Vec::new();

    // Act
    let policy = TableSamplePolicy::new(SampleMethod::System, percentage(50.0), seed);
    let selected = policy.selects(ordinal(1), rows_per_block(), |bytes| {
        seed_inputs.push(bytes.to_vec());
        7
    });

    // Assert
    assert!(selected);
    assert_eq!(seed_inputs[0], f64::NAN.to_le_bytes().to_vec());
}
