pub fn top_k(
    query: &[f32],
    candidates: Vec<(String, Vec<f32>)>,
    k: usize,
    metric: fn(&[f32], &[f32]) -> f64,
) -> Vec<(String, f64)> {
    let mut scored = Vec::with_capacity(candidates.len());
    for (id, vector) in candidates {
        let score = metric(query, &vector);
        scored.push((id, score));
    }
    let compare =
        |a: &(String, f64), b: &(String, f64)| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0));
    // Stable sort exploits existing runs. Sample only the first 16 items
    // and always include the unsampled suffix in the chosen algorithm.
    let starts_ordered = || {
        let mut descents = scored
            .windows(2)
            .take(15)
            .map(|pair| compare(&pair[0], &pair[1]).is_gt());
        let descending = descents.next().unwrap_or(false);
        descents.all(|step| step == descending)
    };
    if k == 0 {
        scored.clear();
    } else if k < scored.len() / 2 && !starts_ordered() {
        // Use the same ID tie-breaker at the boundary as in the returned order.
        scored.select_nth_unstable_by(k, compare);
        scored.truncate(k);
        scored.sort_unstable_by(compare);
    } else {
        scored.sort_by(compare);
        scored.truncate(k);
    }
    scored
}

#[cfg(test)]
mod tests {
    use super::top_k;

    #[test]
    fn should_include_better_suffix_hits_after_an_ordered_prefix() {
        // Arrange
        let ascending = (0_u16..16)
            .map(|index| (format!("doc-{index:02}"), vec![f32::from(index / 2) + 1.0]))
            .collect::<Vec<_>>();
        let descending = ascending.iter().rev().cloned().collect();
        let expected = [("a", -1.0_f64), ("z", -1.0), ("neg", -0.0), ("pos", 0.0)];
        for mut candidates in [ascending, descending] {
            candidates.extend([
                ("pos".into(), vec![0.0]),
                ("z".into(), vec![-1.0]),
                ("other".into(), vec![3.0]),
                ("neg".into(), vec![-0.0]),
                ("a".into(), vec![-1.0]),
            ]);
            // Act
            let hits = top_k(&[], candidates, expected.len(), |_, v| f64::from(v[0]));
            // Assert
            assert_eq!(hits.len(), expected.len());
            for ((id, score), (want_id, want_score)) in hits.iter().zip(expected) {
                assert_eq!(id, want_id);
                assert_eq!(score.to_bits(), want_score.to_bits());
            }
        }
    }

    #[test]
    fn should_match_full_score_order_at_each_top_k_boundary() {
        // Arrange
        let values = [f32::NAN, 2.0, 1.0, -0.0, 1.0, 0.0, -1.0, f32::NEG_INFINITY];
        let candidates = (0..64)
            .rev()
            .map(|index| (format!("doc-{index}"), vec![values[index % values.len()]]))
            .collect::<Vec<_>>();
        let mut expected = candidates
            .iter()
            .map(|(id, v)| (id.clone(), f64::from(v[0])))
            .collect::<Vec<_>>();
        expected.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        // Act
        for k in [0, 1, 16, 17, 31, 32, 33, 63, 64, usize::MAX] {
            let hits = top_k(&[], candidates.clone(), k, |_, v| f64::from(v[0]));
            // Assert
            assert_eq!(hits.len(), k.min(expected.len()));
            for (actual, want) in hits.iter().zip(&expected) {
                assert_eq!(actual.0, want.0);
                assert_eq!(actual.1.to_bits(), want.1.to_bits());
            }
        }
    }

    #[test]
    fn should_return_nearest_candidates_by_distance() {
        // Arrange
        let query = vec![1.0, 0.0];
        let candidates = vec![
            ("far".to_string(), vec![5.0, 0.0]),
            ("nearest".to_string(), vec![1.0, 0.0]),
            ("middle".to_string(), vec![2.0, 0.0]),
        ];

        // Act
        let selected = top_k(&query, candidates, 2, crate::l2_distance);

        // Assert
        assert_eq!(
            selected,
            vec![("nearest".to_string(), 0.0), ("middle".to_string(), 1.0)]
        );
    }
}
