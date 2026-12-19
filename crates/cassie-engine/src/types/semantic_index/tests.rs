use super::KeyedMap;
use crate::config::CassieRuntimeLimits;
use cassie_runtime::controls::QueryExecutionControls;
use std::hash::{Hash, Hasher};

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Collision(u8);
impl Hash for Collision {
    fn hash<H: Hasher>(&self, state: &mut H) {
        0_u8.hash(state);
    }
}

#[test]
fn should_preserve_ordered_output_for_colliding_semantic_records() {
    // Arrange
    let controls = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits::default(),
        std::time::Instant::now(),
    );
    let mut records = KeyedMap::new(Some(&controls)).expect("index admission");

    // Act
    records.insert(Collision(2), "two").expect("second record");
    records.insert(Collision(1), "one").expect("first record");
    let first = records.get(&Collision(1)).copied();
    let second = records.get(&Collision(2)).copied();
    let replacement = records
        .insert(Collision(1), "changed")
        .expect("exact duplicate");
    let entries = records.into_sorted_entries().expect("ordered drain");
    let retained = controls.current_query_memory_bytes();
    let values = entries
        .into_iter()
        .map(|(key, value)| (key.0, value))
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(first, Some("one"));
    assert_eq!(second, Some("two"));
    assert_eq!(replacement, Some("one"));
    assert_eq!(values, vec![(1, "changed"), (2, "two")]);
    assert!(retained > 0);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_retain_a_jsonb_record_lease_until_the_last_index_owner_retires() {
    // Arrange
    let controls = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits::default(),
        std::time::Instant::now(),
    );
    let key =
        crate::types::semantic::JsonbKey::from_text("1.0", Some(&controls)).expect("leased key");
    let equivalent = crate::types::semantic::JsonbKey::from_text("1.00", None).expect("lookup key");
    let mut records = KeyedMap::new(Some(&controls)).expect("index admission");

    // Act
    records
        .insert(key.clone(), 7)
        .expect("retain key in value record");
    drop(key);
    let lookup = records.get(&equivalent).copied();
    let retained = controls.current_query_memory_bytes();
    drop(records);

    // Assert
    assert_eq!(lookup, Some(7));
    assert!(retained > 0);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_reject_index_growth_before_retaining_a_partial_record() {
    // Arrange
    let limits = CassieRuntimeLimits {
        query_memory_budget_bytes: 1,
        ..CassieRuntimeLimits::default()
    };
    let controls = QueryExecutionControls::from_limits(&limits, std::time::Instant::now());
    let mut records = KeyedMap::new(Some(&controls)).expect("empty index");

    // Act
    let result = records.insert(Collision(1), "one");
    let length = records.len();
    drop(records);

    // Assert
    assert!(matches!(
        result,
        Err(cassie_runtime::CassieError::ResourceLimit(_))
    ));
    assert_eq!(length, 0);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_preadmit_the_entire_collision_build_at_the_exact_limit() {
    // Arrange
    let required = KeyedMap::<Collision, u8>::build_storage_bytes(3).expect("build bound");
    let mut outcomes = Vec::new();

    // Act
    for budget in [required - 1, required] {
        let limits = CassieRuntimeLimits {
            query_memory_budget_bytes: budget,
            ..CassieRuntimeLimits::default()
        };
        let controls = QueryExecutionControls::from_limits(&limits, std::time::Instant::now());
        let result = KeyedMap::with_prepaid_capacity(&controls, 3).and_then(|mut records| {
            for key in 0..3 {
                records.insert(Collision(key), key)?;
            }
            assert_eq!(records.get(&Collision(2)), Some(&2));
            assert!(records.insert(Collision(3), 3).is_err());
            assert_eq!(records.insert(Collision(1), 7)?, Some(1));
            Ok(records.len())
        });
        outcomes.push((
            result,
            controls.peak_query_memory_bytes(),
            controls.current_query_memory_bytes(),
        ));
    }

    // Assert
    assert!(matches!(
        &outcomes[0].0,
        Err(cassie_runtime::CassieError::ResourceLimit(_))
    ));
    assert_eq!(outcomes[0].1, 0);
    assert_eq!(outcomes[1].0.as_ref().expect("exact admission"), &3);
    assert_eq!(outcomes[1].1, required);
    assert!(outcomes.iter().all(|(_, _, retired)| *retired == 0));
}

#[derive(PartialEq, Eq)]
struct ProbeKey {
    value: usize,
    collide: bool,
}
impl Hash for ProbeKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        if self.collide {
            0_usize.hash(state);
        } else {
            self.value.hash(state);
        }
    }
}

