//! Saturating counter adjustments, wall-clock reads, and recency ordering for bounded caches.

use std::collections::VecDeque;

/// Applies a signed delta to an unsigned counter, saturating at both bounds.
pub fn adjust_signed(value: &mut u64, delta: isize) {
    if delta.is_negative() {
        *value = value.saturating_sub(u64::try_from(delta.unsigned_abs()).unwrap_or(u64::MAX));
    } else {
        *value = value.saturating_add(u64::try_from(delta).unwrap_or(u64::MAX));
    }
}

/// Milliseconds since the Unix epoch, or zero when the clock precedes it.
#[must_use]
pub fn current_time_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| {
            u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
        })
}

/// Moves `key` to the most-recent end of `order`, inserting it when absent.
///
/// `order` holds each key at most once, and a hot key is usually at or near
/// the recent end, so the search starts there: touching the newest key
/// compares once and moves nothing.
pub fn touch<K: PartialEq + Clone>(order: &mut VecDeque<K>, key: &K) {
    if order.back() == Some(key) {
        return;
    }
    if let Some(position) = order.iter().rposition(|entry| entry == key) {
        order.remove(position);
    }
    order.push_back(key.clone());
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::{adjust_signed, touch};

    #[test]
    fn should_saturate_signed_adjustments_at_both_bounds() {
        // Arrange
        let mut value = 3_u64;

        // Act
        adjust_signed(&mut value, -10);
        let floor = value;
        adjust_signed(&mut value, 7);

        // Assert
        assert_eq!(floor, 0);
        assert_eq!(value, 7);
    }

    #[test]
    fn should_move_a_touched_key_to_the_most_recent_end() {
        // Arrange
        let mut order = VecDeque::from(vec!["a", "b", "c"]);

        // Act
        touch(&mut order, &"a");
        touch(&mut order, &"z");

        // Assert
        assert_eq!(order, VecDeque::from(vec!["b", "c", "a", "z"]));
    }

    #[derive(Clone)]
    struct CountedKey(&'static str, std::rc::Rc<std::cell::Cell<usize>>);

    impl PartialEq for CountedKey {
        fn eq(&self, other: &Self) -> bool {
            self.1.set(self.1.get() + 1);
            self.0 == other.0
        }
    }

    #[test]
    fn should_leave_the_newest_key_in_place_after_one_comparison() {
        // Arrange
        let comparisons = std::rc::Rc::new(std::cell::Cell::new(0));
        let key = |name| CountedKey(name, comparisons.clone());
        let mut order: VecDeque<CountedKey> = ["a", "b", "c", "d"].into_iter().map(key).collect();

        // Act
        touch(&mut order, &key("d"));

        // Assert
        assert_eq!(comparisons.get(), 1);
        let names: Vec<_> = order.iter().map(|entry| entry.0).collect();
        assert_eq!(names, ["a", "b", "c", "d"]);
    }

    #[test]
    fn should_search_from_the_recent_end_when_moving_a_recent_key() {
        // Arrange
        let comparisons = std::rc::Rc::new(std::cell::Cell::new(0));
        let key = |name| CountedKey(name, comparisons.clone());
        let mut order: VecDeque<CountedKey> =
            ["a", "b", "c", "d", "e"].into_iter().map(key).collect();

        // Act
        touch(&mut order, &key("d"));

        // Assert
        assert_eq!(comparisons.get(), 3);
        let names: Vec<_> = order.iter().map(|entry| entry.0).collect();
        assert_eq!(names, ["a", "b", "c", "e", "d"]);
    }
}
