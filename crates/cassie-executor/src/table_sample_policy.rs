//! Typed selection policy for the SQL TABLESAMPLE methods.

use std::mem::{size_of, size_of_val};
use std::num::NonZeroU32;

/// The sampling method selected by SQL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleMethod {
    /// Hashes each row's offset within its source block.
    Bernoulli,
    /// Hashes each source block and selects the whole block together.
    System,
}

/// A sampling percentage could not be represented as a valid `float4` rate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SamplePolicyError {
    /// The rounded percentage is non-finite or outside the inclusive range `0..=100`.
    InvalidPercentage,
}

/// A percentage rounded to the SQL `float4` sampling contract.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SamplePercentage {
    value: f64,
    threshold: f64,
}

impl SamplePercentage {
    /// Rounds and validates a sampling percentage.
    ///
    /// # Errors
    /// Returns [`SamplePolicyError::InvalidPercentage`] for a non-finite rate
    /// or a rounded percentage outside `0..=100`.
    pub fn new(value: f64) -> Result<Self, SamplePolicyError> {
        let value = value
            .to_string()
            .parse::<f32>()
            .map(f64::from)
            .map_err(|_| SamplePolicyError::InvalidPercentage)?;
        if !value.is_finite() || !(0.0..=100.0).contains(&value) {
            return Err(SamplePolicyError::InvalidPercentage);
        }
        let threshold = ((f64::from(u32::MAX) + 1.0) * value / 100.0).round_ties_even();
        Ok(Self { value, threshold })
    }
}

/// A validated rate, repeatable seed and SQL row-selection method.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TableSamplePolicy {
    method: SampleMethod,
    percentage: SamplePercentage,
    seed: f64,
}

impl TableSamplePolicy {
    /// Combines a validated percentage with the method and evaluated seed.
    ///
    /// `seed` is the evaluated repeatable seed. `selects` supplies Cassie's
    /// PostgreSQL-compatible byte hash when the rate requires sampling.
    #[must_use]
    pub fn new(method: SampleMethod, percentage: SamplePercentage, seed: f64) -> Self {
        Self {
            method,
            percentage,
            seed,
        }
    }

    /// Whether the row at `ordinal` is selected by this policy.
    ///
    /// Ordinals are one-based and block sizes are nonzero by construction.
    /// The hash callback is not called for a zero or full percentage.
    #[must_use]
    pub fn selects(
        &self,
        ordinal: NonZeroU32,
        rows_per_block: NonZeroU32,
        mut hash: impl FnMut(&[u8]) -> u32,
    ) -> bool {
        if self.percentage.value.abs().to_bits() == 0.0_f64.to_bits() {
            return false;
        }
        if self.percentage.value.to_bits() == 100.0_f64.to_bits() {
            return true;
        }
        let seed = sample_seed(self.seed, &mut hash);
        let zero_based = ordinal.get() - 1;
        let block = zero_based / rows_per_block.get();
        let random_word = match self.method {
            SampleMethod::Bernoulli => {
                let offset = zero_based % rows_per_block.get() + 1;
                hash_words(&[block, offset, seed], &mut hash)
            }
            SampleMethod::System => hash_words(&[block, seed], &mut hash),
        };
        f64::from(random_word) < self.percentage.threshold
    }
}

fn sample_seed(seed: f64, hash: &mut impl FnMut(&[u8]) -> u32) -> u32 {
    if seed == 0.0 {
        return 0;
    }
    let normalized = if seed.is_nan() { f64::NAN } else { seed };
    hash(&normalized.to_le_bytes())
}

fn hash_words(words: &[u32], hash: &mut impl FnMut(&[u8]) -> u32) -> u32 {
    let mut bytes = [0_u8; 12];
    for (index, word) in words.iter().enumerate() {
        let start = index * size_of::<u32>();
        bytes[start..start + size_of::<u32>()].copy_from_slice(&word.to_le_bytes());
    }
    hash(&bytes[..size_of_val(words)])
}

#[cfg(test)]
#[path = "table_sample_policy_tests.rs"]
mod tests;
