//! Bounded and canonical-label metric recorders shared by engine metric families.

use std::collections::BTreeMap;
use std::time::Duration;

/// Label that absorbs increments once a bounded metric map has reached its label cap.
pub const REST_METRIC_OVERFLOW_LABEL: &str = "<other>";
const MAX_REST_METRIC_LABELS: usize = 256;

/// Increments `label` in `map`, folding new labels into [`REST_METRIC_OVERFLOW_LABEL`]
/// once the map holds the maximum number of distinct labels.
pub fn increment_bounded_metric(map: &mut BTreeMap<String, u64>, label: &str) {
    if let Some(count) = map.get_mut(label) {
        *count = count.saturating_add(1);
        return;
    }
    let label = if map.len() < MAX_REST_METRIC_LABELS {
        label
    } else {
        REST_METRIC_OVERFLOW_LABEL
    };
    *map.entry(label.to_string()).or_insert(0) += 1;
}

/// Increments the count of `operation`, keyed by its lowercase form.
pub fn increment_boundary_counter(map: &mut BTreeMap<String, u64>, operation: &str) {
    *map.entry(operation.to_ascii_lowercase()).or_insert(0) += 1;
}

/// Adds the elapsed milliseconds of `elapsed` to `operation`, keyed by its lowercase form.
pub fn increment_boundary_latency(
    map: &mut BTreeMap<String, u64>,
    operation: &str,
    elapsed: Duration,
) {
    let bucket = map.entry(operation.to_ascii_lowercase()).or_insert(0);
    *bucket = bucket.saturating_add(duration_ms(elapsed));
}

/// Whole milliseconds of `duration`, saturating at `u64::MAX`.
#[must_use]
pub fn duration_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Formats an HTTP-style status code as its class, such as `2xx`.
#[must_use]
pub fn status_class(status: u16) -> String {
    let class = status / 100;
    format!("{class}xx")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::Duration;

    use super::{
        increment_boundary_counter, increment_boundary_latency, increment_bounded_metric,
        status_class, REST_METRIC_OVERFLOW_LABEL,
    };

    #[test]
    fn should_accumulate_boundary_metrics_under_the_canonical_label() {
        // Arrange
        let mut counts = BTreeMap::new();
        let mut latency = BTreeMap::new();

        // Act
        increment_boundary_counter(&mut counts, "Query");
        increment_boundary_counter(&mut counts, "QUERY");
        increment_boundary_latency(&mut latency, "Query", Duration::from_millis(2));
        increment_boundary_latency(&mut latency, "QUERY", Duration::from_millis(3));

        // Assert
        assert_eq!(counts.get("query"), Some(&2));
        assert_eq!(latency.get("query"), Some(&5));
    }

    #[test]
    fn should_fold_new_labels_into_overflow_once_the_cap_is_reached() {
        // Arrange
        let mut map = BTreeMap::new();
        for index in 0..256 {
            increment_bounded_metric(&mut map, &format!("route-{index}"));
        }

        // Act
        increment_bounded_metric(&mut map, "route-late");
        increment_bounded_metric(&mut map, "route-0");

        // Assert
        assert_eq!(map.get(REST_METRIC_OVERFLOW_LABEL), Some(&1));
        assert_eq!(map.get("route-late"), None);
        assert_eq!(map.get("route-0"), Some(&2));
    }

    #[test]
    fn should_format_status_as_its_class() {
        // Arrange
        let status = 404;

        // Act
        let class = status_class(status);

        // Assert
        assert_eq!(class, "4xx");
    }
}
