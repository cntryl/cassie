//! A sorted list, or one in the order of arrival, whose copies share every part
//! that neither has changed.
//!
//! A transaction keeps several versions of its staged rows at once: the current
//! one, one per savepoint and one per running statement. Copying this list
//! copies one pointer. A change replaces the one chunk it touches, so the other
//! versions keep theirs, and two versions are compared by skipping the chunks
//! they still share.

use std::cmp::Ordering;
use std::mem::size_of;
use std::sync::Arc;

/// Entries per chunk. The first change to a shared chunk copies this many.
const CHUNK_ENTRIES: usize = 64;

type Chunk<E> = Arc<Vec<E>>;

#[derive(Debug, Clone)]
pub(super) struct SharedList<E> {
    chunks: Arc<Vec<Chunk<E>>>,
    len: usize,
}

/// Where an entry is, or where a missing one belongs. The default is the start.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Position {
    chunk: usize,
    slot: usize,
}

impl<E> Default for SharedList<E> {
    fn default() -> Self {
        Self {
            chunks: Arc::default(),
            len: 0,
        }
    }
}

impl<E> SharedList<E> {
    /// One chunk with its shared header, and its slot in a directory that has
    /// just doubled while the previous one is still being copied.
    pub(super) const CHUNK_BYTES: usize = CHUNK_ENTRIES * size_of::<E>()
        + size_of::<Vec<E>>()
        + 2 * size_of::<usize>()
        + 3 * size_of::<Chunk<E>>();

    /// `directory_bytes` of a list to which `entries` entries were pushed.
    pub(super) const fn pushed_bytes(entries: usize) -> usize {
        entries.div_ceil(CHUNK_ENTRIES) * Self::CHUNK_BYTES
    }

    pub(super) const fn len(&self) -> usize {
        self.len
    }

    /// What this version keeps alive besides the entries' own heap data,
    /// including the chunks that other versions share.
    pub(super) fn directory_bytes(&self) -> usize {
        self.chunks.len() * Self::CHUNK_BYTES
    }

    /// Finds the entry for which `order` returns `Equal`. `order` compares an
    /// entry with the wanted one and must agree with the list's order.
    pub(super) fn search(&self, order: impl Fn(&E) -> Ordering) -> Result<Position, Position> {
        let chunk = self
            .chunks
            .partition_point(|chunk| order(&chunk[0]) != Ordering::Greater)
            .saturating_sub(1);
        match self.chunks.get(chunk) {
            Some(entries) => match entries.binary_search_by(order) {
                Ok(slot) => Ok(Position { chunk, slot }),
                Err(slot) => Err(Position { chunk, slot }),
            },
            None => Err(Position { chunk: 0, slot: 0 }),
        }
    }

    pub(super) fn get(&self, order: impl Fn(&E) -> Ordering) -> Option<&E> {
        self.search(order).ok().map(|at| self.at(at))
    }

    /// The entry that `search` found.
    pub(super) fn at(&self, at: Position) -> &E {
        &self.chunks[at.chunk][at.slot]
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &E> + '_ {
        self.chunks.iter().flat_map(|chunk| chunk.iter())
    }

    /// The first entry at or after `at`, and the position behind it.
    pub(super) fn entry_from(&self, at: Position) -> Option<(&E, Position)> {
        let entries = self.chunks.get(at.chunk)?;
        if let Some(entry) = entries.get(at.slot) {
            let next = Position {
                chunk: at.chunk,
                slot: at.slot + 1,
            };
            return Some((entry, next));
        }
        // Chunks are never empty.
        let next = Position {
            chunk: at.chunk + 1,
            slot: 1,
        };
        Some((&self.chunks.get(at.chunk + 1)?[0], next))
    }

    /// Where the first entry is that does not precede the wanted one. `order`
    /// compares an entry with the wanted one.
    pub(super) fn lower_bound(&self, order: impl Fn(&E) -> Ordering) -> Position {
        // No entry is equal, so the search ends between two of them.
        let (Ok(at) | Err(at)) = self.search(|entry| order(entry).then(Ordering::Greater));
        at
    }

    /// The position behind the last entry.
    pub(super) fn end(&self) -> Position {
        Position {
            chunk: self.chunks.len(),
            slot: 0,
        }
    }

    /// The entries from `start` up to `end`, readable from either side.
    pub(super) fn between(
        &self,
        start: Position,
        end: Position,
    ) -> impl DoubleEndedIterator<Item = &E> + '_ {
        let last = self.chunks.len().min(end.chunk + 1);
        self.chunks
            .get(start.chunk..last)
            .unwrap_or_default()
            .iter()
            .enumerate()
            .flat_map(move |(index, entries)| {
                let chunk = start.chunk + index;
                let from = if chunk == start.chunk { start.slot } else { 0 };
                let to = if chunk == end.chunk {
                    end.slot
                } else {
                    entries.len()
                };
                entries.get(from..to).unwrap_or_default()
            })
    }

    /// Visits every entry that differs between `base` and this version, in
    /// order, as `(before, after)`. Chunks both versions share are skipped.
    pub(super) fn differences<'a, Error>(
        &'a self,
        base: &'a Self,
        order: impl Fn(&E, &E) -> Ordering,
        mut visit: impl FnMut(Option<&'a E>, Option<&'a E>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut before = Cursor::new(base);
        let mut after = Cursor::new(self);
        loop {
            if before.skip_shared_chunk(&mut after) {
                continue;
            }
            match (before.peek(), after.peek()) {
                (None, None) => return Ok(()),
                (Some(old), None) => {
                    visit(Some(old), None)?;
                    before.advance();
                }
                (None, Some(new)) => {
                    visit(None, Some(new))?;
                    after.advance();
                }
                (Some(old), Some(new)) => match order(old, new) {
                    Ordering::Less => {
                        visit(Some(old), None)?;
                        before.advance();
                    }
                    Ordering::Greater => {
                        visit(None, Some(new))?;
                        after.advance();
                    }
                    Ordering::Equal => {
                        visit(Some(old), Some(new))?;
                        before.advance();
                        after.advance();
                    }
                },
            }
        }
    }
}

