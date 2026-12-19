//! Interruptible map operations used while capturing catalog snapshots.

use std::collections::HashMap;
use std::hash::{BuildHasher, Hash};

use cassie_core::catalog::scope::{parse_name, ParsedName};
use cassie_core::request::accounted::retained;

use super::{ExactMetadataEq, HeapBytes, SnapshotControls};

/// Whether a stored relation or namespace name may belong to `database`.
///
/// Unscoped names remain possible dependencies of every database. Quoted
/// qualified names are parsed so dots and case inside quoted identifiers keep
/// their identifier meaning.
#[must_use]
#[doc(hidden)]
pub fn name_may_belong_to(name: &str, database: &str, namespace: bool) -> bool {
    if !name.contains('"') {
        let Some((owner, rest)) = name.split_once('.') else {
            return true;
        };
        if rest.contains('.') != namespace {
            return owner
                .bytes()
                .map(|byte| byte.to_ascii_lowercase())
                .eq(database.bytes());
        }
        return true;
    }
    match parse_name(name) {
        Ok(ParsedName::DatabaseQualified {
            database: owner, ..
        }) if !namespace => owner == database,
        Ok(ParsedName::SchemaQualified { schema: owner, .. }) if namespace => owner == database,
        // Unscoped or otherwise unowned keys remain possible dependencies.
        _ => true,
    }
}

