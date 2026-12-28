//! Optional statement-local inputs. Never retain evaluated results, search
//! state, failed preparations or caller controls.

use std::{
    mem::size_of,
    sync::{Arc, Weak},
};

use cassie_core::types::extended::{
    temporal::{functions::zone_named, zone::Zone, TemporalSession},
    TypeInputError,
};
use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};
use regex_automata::MatchKind;

use crate::regex::{bounded::Program, compiler::RegexOptions};

const MAX_ENTRIES: usize = 64;
const MAX_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pattern {
    pub options: RegexOptions,
    pub mode: MatchKind,
}

enum Prepared {
    Pattern(Pattern, Arc<Program>),
    Zone(Weak<TemporalSession>, Arc<SharedZone>),
}

struct Entry {
    name: String,
    value: Prepared,
    _memory: QueryMemoryReservation,
}

struct Cache {
    entries: Vec<Entry>,
    bytes: usize,
}

fn limit(controls: &QueryExecutionControls) -> usize {
    MAX_BYTES.min(controls.query_memory_budget_bytes / 8)
}

fn directory_bytes() -> usize {
    size_of::<Cache>() + MAX_ENTRIES * size_of::<Entry>()
}

fn lookup<T>(
    controls: &QueryExecutionControls,
    name: &str,
    find: impl Fn(&Prepared) -> Option<T>,
) -> Option<T> {
    if limit(controls) < directory_bytes() {
        return None;
    }
    controls.with_prepared_inputs(|slot| {
        let cache = slot.as_ref()?.downcast_ref::<Cache>()?;
        cache
            .entries
            .iter()
            .filter(|entry| entry.name == name)
            .find_map(|entry| find(&entry.value))
    })
}

fn retain(
    controls: &QueryExecutionControls,
    name: &str,
    backing: usize,
    attached: usize,
    build: impl FnOnce() -> Prepared,
) {
    let cap = limit(controls);
    let Some(bytes) = name.len().checked_add(backing) else {
        return;
    };
    let Some(initial) = bytes.checked_add(directory_bytes()) else {
        return;
    };
    if initial > cap {
        return;
    }
    let free = controls.with_prepared_inputs(|slot| match slot {
        None => Some(directory_bytes()),
        Some(state) => {
            let cache = state.downcast_ref::<Cache>()?;
            (cache.entries.len() < MAX_ENTRIES && bytes <= cap.saturating_sub(cache.bytes))
                .then_some(0)
        }
    });
    let Some(directory) = free else { return };
    // The program already owns its NFA reservation. Reserve the new key
    // and directory outside the slot lock, before allocating either.
    let Ok(memory) = controls.reserve_query_memory(bytes + directory - attached) else {
        return;
    };
    controls.with_prepared_inputs(|slot| {
        if slot.is_none() {
            // Admitting the key may itself have reclaimed the directory.
            // Only recreate it if this reservation included its capacity.
            if directory == 0 {
                return;
            }
            *slot = Some(Box::new(Cache {
                entries: Vec::with_capacity(MAX_ENTRIES),
                bytes: directory_bytes(),
            }));
        }
        let Some(cache) = slot
            .as_mut()
            .and_then(|state| state.downcast_mut::<Cache>())
        else {
            return;
        };
        if cache.entries.len() == MAX_ENTRIES || bytes > cap.saturating_sub(cache.bytes) {
            return;
        }
        let value = build();
        if cache
            .entries
            .iter()
            .any(|entry| entry.name == name && entry.value.matches(&value))
        {
            return;
        }
        cache.entries.push(Entry {
            name: name.to_owned(),
            value,
            _memory: memory,
        });
        cache.bytes += bytes;
    });
}

impl Prepared {
    fn matches(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Pattern(a, _), Self::Pattern(b, _)) => a == b,
            (Self::Zone(a, _), Self::Zone(b, _)) => Weak::ptr_eq(a, b),
            _ => false,
        }
    }
}

pub(crate) fn pattern(
    controls: &QueryExecutionControls,
    name: &str,
    key: Pattern,
) -> Option<Arc<Program>> {
    lookup(controls, name, |value| match value {
        Prepared::Pattern(k, program) if *k == key => Some(Arc::clone(program)),
        _ => None,
    })
}

pub(crate) fn retain_pattern(
    controls: &QueryExecutionControls,
    name: &str,
    key: Pattern,
    program: &Arc<Program>,
) {
    let bytes = program.bytes();
    retain(controls, name, bytes, bytes, || {
        Prepared::Pattern(key, Arc::clone(program))
    });
}

/// An evaluation borrows a prepared zone or owns an ordinary resolution.
#[doc(hidden)]
pub enum ResolvedZone {
    Direct(Zone),
    Shared(Arc<SharedZone>),
}

/// A live evaluation can outlast eviction of the directory entry.
#[doc(hidden)]
pub struct SharedZone {
    zone: Zone,
    _memory: QueryMemoryReservation,
}

impl std::ops::Deref for ResolvedZone {
    type Target = Zone;

    fn deref(&self) -> &Zone {
        match self {
            Self::Direct(zone) => zone,
            Self::Shared(zone) => &zone.zone,
        }
    }
}

