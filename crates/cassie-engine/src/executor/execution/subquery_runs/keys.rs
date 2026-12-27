//! Values by the keys that SQL compares.

use std::collections::hash_map::{HashMap, RandomState};
use std::hash::BuildHasher;

use crate::executor::semantic::SemanticKey;

/// A `SemanticKey` caches its text and so cannot be the key of a `HashMap`.
/// The entries are found by its hash instead.
pub(in crate::executor::execution) struct ByHash<T> {
    state: RandomState,
    last: HashMap<u64, usize>,
    entries: Vec<Entry<T>>,
}

struct Entry<T> {
    key: SemanticKey,
    value: T,
    /// The entry before this one with the same hash.
    previous: Option<usize>,
}

impl<T> ByHash<T> {
    pub(in crate::executor::execution) fn new() -> Self {
        Self {
            state: RandomState::new(),
            last: HashMap::new(),
            entries: Vec::new(),
        }
    }

    pub(in crate::executor::execution) fn get(&self, key: &SemanticKey) -> Option<&T> {
        self.position(self.state.hash_one(key), key)
            .map(|position| &self.entries[position].value)
    }

    pub(in crate::executor::execution) fn get_or_insert(
        &mut self,
        key: SemanticKey,
        value: impl FnOnce() -> T,
    ) -> &mut T {
        let hash = self.state.hash_one(&key);
        let position = self.position(hash, &key).unwrap_or_else(|| {
            let position = self.entries.len();
            self.entries.push(Entry {
                key,
                value: value(),
                previous: self.last.insert(hash, position),
            });
            position
        });
        &mut self.entries[position].value
    }

    pub(super) fn values(&self) -> impl Iterator<Item = &T> {
        self.entries.iter().map(|entry| &entry.value)
    }

    pub(super) fn map<U>(self, mut change: impl FnMut(T) -> U) -> ByHash<U> {
        ByHash {
            state: self.state,
            last: self.last,
            entries: self
                .entries
                .into_iter()
                .map(|entry| Entry {
                    key: entry.key,
                    value: change(entry.value),
                    previous: entry.previous,
                })
                .collect(),
        }
    }

    fn position(&self, hash: u64, key: &SemanticKey) -> Option<usize> {
        let mut next = self.last.get(&hash).copied();
        while let Some(position) = next {
            let entry = &self.entries[position];
            if entry.key == *key {
                return Some(position);
            }
            next = entry.previous;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::semantic::SemanticValue;
    use crate::types::Value;

    fn key(value: &str) -> SemanticKey {
        SemanticKey::from_semantic_values(vec![SemanticValue::from_value(&Value::String(
            value.into(),
        ))])
    }

    #[test]
    fn should_find_each_value_by_its_key() {
        // Arrange
        let mut counts = ByHash::new();

        // Act
        for text in ["a", "b", "a", "c", "a"] {
            *counts.get_or_insert(key(text), || 0) += 1;
        }
        let doubled = counts.map(|count| count * 2);

        // Assert
        let found = ["a", "b", "c", "d"].map(|text| doubled.get(&key(text)).copied());
        assert_eq!(found, [Some(6), Some(2), Some(2), None]);
        assert_eq!(doubled.values().sum::<i32>(), 10);
    }

    #[test]
    fn should_tell_keys_with_the_same_hash_apart() {
        // Arrange
        let mut values = ByHash::new();
        for text in ["a", "b", "c"] {
            values.get_or_insert(key(text), || text);
        }
        let hash = values.state.hash_one(key("a"));

        // Act
        values.last.insert(hash, 2);
        values.entries[2].previous = Some(1);
        values.entries[1].previous = Some(0);

        // Assert
        assert_eq!(values.get(&key("a")), Some(&"a"));
        assert_eq!(values.position(hash, &key("b")), Some(1));
        assert_eq!(values.position(hash, &key("d")), None);
    }
}