/// Compares the selected entries of two maps, including removals.
///
/// # Errors
/// Returns the caller's interruption or metadata-comparison error.
#[doc(hidden)]
pub fn matches_map<V, C, BeforeHasher, AfterHasher>(
    before: &HashMap<String, V, BeforeHasher>,
    after: &HashMap<String, V, AfterHasher>,
    include: impl Fn(&str, &V) -> bool,
    equal: impl Fn(&V, &V, &C) -> Result<bool, C::Error>,
    controls: &C,
) -> Result<bool, C::Error>
where
    C: SnapshotControls,
    BeforeHasher: BuildHasher,
    AfterHasher: BuildHasher,
{
    for (key, record) in before {
        controls.check_interruption()?;
        if include(key, record) {
            let Some(latest) = after.get(key) else {
                return Ok(false);
            };
            if !equal(record, latest, controls)? {
                return Ok(false);
            }
        }
    }
    for (key, record) in after {
        controls.check_interruption()?;
        if include(key, record) && !before.contains_key(key) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Clones the entries selected for a scoped transaction snapshot.
#[must_use]
#[doc(hidden)]
pub fn filtered_map<V: Clone, SourceHasher: BuildHasher>(
    source: &HashMap<String, V, SourceHasher>,
    include: impl Fn(&str, &V) -> bool,
) -> HashMap<String, V> {
    source
        .iter()
        .filter(|(key, value)| include(key, value))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// Replaces only entries selected for a scoped transaction publication.
#[doc(hidden)]
pub fn replace_map<V: Clone, LiveHasher: BuildHasher, StagedHasher: BuildHasher>(
    live: &mut HashMap<String, V, LiveHasher>,
    staged: &HashMap<String, V, StagedHasher>,
    include: impl Fn(&str, &V) -> bool,
) {
    live.retain(|key, value| !include(key, value));
    live.extend(
        staged
            .iter()
            .filter(|(key, value)| include(key, value))
            .map(|(key, value)| (key.clone(), value.clone())),
    );
}

/// Compares a sequence definition while ignoring its live, nontransactional cursor.
///
/// # Errors
/// Returns the caller's interruption or metadata-comparison error.
#[doc(hidden)]
pub fn sequence_definition_exact_eq<C: SnapshotControls>(
    left: &cassie_core::catalog::SequenceMeta,
    right: &cassie_core::catalog::SequenceMeta,
    controls: &C,
) -> Result<bool, C::Error> {
    Ok(left.name.exact_eq(&right.name, controls)?
        && left.data_type.exact_eq(&right.data_type, controls)?
        && left.start_value.exact_eq(&right.start_value, controls)?
        && left.increment_by.exact_eq(&right.increment_by, controls)?
        && left.min_value.exact_eq(&right.min_value, controls)?
        && left.max_value.exact_eq(&right.max_value, controls)?
        && left.cache.exact_eq(&right.cache, controls)?
        && left.cycle.exact_eq(&right.cycle, controls)?
        && left.owned_by.exact_eq(&right.owned_by, controls)?
        && left.persistence.exact_eq(&right.persistence, controls)?
        && left.object_id.exact_eq(&right.object_id, controls)?)
}

/// Compares sequence definitions without treating live cursor advances as DDL.
///
/// # Errors
/// Returns the caller's interruption or metadata-comparison error.
#[doc(hidden)]
pub fn sequence_definitions_exact_eq<C, LeftHasher, RightHasher>(
    left: &HashMap<String, cassie_core::catalog::SequenceMeta, LeftHasher>,
    right: &HashMap<String, cassie_core::catalog::SequenceMeta, RightHasher>,
    controls: &C,
) -> Result<bool, C::Error>
where
    C: SnapshotControls,
    LeftHasher: BuildHasher,
    RightHasher: BuildHasher,
{
    if left.len() != right.len() {
        return Ok(false);
    }
    for (index, (name, sequence)) in left.iter().enumerate() {
        if index % 128 == 0 {
            controls.check_interruption()?;
        }
        let Some(other) = right.get(name) else {
            return Ok(false);
        };
        if !sequence_definition_exact_eq(sequence, other, controls)? {
            return Ok(false);
        }
    }
    controls.check_interruption()?;
    Ok(true)
}

/// Clones a full map while checking the caller's interruption boundary.
///
/// # Errors
/// Returns the caller's interruption error.
#[doc(hidden)]
pub fn clone_map<K, V, C, SourceHasher>(
    source: &HashMap<K, V, SourceHasher>,
    controls: &C,
    mut after_clone: impl FnMut(),
) -> Result<HashMap<K, V>, C::Error>
where
    K: Clone + Eq + Hash,
    V: Clone,
    C: SnapshotControls,
    SourceHasher: BuildHasher,
{
    controls.check_interruption()?;
    let mut target = HashMap::with_capacity(source.capacity());
    for (key, value) in source {
        controls.check_interruption()?;
        target.insert(key.clone(), value.clone());
    }
    after_clone();
    controls.check_interruption()?;
    Ok(target)
}

fn selected_value<'a, V, C: SnapshotControls>(
    initial: Option<&'a V>,
    base: Option<&V>,
    staged: Option<&'a V>,
    controls: &C,
) -> Result<Option<&'a V>, C::Error>
where
    V: ExactMetadataEq<C>,
{
    controls.check_interruption()?;
    match (base, staged) {
        (Some(_), None) => Ok(None),
        (None, Some(value)) => Ok(Some(value)),
        (Some(before), Some(after)) if !before.exact_eq(after, controls)? => Ok(Some(after)),
        _ => Ok(initial),
    }
}

fn visit_delta<V, C, InitialHasher, BaseHasher, StagedHasher>(
    initial: &HashMap<String, V, InitialHasher>,
    base: &HashMap<String, V, BaseHasher>,
    staged: &HashMap<String, V, StagedHasher>,
    controls: &C,
    mut visit: impl FnMut(&String, &V) -> Result<(), C::Error>,
) -> Result<(), C::Error>
where
    V: ExactMetadataEq<C>,
    C: SnapshotControls,
    InitialHasher: BuildHasher,
    BaseHasher: BuildHasher,
    StagedHasher: BuildHasher,
{
    for (key, value) in initial {
        if let Some(selected) =
            selected_value(Some(value), base.get(key), staged.get(key), controls)?
        {
            visit(key, selected)?;
        }
    }
    for (key, value) in staged {
        controls.check_interruption()?;
        if !initial.contains_key(key) {
            if let Some(selected) = selected_value(None, base.get(key), Some(value), controls)? {
                visit(key, selected)?;
            }
        }
    }
    Ok(())
}

/// Measures the retained backing of a composed catalog map before copying it.
///
/// # Errors
/// Returns the caller's interruption or accounting error.
#[doc(hidden)]
pub fn delta_map_bytes<V, C, InitialHasher, BaseHasher, StagedHasher>(
    initial: &HashMap<String, V, InitialHasher>,
    base: &HashMap<String, V, BaseHasher>,
    staged: &HashMap<String, V, StagedHasher>,
    controls: &C,
) -> Result<usize, C::Error>
where
    V: HeapBytes<C> + ExactMetadataEq<C>,
    C: SnapshotControls,
    InitialHasher: BuildHasher,
    BaseHasher: BuildHasher,
    StagedHasher: BuildHasher,
{
    let mut entries = 0;
    let mut backing = 0;
    visit_delta(initial, base, staged, controls, |key, value| {
        entries = retained::add(entries, 1)?;
        backing = retained::add(
            retained::add(backing, key.heap_bytes(controls)?)?,
            value.heap_bytes(controls)?,
        )?;
        Ok(())
    })?;
    Ok(retained::add(
        retained::hash_table_bytes::<(String, V)>(entries)?,
        backing,
    )?)
}

/// Creates one delta map after counting its output entries.
///
/// # Errors
/// Returns the caller's interruption or allocation error.
#[doc(hidden)]
pub fn clone_delta_map<V, C, InitialHasher, BaseHasher, StagedHasher>(
    initial: &HashMap<String, V, InitialHasher>,
    base: &HashMap<String, V, BaseHasher>,
    staged: &HashMap<String, V, StagedHasher>,
    controls: &C,
    mut after_clone: impl FnMut(),
) -> Result<HashMap<String, V>, C::Error>
where
    V: Clone + ExactMetadataEq<C>,
    C: SnapshotControls,
    InitialHasher: BuildHasher,
    BaseHasher: BuildHasher,
    StagedHasher: BuildHasher,
{
    let mut entries = 0;
    visit_delta(initial, base, staged, controls, |_, _| {
        entries = retained::add(entries, 1)?;
        Ok(())
    })?;
    let mut target = HashMap::new();
    target
        .try_reserve(entries)
        .map_err(|error| controls.delta_map_allocation_error(error))?;
    visit_delta(initial, base, staged, controls, |key, value| {
        controls.check_interruption()?;
        target.insert(key.clone(), value.clone());
        Ok(())
    })?;
    after_clone();
    controls.check_interruption()?;
    Ok(target)
}