#[cfg(test)]
thread_local! {
    static ZONE_RESOLUTIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Only reuse a bundled zone with the exact session that resolved its name.
/// Abbreviations and POSIX rules can depend on other statement settings.
///
/// # Errors
/// Returns the ordinary time zone input error if resolution fails.
#[doc(hidden)]
pub fn named_zone(
    name: &str,
    session: &TemporalSession,
    controls: Option<&QueryExecutionControls>,
) -> Result<ResolvedZone, TypeInputError> {
    let Some(controls) = controls else {
        return zone_named(name, session).map(ResolvedZone::Direct);
    };
    let Some(installed) = controls
        .temporal_session()
        .filter(|active| std::ptr::eq(active.as_ref(), session))
    else {
        return zone_named(name, session).map(ResolvedZone::Direct);
    };
    let identity = Arc::downgrade(&installed);
    if let Some(zone) = lookup(controls, name, |value| match value {
        Prepared::Zone(owner, zone) if Weak::ptr_eq(owner, &identity) => Some(Arc::clone(zone)),
        _ => None,
    }) {
        return Ok(ResolvedZone::Shared(zone));
    }
    #[cfg(test)]
    ZONE_RESOLUTIONS.set(ZONE_RESOLUTIONS.get() + 1);
    let zone = zone_named(name, session)?;
    let Some(bytes) = zone
        .bundled_retained_bytes()
        .and_then(|bytes| bytes.checked_add(size_of::<QueryMemoryReservation>()))
    else {
        return Ok(ResolvedZone::Direct(zone));
    };
    if bytes > limit(controls).saturating_sub(directory_bytes()) {
        return Ok(ResolvedZone::Direct(zone));
    }
    let Ok(memory) = controls.reserve_query_memory(bytes) else {
        return Ok(ResolvedZone::Direct(zone));
    };
    let mut direct = Some(zone);
    let mut shared = None;
    retain(controls, name, bytes, bytes, || {
        let zone = Arc::new(SharedZone {
            zone: direct.take().expect("one zone preparation"),
            _memory: memory,
        });
        shared = Some(Arc::clone(&zone));
        Prepared::Zone(identity, zone)
    });
    Ok(match shared {
        Some(zone) => ResolvedZone::Shared(zone),
        None => ResolvedZone::Direct(direct.expect("ordinary zone resolution")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cassie_runtime::controls::ExecutionSettings;
    use std::time::Instant;

    /// Refs #2054.
    #[test]
    fn should_resolve_a_named_zone_once_for_each_installed_session() {
        // Arrange
        let controls = QueryExecutionControls::from_limits(
            ExecutionSettings {
                query_memory_budget_bytes: 8 * 1024 * 1024,
                ..ExecutionSettings::default()
            },
            Instant::now(),
        );
        let memory = controls.request_memory().clone();
        let first = Arc::new(TemporalSession::default());
        controls.install_temporal_session(Arc::clone(&first), false);
        let before = ZONE_RESOLUTIONS.get();
        let name = "America/New_York";

        // Act
        for day in 0..100 {
            let zone = named_zone(name, &first, Some(&controls)).expect("bundled zone");
            let timestamp = (day + 7300) * 86_400_000_000_i64;
            let expected = zone_named(name, &first).unwrap().offset_at(timestamp);
            assert_eq!(zone.offset_at(timestamp), expected);
        }
        let count = ZONE_RESOLUTIONS.get() - before;
        let second = Arc::new(TemporalSession::default());
        controls.install_temporal_session(Arc::clone(&second), false);
        let other = named_zone(name, &second, Some(&controls)).unwrap();
        let invalid = named_zone("Invalid/Zone", &second, Some(&controls));

        // Assert
        assert_eq!(count, 1);
        assert_eq!(ZONE_RESOLUTIONS.get() - before, 3);
        assert_eq!(other.name(), name);
        assert!(invalid.is_err());
        assert!((1..=MAX_BYTES).contains(&memory.current_bytes()));
        drop(controls);
        assert!(memory.current_bytes() > 0);
        assert_eq!(other.name(), name);
        drop(other);
        assert_eq!(memory.current_bytes(), 0);
    }

    /// Refs #2054.
    #[test]
    fn should_stop_retaining_inputs_at_the_combined_entry_limit() {
        // Arrange
        let controls = QueryExecutionControls::from_limits(
            ExecutionSettings {
                query_memory_budget_bytes: 8 * 1024 * 1024,
                ..ExecutionSettings::default()
            },
            Instant::now(),
        );
        let session = Arc::new(TemporalSession::default());
        controls.install_temporal_session(Arc::clone(&session), false);
        let before = crate::regex::compiler::native_builds();
        let name = "America/New_York";

        // Act
        let zone = named_zone(name, &session, Some(&controls)).unwrap();
        for index in 1..MAX_ENTRIES {
            let pattern = index.to_string();
            crate::regex::compiler::compile(&pattern, "", Some(&controls)).unwrap();
        }
        let retained = controls.current_query_memory_bytes();
        for _ in 0..2 {
            crate::regex::compiler::compile("new", "", Some(&controls)).unwrap();
            crate::regex::compiler::compile("1", "", Some(&controls)).unwrap();
        }

        // Assert
        assert_eq!(zone.name(), name);
        assert_eq!(
            crate::regex::compiler::native_builds() - before,
            MAX_ENTRIES + 1
        );
        assert_eq!(controls.current_query_memory_bytes(), retained);
        assert!(retained <= MAX_BYTES);
    }

    /// Refs #2054.
    #[test]
    fn should_skip_insertion_if_the_key_reservation_reclaims_the_directory() {
        // Arrange
        let budget = 8 * 1024 * 1024;
        let controls = QueryExecutionControls::from_limits(
            ExecutionSettings {
                query_memory_budget_bytes: budget,
                ..ExecutionSettings::default()
            },
            Instant::now(),
        );
        let compiled = crate::regex::compiler::compile("a", "", Some(&controls)).unwrap();
        let pressure = controls
            .reserve_query_memory(budget - controls.current_query_memory_bytes() - 1)
            .unwrap();

        // Act
        retain(&controls, "other", 0, 0, || {
            panic!("the directory no longer has a reservation")
        });
        let empty = controls.with_prepared_inputs(|slot| slot.is_none());
        drop(pressure);
        drop(compiled);

        // Assert
        assert!(empty);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}