impl<E: Clone> SharedList<E> {
    /// Adds an entry behind the last one.
    pub(super) fn push(&mut self, entry: E) {
        self.len += 1;
        let chunks = Arc::make_mut(&mut self.chunks);
        match chunks.last_mut() {
            Some(chunk) if chunk.len() < CHUNK_ENTRIES => own_chunk(chunk).push(entry),
            _ => {
                let mut entries = Vec::with_capacity(CHUNK_ENTRIES);
                entries.push(entry);
                chunks.push(Arc::new(entries));
            }
        }
    }

    /// Adds an entry where `search` said a missing one belongs.
    pub(super) fn insert(&mut self, at: Position, entry: E) {
        self.len += 1;
        let chunks = Arc::make_mut(&mut self.chunks);
        let last = at.chunk + 1 == chunks.len();
        let Some(chunk) = chunks.get_mut(at.chunk) else {
            let mut entries = Vec::with_capacity(CHUNK_ENTRIES);
            entries.push(entry);
            chunks.push(Arc::new(entries));
            return;
        };
        let entries = own_chunk(chunk);
        if entries.len() < CHUNK_ENTRIES {
            entries.insert(at.slot, entry);
            return;
        }
        // Entries that arrive in order fill their chunks. Splitting the last
        // chunk evenly would leave each one half empty behind them.
        let keep = if last && at.slot == CHUNK_ENTRIES {
            CHUNK_ENTRIES
        } else {
            CHUNK_ENTRIES / 2
        };
        let mut tail = Vec::with_capacity(CHUNK_ENTRIES);
        tail.extend(entries.drain(keep..));
        if at.slot <= entries.len() && entries.len() < CHUNK_ENTRIES {
            entries.insert(at.slot, entry);
        } else {
            tail.insert(at.slot - keep, entry);
        }
        chunks.insert(at.chunk + 1, Arc::new(tail));
    }

    /// Exchanges the entry `search` found.
    pub(super) fn replace(&mut self, at: Position, entry: E) -> E {
        let chunks = Arc::make_mut(&mut self.chunks);
        std::mem::replace(&mut own_chunk(&mut chunks[at.chunk])[at.slot], entry)
    }

    /// Removes the entry `search` found.
    pub(super) fn remove(&mut self, at: Position) -> E {
        self.len -= 1;
        let chunks = Arc::make_mut(&mut self.chunks);
        let entries = own_chunk(&mut chunks[at.chunk]);
        let removed = entries.remove(at.slot);
        if entries.is_empty() {
            chunks.remove(at.chunk);
        }
        removed
    }

    /// Rebuilds every entry, keeping their order.
    pub(super) fn try_map<Error>(
        &self,
        mut map: impl FnMut(&E) -> Result<E, Error>,
    ) -> Result<Self, Error> {
        let chunks = self
            .chunks
            .iter()
            .map(|chunk| {
                let mut entries = Vec::with_capacity(CHUNK_ENTRIES);
                for entry in chunk.iter() {
                    entries.push(map(entry)?);
                }
                Ok(Arc::new(entries))
            })
            .collect::<Result<Vec<_>, Error>>()?;
        Ok(Self {
            chunks: Arc::new(chunks),
            len: self.len,
        })
    }
}

/// The chunk's entries, copied first when another version shares them. The copy
/// keeps a full chunk's capacity, which is what `CHUNK_BYTES` accounts for.
fn own_chunk<E: Clone>(chunk: &mut Chunk<E>) -> &mut Vec<E> {
    if Arc::get_mut(chunk).is_none() {
        let mut entries = Vec::with_capacity(CHUNK_ENTRIES);
        entries.extend_from_slice(chunk);
        *chunk = Arc::new(entries);
    }
    Arc::get_mut(chunk).expect("unshared chunk")
}

struct Cursor<'a, E> {
    chunks: &'a [Chunk<E>],
    slot: usize,
}

impl<'a, E> Cursor<'a, E> {
    fn new(list: &'a SharedList<E>) -> Self {
        Self {
            chunks: &list.chunks,
            slot: 0,
        }
    }

    fn peek(&self) -> Option<&'a E> {
        self.chunks.first().map(|chunk| &chunk[self.slot])
    }

    fn advance(&mut self) {
        self.slot += 1;
        if self.slot == self.chunks[0].len() {
            self.next_chunk();
        }
    }

    fn next_chunk(&mut self) {
        self.chunks = &self.chunks[1..];
        self.slot = 0;
    }

    fn skip_shared_chunk(&mut self, other: &mut Self) -> bool {
        let shared = self.slot == 0
            && other.slot == 0
            && matches!(
                (self.chunks.first(), other.chunks.first()),
                (Some(one), Some(two)) if Arc::ptr_eq(one, two)
            );
        if shared {
            self.next_chunk();
            other.next_chunk();
        }
        shared
    }
}

#[cfg(test)]
#[path = "shared_list_tests.rs"]
mod tests;
