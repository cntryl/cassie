use std::collections::BTreeMap;

use cassie_core::catalog::storage_metadata::compare_histogram_endpoints;
use cassie_core::request::accounted::allocation::try_reserve_vec;
use cassie_core::request::accounted::retained::{add, mul};
use cassie_core::request::accounted::Accounted;
use cassie_core::request::RequestMemoryReservation;

use super::{map_entry_bytes, serialize};
use crate::adapter::{CassieError, FieldCardinalityStats, FieldHeavyHitter, FieldHistogramBucket};

const MAX_HISTOGRAM_BUCKETS: usize = 8;
const MAX_HEAVY_HITTERS: usize = 8;

pub(super) struct FieldAccumulator {
    name: Accounted<String>,
    counts: BTreeMap<String, u64>,
    stats: FieldCardinalityStats,
    memory: RequestMemoryReservation,
}

impl FieldAccumulator {
    pub(super) fn new(
        name: &str,
        request_memory: &RequestMemoryReservation,
    ) -> Result<Self, CassieError> {
        let name_memory = request_memory.try_sibling(name.len())?;
        Ok(Self {
            name: Accounted::from_admitted(name.to_owned(), name_memory),
            counts: BTreeMap::new(),
            stats: FieldCardinalityStats::default(),
            memory: request_memory.try_sibling(0)?,
        })
    }

    pub(super) fn observe(&mut self, payload: &serde_json::Value) -> Result<(), CassieError> {
        match payload.get(self.name.get().as_str()) {
            None => self.stats.missing_count += 1,
            Some(value) if value.is_null() => self.stats.null_count += 1,
            Some(value) => {
                self.stats.non_null_count += 1;
                self.count(value)?;
            }
        }
        self.stats.sample_count += 1;
        Ok(())
    }

    fn count(&mut self, value: &serde_json::Value) -> Result<(), CassieError> {
        let (canonical, canonical_memory) = serialize(value, &self.memory)?;
        let canonical =
            String::from_utf8(canonical).map_err(|error| CassieError::Parse(error.to_string()))?;
        if let Some(count) = self.counts.get_mut(&canonical) {
            *count += 1;
        } else {
            self.memory.try_grow(map_entry_bytes::<u64>())?;
            self.counts.insert(canonical, 1);
            self.memory.absorb(canonical_memory);
        }
        Ok(())
    }

    pub(super) fn finish(
        mut self,
        output: &mut RequestMemoryReservation,
    ) -> Result<(String, FieldCardinalityStats), CassieError> {
        output.try_grow(map_entry_bytes::<FieldCardinalityStats>())?;
        self.stats.distinct_count = self.counts.len() as u64;
        self.stats.confidence = confidence_score(&self.stats);
        if !self.counts.is_empty() {
            let (entries, entries_memory) = try_reserve_vec(self.counts.len(), &self.memory)?;
            let mut owned_entries = Accounted::from_admitted(entries, entries_memory);
            let entries = owned_entries.get_mut();
            entries.extend(self.counts.iter());
            sort_endpoints(entries, &self.memory)?;
            self.stats.min_value = copy_endpoint(entries[0].0, output).map(Some)?;
            self.stats.max_value = copy_endpoint(entries[entries.len() - 1].0, output).map(Some)?;
            self.stats.histogram_buckets = histogram_buckets(entries, output)?;
            self.stats.heavy_hitters = heavy_hitters(entries, output)?;
        }
        // The name moves into the output map with its original lease.
        let (name, name_memory) = self.name.into_parts();
        output.absorb(name_memory);
        Ok((name, self.stats))
    }
}

type Entry<'a> = (&'a String, &'a u64);

fn sort_endpoints(
    entries: &mut [Entry<'_>],
    memory: &RequestMemoryReservation,
) -> Result<(), CassieError> {
    let max_endpoint_len = entries
        .iter()
        .map(|(value, _)| value.len())
        .max()
        .unwrap_or(0);
    // The existing scalar comparator decodes at most two JSON strings or
    // numbers. Cover both owned values and parser scratch at the largest key.
    let _comparison_memory = memory.try_sibling(add(mul(max_endpoint_len, 8)?, 256)?)?;
    entries.sort_unstable_by(|(left, _), (right, _)| {
        // The previous stable sort kept canonical BTree order when scalar
        // endpoints compare equal.
        compare_histogram_endpoints(left, right).then_with(|| left.cmp(right))
    });
    Ok(())
}

fn copy_endpoint(
    value: &str,
    output: &mut RequestMemoryReservation,
) -> Result<String, CassieError> {
    output.try_grow(value.len())?;
    Ok(value.to_owned())
}

fn histogram_buckets(
    entries: &[Entry<'_>],
    output: &mut RequestMemoryReservation,
) -> Result<Vec<FieldHistogramBucket>, CassieError> {
    let bucket_count = entries.len().min(MAX_HISTOGRAM_BUCKETS);
    let (mut buckets, memory) = try_reserve_vec(bucket_count, output)?;
    output.absorb(memory);

    for bucket_index in 0..bucket_count {
        let start = bucket_index * entries.len() / bucket_count;
        let end = (bucket_index + 1) * entries.len() / bucket_count;
        let bucket = &entries[start..end];
        buckets.push(FieldHistogramBucket {
            lower: copy_endpoint(bucket[0].0, output)?,
            upper: copy_endpoint(bucket[bucket.len() - 1].0, output)?,
            count: bucket.iter().map(|(_, count)| **count).sum(),
        });
    }
    Ok(buckets)
}

fn heavy_hitters(
    entries: &mut [Entry<'_>],
    output: &mut RequestMemoryReservation,
) -> Result<Vec<FieldHeavyHitter>, CassieError> {
    let hitter_count = entries.len().min(MAX_HEAVY_HITTERS);
    let highest_counts_first = |(left, left_count): &Entry<'_>,
                                (right, right_count): &Entry<'_>| {
        right_count.cmp(left_count).then_with(|| left.cmp(right))
    };
    if hitter_count < entries.len() {
        entries.select_nth_unstable_by(hitter_count, highest_counts_first);
    }
    let highest_counts = &mut entries[..hitter_count];
    highest_counts.sort_unstable_by(highest_counts_first);
    let (mut hitters, memory) = try_reserve_vec(hitter_count, output)?;
    output.absorb(memory);
    for (value, count) in highest_counts.iter() {
        hitters.push(FieldHeavyHitter {
            value: copy_endpoint(value, output)?,
            count: **count,
        });
    }
    Ok(hitters)
}

fn confidence_score(stats: &FieldCardinalityStats) -> u8 {
    if stats.sample_count == 0 {
        return 0;
    }
    let coverage = stats
        .non_null_count
        .saturating_add(stats.null_count)
        .saturating_mul(100)
        / stats.sample_count;
    u8::try_from(coverage.min(100)).unwrap_or(100)
}
