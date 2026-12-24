use std::collections::BTreeMap;
use std::convert::Infallible;

use super::{SharedList, CHUNK_ENTRIES};

type Pair = (u32, u32);

/// A small deterministic generator, so a failure can be repeated.
struct Sequence(u64);

impl Sequence {
    fn next(&mut self, below: u32) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        u32::try_from(self.0 >> 33).expect("31 bits") % below
    }
}

fn put(list: &mut SharedList<Pair>, key: u32, value: u32) -> Option<u32> {
    match list.search(|entry| entry.0.cmp(&key)) {
        Ok(at) => Some(list.replace(at, (key, value)).1),
        Err(at) => {
            list.insert(at, (key, value));
            None
        }
    }
}

fn take(list: &mut SharedList<Pair>, key: u32) -> Option<u32> {
    let at = list.search(|entry| entry.0.cmp(&key)).ok()?;
    Some(list.remove(at).1)
}

fn contents(list: &SharedList<Pair>) -> Vec<Pair> {
    list.iter().copied().collect()
}

fn changes(
    list: &SharedList<Pair>,
    base: &SharedList<Pair>,
) -> Vec<(u32, Option<u32>, Option<u32>)> {
    let mut found = Vec::new();
    list.differences(
        base,
        |one, two| one.0.cmp(&two.0),
        |before, after| {
            let key = before.or(after).expect("one side").0;
            let (before, after) = (before.map(|pair| pair.1), after.map(|pair| pair.1));
            if before != after {
                found.push((key, before, after));
            }
            Ok::<(), Infallible>(())
        },
    )
    .expect("infallible visitor");
    found
}

fn filled(entries: u32) -> SharedList<Pair> {
    let mut list = SharedList::default();
    for key in 0..entries {
        put(&mut list, key * 2, key);
    }
    list
}

#[test]
fn should_agree_with_a_sorted_map_through_random_edits() {
    // Arrange
    let mut random = Sequence(1);
    let mut list = SharedList::default();
    let mut model = BTreeMap::new();

    for step in 0..20_000 {
        // Act
        let key = random.next(2_000);
        let (actual, expected) = if random.next(3) == 0 {
            (take(&mut list, key), model.remove(&key))
        } else {
            (put(&mut list, key, step), model.insert(key, step))
        };

        // Assert
        assert_eq!(actual, expected, "previous value of {key} at step {step}");
        assert_eq!(list.len(), model.len());
    }
    assert_eq!(contents(&list), model.into_iter().collect::<Vec<_>>());
}

#[test]
fn should_keep_every_earlier_version_unchanged_while_later_ones_are_edited() {
    // Arrange
    let mut random = Sequence(7);
    let mut list = SharedList::default();
    let mut model = BTreeMap::new();
    let mut versions = Vec::new();

    // Act
    for step in 0..6_000 {
        if step % 300 == 0 {
            versions.push((list.clone(), model.clone()));
        }
        let key = random.next(1_500);
        if random.next(4) == 0 {
            take(&mut list, key);
            model.remove(&key);
        } else {
            put(&mut list, key, step);
            model.insert(key, step);
        }
    }

    // Assert
    for (version, expected) in versions {
        assert_eq!(contents(&version), expected.into_iter().collect::<Vec<_>>());
    }
}

#[test]
fn should_report_exactly_the_entries_that_differ_between_two_versions() {
    // Arrange
    let mut random = Sequence(42);

    for round in 0..200 {
        let base = filled(random.next(400));
        let mut list = base.clone();
        let mut expected = BTreeMap::new();

        // Act
        for _ in 0..random.next(40) {
            let key = random.next(900);
            if random.next(3) == 0 {
                take(&mut list, key);
            } else {
                put(&mut list, key, random.next(5));
            }
            let before = base.get(|entry| entry.0.cmp(&key)).map(|pair| pair.1);
            let after = list.get(|entry| entry.0.cmp(&key)).map(|pair| pair.1);
            expected.insert(key, (before, after));
        }

        // Assert
        let expected = expected
            .into_iter()
            .filter(|(_, (before, after))| before != after)
            .map(|(key, (before, after))| (key, before, after))
            .collect::<Vec<_>>();
        assert_eq!(changes(&list, &base), expected, "round {round}");
    }
}

