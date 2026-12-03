use std::collections::BTreeMap;
use std::time::Duration;

pub(super) const REST_METRIC_OVERFLOW_LABEL: &str = "<other>";
const MAX_REST_METRIC_LABELS: usize = 256;

pub(super) fn increment_bounded_metric(map: &mut BTreeMap<String, u64>, label: &str) {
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

pub(super) fn increment_boundary_counter(map: &mut BTreeMap<String, u64>, operation: &str) {
    *map.entry(operation.to_ascii_lowercase()).or_insert(0) += 1;
}

pub(super) fn increment_boundary_latency(
    map: &mut BTreeMap<String, u64>,
    operation: &str,
    elapsed: Duration,
) {
    let bucket = map.entry(operation.to_ascii_lowercase()).or_insert(0);
    *bucket = bucket.saturating_add(super::duration_ms(elapsed));
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::Duration;

    use super::{increment_boundary_counter, increment_boundary_latency};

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
}
