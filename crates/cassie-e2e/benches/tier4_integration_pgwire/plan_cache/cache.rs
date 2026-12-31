use cassie::Cassie;
use cassie_storage::adapter::StorageFamily;
use cntryl_lexkey::LexKey;
use serde::Serialize;

#[derive(Clone, Copy, Serialize)]
pub(super) struct Counters {
    pub(super) compiles: u64,
    pub(super) l1_hits: u64,
    pub(super) l1_misses: u64,
    pub(super) l2_hits: u64,
    pub(super) l2_misses: u64,
    pub(super) promotions: u64,
}

#[derive(Clone, Copy, Serialize)]
pub(super) struct Snapshot {
    counters: Counters,
    pub(super) l1_entries: u64,
}

impl Snapshot {
    pub(super) fn read(cassie: &Cassie) -> Self {
        let metrics = cassie.runtime().snapshot();
        assert_eq!(metrics.execution_result_cache.hits, 0);
        Self {
            counters: Counters {
                compiles: metrics.plan_cache.misses,
                l1_hits: metrics.query_cache.l1_hits,
                l1_misses: metrics.query_cache.l1_misses,
                l2_hits: metrics.query_cache.l2_hits,
                l2_misses: metrics.query_cache.l2_misses,
                promotions: metrics.query_cache.candidate_promotions,
            },
            l1_entries: metrics.plan_cache.entries,
        }
    }

    pub(super) fn since(self, before: Self) -> Counters {
        let old = before.counters;
        let new = self.counters;
        let delta =
            |first: u64, last: u64| last.checked_sub(first).expect("cache counter regressed");
        Counters {
            compiles: delta(old.compiles, new.compiles),
            l1_hits: delta(old.l1_hits, new.l1_hits),
            l1_misses: delta(old.l1_misses, new.l1_misses),
            l2_hits: delta(old.l2_hits, new.l2_hits),
            l2_misses: delta(old.l2_misses, new.l2_misses),
            promotions: delta(old.promotions, new.promotions),
        }
    }
}

#[derive(Serialize)]
pub(super) struct Stage {
    pub(super) before: Snapshot,
    pub(super) after: Snapshot,
    pub(super) delta: Counters,
}

impl Stage {
    pub(super) fn finish(cassie: &Cassie, before: Snapshot) -> Self {
        let after = Snapshot::read(cassie);
        Self {
            before,
            after,
            delta: after.since(before),
        }
    }
}

#[derive(Serialize)]
pub(super) struct SerializedL2 {
    entries: usize,
    key_bytes: usize,
    value_bytes: usize,
}

impl SerializedL2 {
    pub(super) fn read(cassie: &Cassie) -> Self {
        // Exact visible plan-entry prefix from cassie-engine/runtime/query_cache.rs.
        // This measures logical serialized entries under the current key version.
        let prefix = LexKey::encode_first(&[b"cassie", b"lexkey", b"v3", b"t", b"pe"]);
        let rows = cassie
            .midge
            .raw_scan_prefix(StorageFamily::Temp, prefix.as_bytes())
            .expect("read visible L2 plan entries");
        Self {
            entries: rows.len(),
            key_bytes: rows.iter().map(|(key, _)| key.len()).sum(),
            value_bytes: rows.iter().map(|(_, value)| value.len()).sum(),
        }
    }
}
