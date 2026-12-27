use super::{CassieError, ColumnBatchRow, ColumnBatchSegmentMeta, Refresh};

pub(super) struct WorkingSegment {
    pub(super) id: u64,
    pub(super) previous: Option<ColumnBatchSegmentMeta>,
    pub(super) rows: Option<Vec<ColumnBatchRow>>,
}

impl WorkingSegment {
    pub(super) fn new(id: u64, rows: Vec<ColumnBatchRow>) -> Self {
        Self {
            id,
            previous: None,
            rows: Some(rows),
        }
    }

    pub(super) fn unchanged(previous: ColumnBatchSegmentMeta) -> Self {
        Self {
            id: previous.segment_id,
            previous: Some(previous),
            rows: None,
        }
    }

    pub(super) fn row_id_start(&self) -> Option<&str> {
        match &self.rows {
            Some(rows) => rows.first().map(|row| row.row_id.as_str()),
            None => self.previous.as_ref()?.row_id_start.as_deref(),
        }
    }

    pub(super) fn row_count(&self) -> usize {
        self.rows.as_ref().map_or_else(
            || {
                self.previous
                    .as_ref()
                    .map_or(0, |previous| previous.row_count)
            },
            Vec::len,
        )
    }

    fn shrank(&self) -> bool {
        self.previous
            .as_ref()
            .is_some_and(|previous| self.row_count() < previous.row_count)
    }

    fn take_or_load_rows(
        &mut self,
        refresh: &mut Refresh<'_>,
    ) -> Result<Option<Vec<ColumnBatchRow>>, CassieError> {
        match (self.rows.take(), self.previous.as_ref()) {
            (Some(rows), _) => Ok(Some(rows)),
            (None, Some(previous)) => {
                refresh
                    .work
                    .load(refresh.tx, refresh.index, previous, &refresh.fields)
            }
            (None, None) => Ok(None),
        }
    }
}

pub(super) fn allocate_segment(next_segment_id: &mut u64) -> Result<u64, CassieError> {
    let id = *next_segment_id;
    *next_segment_id = id
        .checked_add(1)
        .ok_or_else(|| CassieError::ResourceLimit("column segment id overflow".to_owned()))?;
    Ok(id)
}

pub(super) fn split_oversized_segments(
    segments: &mut Vec<WorkingSegment>,
    segment_size: usize,
    next_segment_id: &mut u64,
) -> Result<usize, CassieError> {
    let maximum = segment_size
        .checked_mul(2)
        .ok_or_else(|| CassieError::ResourceLimit("column segment size overflow".to_owned()))?;
    let mut position = 0usize;
    let mut splits = 0usize;
    while let Some(segment) = segments.get_mut(position) {
        if let Some(rows) = segment.rows.as_mut().filter(|rows| rows.len() > maximum) {
            let right = rows.split_off(rows.len() / 2);
            let id = allocate_segment(next_segment_id)?;
            segments.insert(position + 1, WorkingSegment::new(id, right));
            splits += 1;
        } else {
            position += 1;
        }
    }
    Ok(splits)
}

/// A delete can compact its touched range with one neighbor that fits in the
/// target segment size. Untouched neighbors are loaded only if they will merge.
pub(super) fn compact_touched_ranges(
    segments: &mut Vec<WorkingSegment>,
    segment_size: usize,
    refresh: &mut Refresh<'_>,
) -> Result<bool, CassieError> {
    let mut position = 0usize;
    while position < segments.len() {
        if !segments[position].shrank() {
            position += 1;
            continue;
        }
        let fits = |neighbor: usize| {
            segments[neighbor]
                .row_count()
                .saturating_add(segments[position].row_count())
                <= segment_size
        };
        let pair = if position > 0 && fits(position - 1) {
            Some(position - 1)
        } else if position + 1 < segments.len() && fits(position + 1) {
            Some(position)
        } else {
            None
        };
        if let Some(left) = pair {
            let mut right = segments.remove(left + 1);
            let Some(mut rows) = segments[left].take_or_load_rows(refresh)? else {
                return Ok(false);
            };
            let Some(right_rows) = right.take_or_load_rows(refresh)? else {
                return Ok(false);
            };
            rows.extend(right_rows);
            segments[left].rows = Some(rows);
            refresh.work.compactions = refresh.work.compactions.saturating_add(1);
            position = left + 1;
        } else {
            position += 1;
        }
    }
    Ok(true)
}
