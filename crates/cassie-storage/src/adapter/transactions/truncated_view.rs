//! A retained statement snapshot without the rows that its own transaction
//! truncated (#2598).
//!
//! A READ COMMITTED statement opens a storage transaction that applies the
//! staged range deletions. A REPEATABLE READ statement keeps the committed
//! snapshot of its transaction, so the deleted ranges are left out here.

use std::ops::ControlFlow;
use std::sync::Arc;

use cntryl_midge::{MidgeError, Query, ScanIterator};

use super::{AdapterTransaction, CheckpointStorageSnapshot};
use crate::adapter::NativeStatementSnapshot;

pub(super) struct TruncatedView {
    snapshot: Arc<NativeStatementSnapshot>,
    staged: Arc<CheckpointStorageSnapshot>,
}

impl AdapterTransaction {
    /// Reads `snapshot` without the ranges that `staged` truncates, or `None`
    /// when it truncates nothing. No cache of committed rows serves this view.
    pub(in crate::adapter) fn without_truncated_rows(
        snapshot: &Arc<NativeStatementSnapshot>,
        staged: &Arc<CheckpointStorageSnapshot>,
    ) -> Option<Self> {
        staged.truncates_any().then(|| {
            Self::over(
                None,
                Some(TruncatedView {
                    snapshot: Arc::clone(snapshot),
                    staged: Arc::clone(staged),
                }),
                *snapshot.transaction().value_hooks(),
            )
        })
    }
}

impl TruncatedView {
    pub(super) fn native(&self) -> &cntryl_midge::Transaction {
        self.snapshot.transaction().inner()
    }

    pub(super) fn get(&self, key: &[u8]) -> Result<Option<bytes::Bytes>, MidgeError> {
        if self.staged.truncates(key) {
            return Ok(None);
        }
        self.native().get(key)
    }

    pub(super) fn scan(&self, query: &Query) -> Result<ScanIterator<'_>, MidgeError> {
        match self.staged.truncated_part(query) {
            TruncatedPart::None => self.native().scan(query),
            TruncatedPart::Whole => {
                Ok(ScanIterator::from_iter(std::iter::empty(), query.direction))
            }
            TruncatedPart::Some => {
                let mut unlimited = query.clone();
                unlimited.limit = None;
                let rows = self
                    .native()
                    .scan(&unlimited)?
                    .filter(|row| !matches!(row, Ok((key, _)) if self.staged.truncates(key)))
                    .take(query.limit.unwrap_or(usize::MAX));
                Ok(ScanIterator::from_iter(rows, query.direction))
            }
        }
    }

    pub(super) fn try_fold_scan<A, E: From<MidgeError>>(
        &self,
        query: &Query,
        init: A,
        mut step: impl FnMut(A, &[u8], &[u8]) -> Result<ControlFlow<A, A>, E>,
    ) -> Result<A, E> {
        if matches!(self.staged.truncated_part(query), TruncatedPart::None) {
            return self.native().try_fold_scan(query, init, step);
        }
        let mut state = init;
        for row in self.scan(query)? {
            let (key, value) = row?;
            match step(state, &key, &value)? {
                ControlFlow::Continue(next) => state = next,
                ControlFlow::Break(last) => return Ok(last),
            }
        }
        Ok(state)
    }
}

/// How much of a scan's key range a transaction truncated.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum TruncatedPart {
    None,
    Some,
    Whole,
}

/// The first key after every key that starts with `prefix`, if there is one.
fn prefix_end(prefix: &[u8]) -> Option<Vec<u8>> {
    let last = prefix.iter().rposition(|byte| *byte != u8::MAX)?;
    let mut end = prefix[..=last].to_vec();
    end[last] += 1;
    Some(end)
}

/// The part of `query` inside `ranges`. Several ranges that cover it only
/// together count as [`TruncatedPart::Some`].
pub(super) fn truncated_part<'a>(
    ranges: impl Iterator<Item = (&'a [u8], &'a [u8])>,
    query: &Query,
) -> TruncatedPart {
    let prefix = query.prefix.as_deref().unwrap_or_default();
    let lower = query.start.as_deref().unwrap_or_default().max(prefix);
    let upper = match (query.end.as_deref(), prefix_end(prefix)) {
        (Some(end), Some(after)) => Some(end.min(after.as_slice()).to_vec()),
        (Some(end), None) => Some(end.to_vec()),
        (None, after) => after,
    };
    let upper = upper.as_deref();
    let mut part = TruncatedPart::None;
    for (start, end) in ranges {
        if start <= lower && upper.is_some_and(|upper| upper <= end) {
            return TruncatedPart::Whole;
        }
        if lower < end && upper.is_none_or(|upper| start < upper) {
            part = TruncatedPart::Some;
        }
    }
    part
}

#[cfg(test)]
mod tests {
    use super::{truncated_part, Query, TruncatedPart};

    const RANGES: [(&[u8], &[u8]); 2] = [(b"b", b"d"), (b"f", b"g")];

    #[test]
    fn should_tell_how_much_of_a_scan_is_truncated() {
        // Arrange
        let bounds = |start: &'static [u8], end: &'static [u8]| {
            Query::new().start_key(start.into()).end_key(end.into())
        };
        let scans = [
            (Query::new(), TruncatedPart::Some),
            (bounds(b"a", b"b"), TruncatedPart::None),
            (bounds(b"d", b"f"), TruncatedPart::None),
            (bounds(b"b", b"d"), TruncatedPart::Whole),
            (bounds(b"c", b"c1"), TruncatedPart::Whole),
            (bounds(b"c", b"d1"), TruncatedPart::Some),
            (bounds(b"a", b"c"), TruncatedPart::Some),
            (
                Query::new().prefix(b"c".as_slice().into()),
                TruncatedPart::Whole,
            ),
            (
                Query::new().prefix(b"e".as_slice().into()),
                TruncatedPart::None,
            ),
            (
                bounds(b"a", b"z").prefix(b"f".as_slice().into()),
                TruncatedPart::Whole,
            ),
            (
                Query::new().start_key(b"g".as_slice().into()),
                TruncatedPart::None,
            ),
            (
                Query::new().start_key(b"f1".as_slice().into()),
                TruncatedPart::Some,
            ),
        ];

        for (query, expected) in scans {
            // Act
            let part = truncated_part(RANGES.into_iter(), &query);

            // Assert
            assert_eq!(part, expected, "{query:?}");
        }
    }
}
