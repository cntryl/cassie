use std::collections::HashMap;
use std::hash::BuildHasher;

use cassie_core::catalog::scope::name_matches;

/// Returns the unique stored name matching `requested`, or `None` if missing or ambiguous.
#[must_use]
pub fn stored_name<V, S: BuildHasher>(
    entries: &HashMap<String, V, S>,
    requested: &str,
    eligible: impl Fn(&V) -> bool,
) -> Option<String> {
    let mut matches = matching_names(entries, requested, eligible);
    (matches.len() == 1).then(|| matches.remove(0))
}

/// Returns matching stored names in sorted order, preferring an exact eligible key.
#[must_use]
pub fn matching_names<V, S: BuildHasher>(
    entries: &HashMap<String, V, S>,
    requested: &str,
    eligible: impl Fn(&V) -> bool,
) -> Vec<String> {
    if entries.get(requested).is_some_and(&eligible) {
        return vec![requested.to_owned()];
    }
    let mut matches = entries
        .iter()
        .filter(|(stored, value)| eligible(value) && name_matches(stored, requested))
        .map(|(stored, _)| stored.clone())
        .collect::<Vec<_>>();
    matches.sort();
    matches
}
