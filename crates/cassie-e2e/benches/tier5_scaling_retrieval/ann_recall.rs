//! Setup-only recall oracle for the synthetic Tier 5 vector fixture.

use std::cmp::Ordering;
use std::collections::BTreeSet;

use super::workloads::{recall_at_k, BenchContext};

#[cfg(test)]
#[path = "ann_recall_tests.rs"]
mod tests;

#[derive(Clone, Copy)]
pub(super) struct RecallScore {
    pub(super) at_k: f64,
    pub(super) strict_id_at_k: f64,
}

pub(super) fn from_stored_rows(
    context: &BenchContext,
    exact_ids: &[String],
    indexed_ids: &[String],
    query: &[f32],
    top_k: usize,
) -> Result<RecallScore, String> {
    let exact = read_neighbors(context, exact_ids, query)?;
    let indexed = read_neighbors(context, indexed_ids, query)?;
    let at_k = slot_limited_recall(&exact, &indexed, top_k)?;
    Ok(RecallScore {
        at_k,
        strict_id_at_k: recall_at_k(exact_ids, indexed_ids),
    })
}

fn read_neighbors<'a>(
    context: &BenchContext,
    ids: &'a [String],
    query: &[f32],
) -> Result<Vec<Neighbor<'a>>, String> {
    ids.iter()
        .map(|id| {
            let source = context
                .cassie
                .midge
                .get_document(&context.collection, id)
                .map_err(|error| format!("read source vector for {id}: {error}"))?
                .ok_or_else(|| format!("no source vector row for {id}"))?;
            let components = source.payload["embedding"]
                .as_array()
                .filter(|parts| parts.len() == query.len())
                .ok_or_else(|| format!("source vector for {id} has unexpected dimensions"))?;
            let squared =
                components
                    .iter()
                    .zip(query)
                    .try_fold(0.0_f64, |sum, (value, target)| {
                        let component = value
                            .as_f64()
                            .ok_or_else(|| format!("non-numeric source vector for {id}"))?;
                        let difference = component - f64::from(*target);
                        Ok::<_, String>(sum + difference * difference)
                    })?;
            Ok(Neighbor {
                id,
                distance: squared.sqrt(),
            })
        })
        .collect()
}

struct Neighbor<'a> {
    id: &'a str,
    distance: f64,
}

fn slot_limited_recall(
    exact: &[Neighbor<'_>],
    indexed: &[Neighbor<'_>],
    top_k: usize,
) -> Result<f64, &'static str> {
    if top_k == 0 || exact.len() != top_k || indexed.len() != top_k {
        return Err("recall query returned unexpected cardinality");
    }
    if exact
        .iter()
        .chain(indexed)
        .any(|row| !row.distance.is_finite() || row.distance < 0.0)
    {
        return Err("invalid source distance");
    }
    if exact
        .iter()
        .map(|row| row.id)
        .collect::<BTreeSet<_>>()
        .len()
        != top_k
    {
        return Err("duplicate exact ID");
    }
    if indexed
        .iter()
        .map(|row| row.id)
        .collect::<BTreeSet<_>>()
        .len()
        != top_k
    {
        return Err("duplicate indexed ID");
    }
    let cutoff = exact[top_k - 1].distance;
    if exact
        .iter()
        .any(|row| row.distance.total_cmp(&cutoff) == Ordering::Greater)
    {
        return Err("independent distances disagree with the exact cutoff order");
    }
    let strictly_closer = exact
        .iter()
        .filter(|row| row.distance.total_cmp(&cutoff) == Ordering::Less)
        .map(|row| row.id)
        .collect::<BTreeSet<_>>();
    let mut closer_hits = 0;
    let mut boundary_hits = 0;
    for row in indexed {
        match row.distance.total_cmp(&cutoff) {
            Ordering::Less if strictly_closer.contains(row.id) => closer_hits += 1,
            Ordering::Less => return Err("strictly closer indexed ID is absent from exact top-k"),
            Ordering::Equal => boundary_hits += 1,
            Ordering::Greater => {}
        }
    }
    // Missed nearer neighbors keep their slots even if the index returns more ties.
    let boundary_slots = top_k - strictly_closer.len();
    let hits =
        u32::try_from(closer_hits + boundary_hits.min(boundary_slots)).expect("fixture hit count");
    let denominator = u32::try_from(top_k).expect("fixture top-k");
    Ok(f64::from(hits) / f64::from(denominator))
}
