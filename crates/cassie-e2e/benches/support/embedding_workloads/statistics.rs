//! Summary statistics for the embedding workload rows.

/// Nearest-rank percentile (`percent` in 1..=100) of `values`; 0 when empty.
#[must_use]
pub fn percentile(values: &[f64], percent: usize) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let rank = (sorted.len() * percent).div_ceil(100).max(1);
    sorted[rank - 1]
}

/// Arithmetic mean; 0 when empty.
#[must_use]
pub fn mean(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.iter().sum::<f64>() / f64::from(u32::try_from(values.len()).unwrap_or(u32::MAX))
}

/// Fraction of the cell served by exact fallback. Both indexed groups report the
/// same numerator, even when a mixed cell cannot be represented exactly in f64.
#[must_use]
pub fn fallback_rate(kind: &str, group: usize, total: usize) -> f64 {
    if kind == "exact" || total == 0 {
        return 0.0;
    }
    let fallbacks = if kind == "ann" { total - group } else { group };
    let count = |n: usize| f64::from(u32::try_from(n).unwrap_or(u32::MAX));
    count(fallbacks) / count(total)
}
