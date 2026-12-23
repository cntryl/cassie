//! Orders rows by sorting their positions, so a row is moved once.
use std::cmp::Ordering;
use std::mem::size_of;

use super::{check_query_controls, check_query_controls_at, compare_key_parts, tie, workspace};
use super::{RowKey, SortRetentionContext, SortRetentionPhase};
use crate::executor::batch::RowAccess;
use crate::executor::QueryError;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{add, mul};

/// What sorting `rows` rows needs beside them and their keys' own memory.
pub(super) fn workspace_bytes<R>(rows: usize) -> Result<usize, cassie_runtime::CassieError> {
    let positions = 2 * size_of::<usize>();
    let slots = size_of::<Option<R>>().saturating_mul(2);
    mul(rows, add(size_of::<RowKey>(), add(positions, slots)?)?)
}

/// Sorts `rows` by the keys `key` gives them. Rows with equal keys follow the
/// text of their values, which is built only for them.
pub(super) fn sort_rows_by_key<R: RowAccess>(
    rows: Vec<R>,
    controls: &QueryExecutionControls,
    retention: &SortRetentionContext<'_>,
    mut key: impl FnMut(&R) -> Result<RowKey, QueryError>,
) -> Result<Vec<R>, QueryError> {
    let _workspace = workspace::reserve(controls, workspace_bytes::<R>(rows.len())?)?;
    retention.before(SortRetentionPhase::RunBacking)?;
    let mut keys = Vec::with_capacity(rows.len());
    for (lane, row) in rows.iter().enumerate() {
        check_query_controls_at(controls, lane)?;
        keys.push(key(row)?);
    }
    let mut order = (0..rows.len()).collect::<Vec<_>>();
    let mut scratch = Vec::with_capacity(rows.len());
    merge_sort(&mut order, &mut scratch, controls, |left, right| {
        compare_key_parts(&keys[left], &keys[right])
    })?;
    let probe = || retention.before(SortRetentionPhase::TieKey);
    order_ties(
        &mut order,
        &mut scratch,
        &rows,
        controls,
        &probe,
        |left, right| compare_key_parts(&keys[left], &keys[right]),
    )?;
    drop(keys);
    drop(scratch);
    check_query_controls(controls)?;
    let mut rows = rows.into_iter().map(Some).collect::<Vec<_>>();
    let mut sorted = Vec::with_capacity(order.len());
    for (lane, position) in order.into_iter().enumerate() {
        check_query_controls_at(controls, lane)?;
        sorted.extend(rows[position].take());
    }
    Ok(sorted)
}

/// The positions of `rows` in the order of `compare`. Rows it calls equal
/// follow the text of their values if `by_text`, else they keep their order.
pub(crate) fn sorted_positions<R: RowAccess>(
    rows: &[R],
    controls: &QueryExecutionControls,
    by_text: bool,
    compare: impl Fn(usize, usize) -> Ordering,
) -> Result<Vec<usize>, QueryError> {
    let mut order = (0..rows.len()).collect::<Vec<_>>();
    let mut scratch = Vec::with_capacity(rows.len());
    merge_sort(&mut order, &mut scratch, controls, &compare)?;
    if by_text {
        order_ties(
            &mut order,
            &mut scratch,
            rows,
            controls,
            &|| Ok(()),
            &compare,
        )?;
    }
    Ok(order)
}

/// Orders each run of rows whose keys compare equal. Only one run's texts are
/// held at a time.
fn order_ties<R: RowAccess>(
    order: &mut [usize],
    scratch: &mut Vec<usize>,
    rows: &[R],
    controls: &QueryExecutionControls,
    probe: &dyn Fn() -> Result<(), QueryError>,
    compare: impl Fn(usize, usize) -> Ordering,
) -> Result<(), QueryError> {
    let mut start = 0;
    while start < order.len() {
        check_query_controls_at(controls, start)?;
        let first = order[start];
        let end = order[start + 1..]
            .iter()
            .position(|position| compare(first, *position).is_ne())
            .map_or(order.len(), |length| start + 1 + length);
        if end - start > 1 {
            order_run(&mut order[start..end], scratch, rows, controls, probe)?;
        }
        start = end;
    }
    Ok(())
}

fn order_run<R: RowAccess>(
    run: &mut [usize],
    scratch: &mut Vec<usize>,
    rows: &[R],
    controls: &QueryExecutionControls,
    probe: &dyn Fn() -> Result<(), QueryError>,
) -> Result<(), QueryError> {
    let _texts_memory = controls.reserve_query_memory(mul(
        run.len(),
        size_of::<tie::TieText>() + 2 * size_of::<usize>(),
    )?)?;
    let mut texts = Vec::with_capacity(run.len());
    for (lane, position) in run.iter().enumerate() {
        check_query_controls_at(controls, lane)?;
        texts.push(tie::serialize_with_probe(
            &rows[*position],
            controls,
            Some(probe),
        )?);
    }
    let mut ranks = (0..run.len()).collect::<Vec<_>>();
    merge_sort(&mut ranks, scratch, controls, |left, right| {
        texts[left].text().cmp(texts[right].text())
    })?;
    let ordered = ranks.into_iter().map(|rank| run[rank]).collect::<Vec<_>>();
    run.copy_from_slice(&ordered);
    Ok(())
}

/// A stable merge sort that stops when the query is canceled or out of time.
fn merge_sort(
    order: &mut Vec<usize>,
    scratch: &mut Vec<usize>,
    controls: &QueryExecutionControls,
    compare: impl Fn(usize, usize) -> Ordering,
) -> Result<(), QueryError> {
    let mut lane = 0_usize;
    let mut width = 1;
    while width < order.len() {
        scratch.clear();
        for runs in order.chunks(2 * width) {
            let (mut left, mut right) = runs.split_at(width.min(runs.len()));
            while let (Some(first), Some(second)) = (left.first(), right.first()) {
                check_query_controls_at(controls, lane)?;
                lane += 1;
                if compare(*first, *second).is_gt() {
                    scratch.push(*second);
                    right = &right[1..];
                } else {
                    scratch.push(*first);
                    left = &left[1..];
                }
            }
            scratch.extend_from_slice(left);
            scratch.extend_from_slice(right);
        }
        std::mem::swap(order, scratch);
        width *= 2;
    }
    Ok(())
}

#[cfg(test)]
#[path = "runs_tests.rs"]
mod tests;
