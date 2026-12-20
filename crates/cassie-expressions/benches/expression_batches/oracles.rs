use std::fmt::Debug;

pub(super) fn should_project_in_input_order<T: Eq + Debug>(
    expected: impl FnOnce() -> Vec<T>,
    evaluate: impl FnOnce() -> (Vec<T>, Option<u64>),
    controlled: bool,
) {
    // Arrange
    let expected = expected();

    // Act
    let (actual, peak) = evaluate();

    // Assert
    assert_eq!(actual, expected);
    if controlled {
        assert!(peak.is_some_and(|bytes| bytes > 0), "query memory was used");
    } else {
        assert_eq!(peak, None);
    }
}

pub(super) fn expected_numeric(rows: usize) -> Vec<(usize, String)> {
    (0..rows)
        .filter_map(|ordinal| {
            let projected = match ordinal % 8 {
                2 => "125.25",
                3 | 7 => "-125.25",
                6 => "49",
                _ => return None,
            };
            Some((ordinal, projected.to_owned()))
        })
        .collect()
}

pub(super) fn expected_json(rows: usize) -> Vec<(usize, String)> {
    (0..rows)
        .filter_map(|ordinal| {
            let projected = match ordinal % 4 {
                0 => r#""direct""#,
                1 => r#""scaled""#,
                _ => return None,
            };
            Some((ordinal, projected.to_owned()))
        })
        .collect()
}

pub(super) fn expected_groups(groups: usize) -> Vec<(usize, usize)> {
    (0..groups).map(|group| (group, 8)).collect()
}

pub(super) fn expected_temporal(rows: usize) -> Vec<usize> {
    (0..rows).filter(|ordinal| ordinal % 4 < 2).collect()
}
