//! One directory per proven unique equality, owned by a single execution attempt.

use crate::sql::numeric_comparison::NumericComparisonDomain;
use crate::types::semantic_index::KeyedMap;
use cassie_runtime::accounted::Accounted;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::owned::try_reserve_vec;
use cassie_runtime::CassieError;

use super::{
    reserve_probe_key, visit_index, BatchRow, Probe, QueryError, Seek, SourceExecutionEnv, Value,
};

#[cfg(test)]
#[path = "probe_tests.rs"]
mod tests;

pub(super) enum Outcome {
    Miss,
    Rejected,
    Matched(BatchRow),
}

pub(super) type Directory = Option<KeyedMap<i64, Outcome>>;

/// Slots follow probe order, so aliases and predicate sets never share results.
pub(super) fn directories(
    env: &SourceExecutionEnv<'_>,
    probes: &[Probe<'_>],
    admission: &QueryMemoryReservation,
) -> Result<Accounted<Vec<Directory>>, CassieError> {
    #[cfg(test)]
    let _pressure =
        super::control_tests::at(env.controls, super::control_tests::Step::Directories)?;
    let (mut slots, memory) = try_reserve_vec(probes.len(), admission)?;
    for probe in probes {
        slots.push(if probe.unique_key() {
            Some(KeyedMap::new(Some(env.controls))?)
        } else {
            None
        });
    }
    Ok(Accounted::from_admitted(slots, memory))
}

pub(super) fn single_unique_key(index: &super::IndexMeta) -> bool {
    index.unique
        && (index.fields.len() == 1 || (index.fields.is_empty() && !index.field.is_empty()))
}

impl Probe<'_> {
    pub(super) fn unique_key(&self) -> bool {
        // Binding already proved a matching leading integer field on a plain
        // scalar index. The pinned locator verified that exact definition.
        // Legacy single-field descriptors keep the key in `field` alone.
        single_unique_key(&self.index)
    }

    /// Return only physical index entries read. A replay re-enters the
    /// caller's charged combination and remaining probes with the new left row.
    pub(super) fn visit(
        &self,
        env: &SourceExecutionEnv<'_>,
        key: i64,
        suffix: Option<i64>,
        directory: Option<&mut KeyedMap<i64, Outcome>>,
        mut visit: impl FnMut(&BatchRow) -> Result<(), QueryError>,
    ) -> Result<usize, QueryError> {
        if let Some(outcome) = directory.as_deref().and_then(|map| map.get(&key)) {
            #[cfg(test)]
            let _pressure =
                super::control_tests::at(env.controls, super::control_tests::Step::Reuse(key))?;
            env.controls.check_canceled()?;
            if let Outcome::Matched(row) = outcome {
                visit(row)?;
            }
            return Ok(0);
        }

        let mut observed = None;
        let entries = visit_index(
            env,
            &self.relation,
            (&self.index, &self.prepared),
            suffix.map_or(Seek::Equality(key), |value| Seek::Pair(key, value)),
            |row, accepted| {
                if !accepted && directory.is_none() {
                    return Ok(());
                }
                let _right_key =
                    reserve_probe_key(env, &row, self.right, NumericComparisonDomain::Exact)?;
                let outcome = single_hit(row, self.right, key, accepted);
                if let Some(Outcome::Matched(right)) = &outcome {
                    visit(right)?;
                }
                if directory.is_some() {
                    observed = outcome;
                }
                Ok(())
            },
        )?;
        if let (Some(map), Some(outcome)) = (directory, complete(entries, observed)) {
            #[cfg(test)]
            let _pressure =
                super::control_tests::at(env.controls, super::control_tests::Step::Remember(key))?;
            env.controls.check_canceled()?;
            map.insert(key, outcome)?;
        }
        Ok(entries)
    }
}

pub(super) fn single_hit(row: BatchRow, column: &str, key: i64, accepted: bool) -> Option<Outcome> {
    // Only the authoritative row can establish either kind of hit.
    if !matches!(row.get(column), Some(Value::Int64(value)) if *value == key) {
        return None;
    }
    Some(if accepted {
        Outcome::Matched(row)
    } else {
        Outcome::Rejected
    })
}

fn complete(entries: usize, observed: Option<Outcome>) -> Option<Outcome> {
    match entries {
        0 => Some(Outcome::Miss),
        1 => observed,
        // Visit all original matches, but never retain ambiguous probes.
        _ => None,
    }
}