#[test]
fn should_cover_observed_prepaid_arena_capacity() {
    // Arrange
    for count in [0_usize, 1, 2, 3, 4, 7, 8, 9, 16, 17] {
        for collide in [false, true] {
            let required =
                KeyedMap::<ProbeKey, usize>::build_storage_bytes(count).expect("build bound");
            let limits = CassieRuntimeLimits {
                query_memory_budget_bytes: required,
                ..CassieRuntimeLimits::default()
            };
            let controls = QueryExecutionControls::from_limits(&limits, std::time::Instant::now());
            let mut records =
                KeyedMap::with_prepaid_capacity(&controls, count).expect("full admission");

            // Act
            for value in 0..count {
                records
                    .insert(ProbeKey { value, collide }, value)
                    .expect("admitted record");
                let table = super::hash_table_bytes::<(u64, usize)>(records.heads.capacity())
                    .expect("actual table capacity");
                let arena = records.slots.capacity() * size_of::<super::Slot<ProbeKey, usize>>();

                // Assert
                assert!(
                    table + arena <= required,
                    "the live table and arena remain within prepaid storage"
                );
                assert_eq!(controls.current_query_memory_bytes(), required);
            }
            assert_eq!(records.len(), count);
            drop(records);
            assert_eq!(controls.current_query_memory_bytes(), 0);
        }
    }
}

#[test]
fn should_keep_every_survivor_reachable_after_removing_from_a_chain() {
    // Arrange
    let key = |value: usize| ProbeKey {
        value,
        collide: value.is_multiple_of(2),
    };
    let mut records = KeyedMap::new(None).expect("unaccounted index");
    for value in 0..8 {
        records.insert(key(value), value).expect("record");
    }

    // Act
    let removed = [0, 3, 6, 7, 7].map(|value| records.remove(&key(value)));

    // Assert
    assert_eq!(removed, [Some(0), Some(3), Some(6), Some(7), None]);
    assert_eq!(records.len(), 4);
    for value in [1, 2, 4, 5] {
        assert_eq!(records.get(&key(value)), Some(&value));
    }
    for value in [0, 3, 6, 7] {
        assert_eq!(records.get(&key(value)), None);
    }
}

#[test]
fn should_index_distinct_fingerprints_in_one_accounted_arena() {
    // Arrange
    let controls = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits::default(),
        std::time::Instant::now(),
    );
    let mut records = KeyedMap::new(Some(&controls)).expect("index admission");

    // Act
    for value in 0..100_usize {
        records
            .insert(
                ProbeKey {
                    value,
                    collide: false,
                },
                value,
            )
            .expect("record");
    }
    let lookups = (0..100_usize)
        .map(|value| {
            records
                .get(&ProbeKey {
                    value,
                    collide: false,
                })
                .copied()
        })
        .collect::<Vec<_>>();
    let accounted = records.index_storage_bytes();
    let actual = super::hash_table_bytes::<(u64, usize)>(records.heads.capacity()).unwrap()
        + records.slots.capacity() * size_of::<super::Slot<ProbeKey, usize>>();
    drop(records);

    // Assert
    assert_eq!(lookups, (0..100).map(Some).collect::<Vec<_>>());
    assert!(accounted >= actual);
    assert_eq!(controls.current_query_memory_bytes(), 0);
}

#[test]
fn should_address_a_record_by_its_stable_position() {
    // Arrange
    let controls = QueryExecutionControls::from_limits(
        &CassieRuntimeLimits::default(),
        std::time::Instant::now(),
    );
    let mut records = KeyedMap::new(Some(&controls)).expect("index admission");
    records.insert(Collision(2), "two").expect("second");
    records.insert(Collision(1), "one").expect("first");

    // Act
    let positions = (
        records.position(&Collision(2)),
        records.position(&Collision(1)),
        records.position(&Collision(9)),
    );
    if let Some(record) = records.record_mut(1) {
        *record = "changed";
    }
    let outside = records.record_mut(2).is_none();

    // Assert
    assert_eq!(positions, (Some(0), Some(1), None));
    assert_eq!(records.get(&Collision(1)).copied(), Some("changed"));
    assert!(outside);
}
