//! Hypothetical-set rank statistics: `rank`, `dense_rank`, `percent_rank` and `cume_dist`.
//!
//! The engine orders rows and supplies the comparison and cancellation checks;
//! this module counts the rows that precede or tie with the hypothetical row.

use std::cmp::Ordering;

use cassie_core::types::numeric::usize_to_f64;
use cassie_core::types::Value;

use super::AggregateError;

/// The hypothetical-set statistic an aggregate call computes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HypotheticalRank {
    /// `rank(...) WITHIN GROUP`.
    Rank,
    /// `dense_rank(...) WITHIN GROUP`.
    DenseRank,
    /// `percent_rank(...) WITHIN GROUP`.
    PercentRank,
    /// `cume_dist(...) WITHIN GROUP`.
    CumeDist,
}

/// Row counts that the rank statistics derive from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RankCounts {
    /// Rows strictly before the hypothetical row in the sort order.
    pub less: usize,
    /// Rows at or before the hypothetical row in the sort order.
    pub less_or_equal: usize,
    /// Distinct sort keys strictly before the hypothetical row.
    pub dense_less: usize,
}

/// Counts the rows of `inputs` that sort before or with `direct`.
///
/// `compare` orders two rows; `check` runs before each row is compared, so a
/// cancellation or timeout stops the count at the same point as before.
///
/// # Errors
/// Returns the first error from `check`, or a resource-limit error when a count overflows.
pub fn count_ranks<E: From<AggregateError>>(
    inputs: &[Vec<Value>],
    direct: &[Value],
    mut compare: impl FnMut(&[Value], &[Value]) -> Ordering,
    mut check: impl FnMut() -> Result<(), E>,
) -> Result<RankCounts, E> {
    let mut less = 0_usize;
    let mut less_or_equal = 0_usize;
    let mut dense_less = 0_usize;
    let mut previous_lower: Option<&[Value]> = None;
    for input in inputs {
        check()?;
        match compare(input, direct) {
            Ordering::Less => {
                less = checked_increment(less, "hypothetical rank")?;
                if previous_lower
                    .is_none_or(|previous| compare(previous, input) != Ordering::Equal)
                {
                    dense_less = checked_increment(dense_less, "hypothetical dense rank")?;
                }
                previous_lower = Some(input);
                less_or_equal = checked_increment(less_or_equal, "hypothetical cume_dist")?;
            }
            Ordering::Equal => {
                less_or_equal = checked_increment(less_or_equal, "hypothetical cume_dist")?;
            }
            Ordering::Greater => {}
        }
    }
    Ok(RankCounts {
        less,
        less_or_equal,
        dense_less,
    })
}

/// Produces the statistic's result from the counts of `input_count` rows.
///
/// # Errors
/// Returns a resource-limit error when a count or ratio exceeds its result type.
pub fn rank_result(
    kind: HypotheticalRank,
    input_count: usize,
    counts: RankCounts,
) -> Result<Value, AggregateError> {
    match kind {
        HypotheticalRank::Rank => Ok(Value::Int64(rank_value(counts.less)?)),
        HypotheticalRank::DenseRank => Ok(Value::Int64(rank_value(counts.dense_less)?)),
        HypotheticalRank::PercentRank => {
            let value = if input_count == 0 {
                0.0
            } else {
                ratio(counts.less, input_count)?
            };
            Ok(Value::Float64(value))
        }
        HypotheticalRank::CumeDist => {
            let denominator = checked_increment(input_count, "hypothetical cume_dist")?;
            let numerator = checked_increment(counts.less_or_equal, "hypothetical cume_dist")?;
            Ok(Value::Float64(ratio(numerator, denominator)?))
        }
    }
}

fn checked_increment(value: usize, description: &str) -> Result<usize, AggregateError> {
    value
        .checked_add(1)
        .ok_or_else(|| AggregateError::ResourceLimit(format!("{description} overflow")))
}

fn rank_value(preceding_rows: usize) -> Result<i64, AggregateError> {
    i64::try_from(checked_increment(preceding_rows, "hypothetical rank")?).map_err(|_| {
        AggregateError::ResourceLimit("hypothetical rank exceeds BIGINT".into())
    })
}

fn ratio(numerator: usize, denominator: usize) -> Result<f64, AggregateError> {
    let numerator = usize_to_f64(numerator);
    let denominator = Some(usize_to_f64(denominator))
        .filter(|value| *value != 0.0)
        .ok_or_else(|| AggregateError::ResourceLimit("hypothetical rank exceeds FLOAT8".into()))?;
    Ok(numerator / denominator)
}
