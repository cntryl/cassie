//! Lane cache admission, validity, eviction, and lane slicing.
use cassie_core::types::lanes::{LaneValidity, RawLanes};

use super::{append_lanes, slice_lanes, LaneCache, LaneCacheKey};
use crate::adapter::publication::{ChangeEpochs, HeapChange};

fn key(relation: u64) -> LaneCacheKey {
    LaneCacheKey {
        family: 1,
        relation,
        proof: vec![7],
    }
}

fn integers(values: &[i64]) -> Vec<RawLanes> {
    vec![RawLanes::I64 {
        values: values.to_vec(),
        validity: LaneValidity::AllValid,
    }]
}

fn epoch(epochs: &ChangeEpochs) -> u64 {
    epochs
        .observe(|| Ok::<_, ()>(()))
        .expect("open")
        .1
        .expect("snapshot epoch")
        .at_least()
}

/// Scans `relation` twice at `at`, filling the cache with `values`.
fn fill(cache: &LaneCache, epochs: &ChangeEpochs, relation: u64, at: u64, values: &[i64]) {
    assert!(cache.lookup(key(relation), at, epochs).is_err());
    let Err(Some(mut fill)) = cache.lookup(key(relation), at, epochs) else {
        panic!("second unchanged scan fills");
    };
    assert!(fill.push(&integers(values), values.len()));
    cache.insert(fill);
}

#[test]
fn should_serve_a_relation_while_a_commit_to_another_is_in_flight() {
    // Arrange
    let epochs = ChangeEpochs::default();
    drop(epochs.begin([HeapChange::Relation(7)]));
    let cache = LaneCache::default();
    fill(&cache, &epochs, 7, epoch(&epochs), &[1, 2]);
    let unrelated = epochs.begin([HeapChange::Relation(8)]);

    // Act
    let during_unrelated = cache.lookup(key(7), epoch(&epochs), &epochs).is_ok();
    drop(unrelated);
    let own = epochs.begin([HeapChange::Relation(7)]);
    let during_own = cache.lookup(key(7), epoch(&epochs), &epochs).is_ok();
    drop(own);

    // Assert
    assert_eq!((during_unrelated, during_own), (true, false));
}

#[test]
fn should_fill_on_the_second_unchanged_scan() {
    // Arrange
    let cache = LaneCache::new(1 << 20);
    let epochs = ChangeEpochs::default();
    let at = epoch(&epochs);

    // Act
    let first = cache.lookup(key(3), at, &epochs);
    let second = cache.lookup(key(3), at, &epochs);

    // Assert
    assert!(matches!(first, Err(None)));
    assert!(matches!(second, Err(Some(_))));
}

#[test]
fn should_not_fill_a_relation_that_changed_between_scans() {
    // Arrange
    let cache = LaneCache::new(1 << 20);
    let epochs = ChangeEpochs::default();
    let before = epoch(&epochs);
    assert!(matches!(cache.lookup(key(3), before, &epochs), Err(None)));
    drop(epochs.begin([HeapChange::Relation(3)]));

    // Act
    let after = cache.lookup(key(3), epoch(&epochs), &epochs);

    // Assert
    assert!(matches!(after, Err(None)));
}

#[test]
fn should_serve_a_newer_snapshot_while_the_relation_is_unchanged() {
    // Arrange
    let cache = LaneCache::new(1 << 20);
    let epochs = ChangeEpochs::default();
    fill(&cache, &epochs, 3, epoch(&epochs), &[1, 2, 3]);
    drop(epochs.begin([HeapChange::Relation(4)]));

    // Act
    let hit = cache.lookup(key(3), epoch(&epochs), &epochs);

    // Assert
    let entry = hit.expect("unchanged relation hits");
    assert_eq!(entry.slice(1, 3), integers(&[2, 3]));
    assert_eq!(cache.metrics().hits, 1);
}

#[test]
fn should_invalidate_an_entry_after_its_relation_changes() {
    // Arrange
    let cache = LaneCache::new(1 << 20);
    let epochs = ChangeEpochs::default();
    fill(&cache, &epochs, 3, epoch(&epochs), &[1, 2, 3]);
    drop(epochs.begin([HeapChange::Relation(3)]));

    // Act
    let lookup = cache.lookup(key(3), epoch(&epochs), &epochs);

    // Assert
    assert!(lookup.is_err());
    assert_eq!(
        (cache.metrics().invalidations, cache.metrics().entries),
        (1, 0)
    );
}

#[test]
fn should_not_serve_an_older_snapshot_from_an_entry_filled_after_a_change() {
    // Arrange
    let cache = LaneCache::new(1 << 20);
    let epochs = ChangeEpochs::default();
    let older = epoch(&epochs);
    drop(epochs.begin([HeapChange::Relation(3)]));
    fill(&cache, &epochs, 3, epoch(&epochs), &[1, 2, 3]);

    // Act
    let lookup = cache.lookup(key(3), older, &epochs);

    // Assert
    assert!(lookup.is_err());
}

#[test]
fn should_evict_the_least_recently_used_entry_beyond_the_budget() {
    // Arrange
    let epochs = ChangeEpochs::default();
    let at = epoch(&epochs);
    let probe = LaneCache::new(1 << 20);
    fill(&probe, &epochs, 1, at, &[0; 64]);
    let one_entry = usize::try_from(probe.metrics().bytes).expect("bytes");
    let cache = LaneCache::new(one_entry * 2);
    fill(&cache, &epochs, 1, at, &[0; 64]);
    fill(&cache, &epochs, 2, at, &[0; 64]);
    assert!(cache.lookup(key(1), at, &epochs).is_ok());

    // Act
    fill(&cache, &epochs, 3, at, &[0; 64]);

    // Assert
    assert!(cache.lookup(key(1), at, &epochs).is_ok());
    assert!(cache.lookup(key(2), at, &epochs).is_err());
    assert_eq!(cache.metrics().evictions, 1);
}

#[test]
fn should_abandon_a_fill_beyond_the_budget() {
    // Arrange
    let cache = LaneCache::new(256);
    let epochs = ChangeEpochs::default();
    let at = epoch(&epochs);
    assert!(cache.lookup(key(3), at, &epochs).is_err());
    let Err(Some(mut fill)) = cache.lookup(key(3), at, &epochs) else {
        panic!("second unchanged scan fills");
    };

    // Act
    let kept = fill.push(&integers(&[0; 1024]), 1024);

    // Assert
    assert!(!kept);
}

#[test]
fn should_slice_text_lanes_from_appended_pages() {
    // Arrange
    let first = RawLanes::Utf8 {
        bytes: "ab".to_owned(),
        offsets: vec![0, 1, 2],
        validity: LaneValidity::AllValid,
    };
    let second = RawLanes::Utf8 {
        bytes: "cde".to_owned(),
        offsets: vec![0, 0, 3],
        validity: LaneValidity::Flags(vec![false, true]),
    };
    let mut joined = slice_lanes(&first, 0, 0);

    // Act
    assert!(append_lanes(&mut joined, &first));
    assert!(append_lanes(&mut joined, &second));
    let middle = slice_lanes(&joined, 1, 4);

    // Assert
    assert_eq!(
        middle,
        RawLanes::Utf8 {
            bytes: "bcde".to_owned(),
            offsets: vec![0, 1, 1, 4],
            validity: LaneValidity::Flags(vec![true, false, true]),
        }
    );
}
