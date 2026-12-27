//! Each transaction keeps its own claim history. A savepoint freezes the
//! mutable tail by moving it into a shared segment. Other owners never need
//! to inspect the history to test a key for contention.

use std::collections::BTreeSet;
use std::mem::size_of;
use std::sync::Arc;

use super::{RowTransactionKey, UniqueTransactionKey};

/// Net changes since the previous mark. Repeating a claim does not move it
/// across a mark. A speculative release and a reacquisition cancel out.
#[derive(Debug, Clone, Default)]
pub(super) struct Changes {
    pub(super) keys: BTreeSet<UniqueTransactionKey>,
    pub(super) rows: BTreeSet<RowTransactionKey>,
    pub(super) released: BTreeSet<UniqueTransactionKey>,
}

impl Changes {
    pub(super) fn claim(&mut self, key: UniqueTransactionKey) {
        if !self.released.remove(&key) {
            self.keys.insert(key);
        }
    }

    pub(super) fn release(&mut self, key: UniqueTransactionKey) {
        if !self.keys.remove(&key) {
            self.released.insert(key);
        }
    }

    fn len(&self) -> usize {
        self.keys.len() + self.rows.len() + self.released.len()
    }

    /// Adjacent deltas for the same owner can only cancel or be disjoint.
    /// Move the smaller set into the larger one so a one-row event never
    /// rebuilds the preceding transaction's claims on RELEASE SAVEPOINT.
    fn combine(&mut self, mut other: Self) {
        if self.len() < other.len() {
            std::mem::swap(self, &mut other);
        }
        for key in other.keys {
            self.claim(key);
        }
        for key in other.released {
            self.release(key);
        }
        self.rows.extend(other.rows);
    }
}

#[derive(Debug)]
struct Segment {
    previous: ClaimMark,
    changes: Changes,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ClaimMark(Option<Arc<Segment>>);

impl ClaimMark {
    /// A savepoint may create one shared segment. Its key sets already belong
    /// to the owner and move intact into that segment.
    pub(crate) const SEGMENT_BYTES: usize = size_of::<Segment>() + 2 * size_of::<usize>();

    fn same_prefix(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(left), Some(right)) => Arc::ptr_eq(left, right),
            (None, None) => true,
            _ => false,
        }
    }

    fn segments(&self) -> impl Iterator<Item = &Changes> {
        std::iter::successors(self.0.as_deref(), |segment| segment.previous.0.as_deref())
            .map(|segment| &segment.changes)
    }

    /// Used when an owner was retired separately from the savepoint.
    pub(super) fn snapshot(&self) -> Changes {
        let mut claims = Changes::default();
        for changes in self.segments() {
            claims.combine(changes.clone());
        }
        claims
    }
}

#[derive(Debug, Default)]
pub(super) struct OwnerClaims {
    prefix: ClaimMark,
    pub(super) tail: Changes,
}

impl OwnerClaims {
    pub(super) fn at(mark: &ClaimMark) -> Self {
        Self {
            prefix: mark.clone(),
            tail: Changes::default(),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.prefix.0.is_none() && self.tail.len() == 0
    }

    pub(super) fn mark(&mut self) -> ClaimMark {
        if self.tail.len() != 0 {
            self.prefix = ClaimMark(Some(Arc::new(Segment {
                previous: std::mem::take(&mut self.prefix),
                changes: std::mem::take(&mut self.tail),
            })));
        }
        self.prefix.clone()
    }

    /// Do not retain a segment for every released savepoint in a long
    /// transaction. Stop at an older mark still held by the session or a fork.
    pub(super) fn compact(&mut self) {
        while let Some(segment) = self.prefix.0.take() {
            match Arc::try_unwrap(segment) {
                Ok(segment) => {
                    self.prefix = segment.previous;
                    self.tail.combine(segment.changes);
                }
                Err(shared) => {
                    self.prefix.0 = Some(shared);
                    break;
                }
            }
        }
    }

    /// Ordinary rollback only needs the added claims. An intervening release
    /// or a different history requires checking the original prefix again.
    pub(super) fn additions_since<'a>(
        &'a self,
        mark: &'a ClaimMark,
    ) -> Option<impl Iterator<Item = &'a Changes>> {
        if !self.tail.released.is_empty() {
            return None;
        }
        let mut prefix = &self.prefix;
        while !prefix.same_prefix(mark) {
            let segment = prefix.0.as_deref()?;
            if !segment.changes.released.is_empty() {
                return None;
            }
            prefix = &segment.previous;
        }
        let later = std::iter::successors(Some(&self.prefix), |prefix| {
            prefix.0.as_deref().map(|segment| &segment.previous)
        })
        .take_while(|prefix| !prefix.same_prefix(mark))
        .filter_map(|prefix| prefix.0.as_deref().map(|segment| &segment.changes));
        Some(std::iter::once(&self.tail).chain(later))
    }

    pub(super) fn segments(&self) -> impl Iterator<Item = &Changes> {
        std::iter::once(&self.tail).chain(self.prefix.segments())
    }
}