#[test]
fn should_visit_only_the_changed_chunk_when_versions_are_compared() {
    // Arrange
    let base = filled(10_000);
    let mut list = base.clone();
    put(&mut list, 9_000, 1);
    let mut visited = 0;

    // Act
    list.differences(
        &base,
        |one, two| one.0.cmp(&two.0),
        |_, _| {
            visited += 1;
            Ok::<(), Infallible>(())
        },
    )
    .expect("infallible visitor");

    // Assert
    assert!(
        (1..=CHUNK_ENTRIES).contains(&visited),
        "compared {visited} entries of 10,000"
    );
}

#[test]
fn should_copy_only_the_chunk_a_change_touches() {
    // Arrange
    let base = filled(10_000);
    let mut list = base.clone();

    // Act
    put(&mut list, 9_000, 1);

    // Assert
    let copied = list
        .chunks
        .iter()
        .zip(base.chunks.iter())
        .filter(|(new, old)| !std::sync::Arc::ptr_eq(new, old))
        .count();
    assert_eq!(copied, 1);
}

#[test]
fn should_fill_chunks_when_entries_arrive_in_order() {
    // Arrange
    let entries = u32::try_from(CHUNK_ENTRIES * 20).expect("small fixture");

    // Act
    let list = filled(entries);

    // Assert
    assert_eq!(list.chunks.len(), 20);
    assert_eq!(list.directory_bytes(), 20 * SharedList::<Pair>::CHUNK_BYTES);
}

#[test]
fn should_copy_only_the_last_chunk_when_an_entry_is_pushed() {
    // Arrange
    let mut list = SharedList::<Pair>::default();
    let mut versions = vec![list.clone()];

    // Act
    for key in 0..200 {
        list.push((key, key));
        versions.push(list.clone());
    }

    // Assert
    for (entries, version) in versions.iter().enumerate() {
        let expected = (0..200_u32).map(|key| (key, key)).take(entries);
        assert_eq!(contents(version), expected.collect::<Vec<_>>());
        assert_eq!(version.len(), entries);
        assert_eq!(
            version.directory_bytes(),
            SharedList::<Pair>::pushed_bytes(entries)
        );
        let full = version.chunks.iter().zip(list.chunks.iter());
        assert!(full
            .take(entries / CHUNK_ENTRIES)
            .all(|(old, new)| std::sync::Arc::ptr_eq(old, new)));
    }
}

#[test]
fn should_drop_a_chunk_that_loses_its_last_entry() {
    // Arrange
    let mut list = filled(500);

    // Act
    for key in 0..500 {
        take(&mut list, key * 2);
    }

    // Assert
    assert_eq!(list.len(), 0);
    assert_eq!(list.directory_bytes(), 0);
    assert_eq!(contents(&list), Vec::new());
}

#[test]
fn should_read_any_range_from_either_side() {
    // Arrange
    let list = filled(300);
    let keys = (0..300).map(|key| key * 2).collect::<Vec<_>>();
    let bounds = [0, 1, 126, 127, 128, 129, 300, 301, 598, 599, 900];
    let position = |key: u32| list.lower_bound(|entry| entry.0.cmp(&key));

    for from in bounds {
        for below in bounds {
            // Act
            let rows = || list.between(position(from), position(below));
            let forwards = rows().map(|pair| pair.0).collect::<Vec<_>>();
            let backwards = rows().rev().map(|pair| pair.0).collect::<Vec<_>>();

            // Assert
            let wanted = keys.iter().copied();
            let mut expected = wanted
                .filter(|key| (from..below).contains(key))
                .collect::<Vec<_>>();
            assert_eq!(forwards, expected, "{from}..{below}");
            expected.reverse();
            assert_eq!(backwards, expected, "{from}..{below} from the end");
        }
    }
    assert_eq!(list.between(position(0), list.end()).count(), 300);
}

#[test]
fn should_rebuild_every_entry_without_changing_the_original() {
    // Arrange
    let list = filled(200);

    // Act
    let doubled = list
        .try_map(|pair| Ok::<_, Infallible>((pair.0, pair.1 * 2)))
        .expect("infallible map");

    // Assert
    assert_eq!(doubled.len(), 200);
    assert!(doubled.iter().all(|pair| pair.1 == pair.0));
    assert!(list.iter().all(|pair| pair.1 * 2 == pair.0));
}
