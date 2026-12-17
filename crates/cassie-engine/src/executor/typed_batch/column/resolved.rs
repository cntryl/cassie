//! Column lanes resolved through their views once, then read directly.
//!
//! [`Column::cell`] checks the domain and validity and matches the storage at
//! every view layer, for every read. A join's output columns are a gather over
//! a stored column (or over a dictionary of one), so each read pays that for
//! two or three layers. [`Lanes`] looks through the layers once, for the
//! shapes where every layer is fully valid, and answers a position with the
//! same cell [`Column::cell`] would, or the same error.

use super::{invalid, Cell, Column, QueryError, Storage, Validity};
use crate::types::Value;

/// The distinct values a dictionary's codes select.
pub(crate) enum Entries<'a> {
    Integer(&'a [i64]),
    Scalar(&'a [Value]),
    Text {
        bytes: &'a str,
        offsets: &'a [usize],
    },
}

/// The readable lanes of a fully valid column, seen through its views.
pub(crate) enum Lanes<'a> {
    Integer(&'a [i64]),
    GatheredInteger {
        positions: &'a [usize],
        values: &'a [i64],
    },
    /// A dictionary's codes, read through a gather when `positions` is set.
    Coded {
        positions: Option<&'a [usize]>,
        codes: &'a [usize],
        entries: Entries<'a>,
    },
}

fn outside() -> QueryError {
    invalid("column lane is outside domain")
}

impl<'a> Lanes<'a> {
    /// A number that is equal for two positions of one column whenever their
    /// cells are equal: the integer itself, or the dictionary code. Unequal
    /// numbers say nothing, as two codes may hold equal values.
    #[inline]
    pub(crate) fn identity(&self, position: usize) -> Option<u64> {
        match self {
            Self::Integer(values) => values.get(position).map(|value| value.cast_unsigned()),
            Self::GatheredInteger { positions, values } => positions
                .get(position)
                .and_then(|parent| values.get(*parent))
                .map(|value| value.cast_unsigned()),
            Self::Coded {
                positions, codes, ..
            } => {
                let parent = match positions {
                    Some(positions) => *positions.get(position)?,
                    None => position,
                };
                codes.get(parent).and_then(|code| u64::try_from(*code).ok())
            }
        }
    }

    /// The cell at `position` of the column these lanes were resolved from.
    ///
    /// # Errors
    /// Returns an invalid-column error when `position` is outside the domain.
    #[inline]
    pub(crate) fn cell(&self, position: usize) -> Result<Cell<'a>, QueryError> {
        self.lookup(position).ok_or_else(outside)
    }

    #[inline]
    fn lookup(&self, position: usize) -> Option<Cell<'a>> {
        match self {
            Self::Integer(values) => values.get(position).map(|value| Cell::Integer(*value)),
            Self::GatheredInteger { positions, values } => positions
                .get(position)
                .and_then(|parent| values.get(*parent))
                .map(|value| Cell::Integer(*value)),
            Self::Coded {
                positions,
                codes,
                entries,
            } => {
                let parent = match positions {
                    Some(positions) => *positions.get(position)?,
                    None => position,
                };
                let code = *codes.get(parent)?;
                match entries {
                    Entries::Integer(values) => values.get(code).map(|value| Cell::Integer(*value)),
                    Entries::Scalar(values) => values.get(code).map(Cell::Scalar),
                    Entries::Text { bytes, offsets } => bytes
                        .get(*offsets.get(code)?..*offsets.get(code + 1)?)
                        .map(Cell::Text),
                }
            }
        }
    }
}

impl Column {
    /// Direct lanes for a fully valid integer column or dictionary, or a
    /// gather of one; `None` for any other shape, which keeps reading through
    /// [`Column::cell`].
    pub(crate) fn lanes(&self) -> Option<Lanes<'_>> {
        let data = self.0.get();
        if !matches!(data.validity, Validity::AllValid) {
            return None;
        }
        match &data.storage {
            Storage::Integer(values) => Some(Lanes::Integer(values.get(..data.domain)?)),
            Storage::Dictionary { entries, codes } => Some(Lanes::Coded {
                positions: None,
                codes: codes.get().get(..data.domain)?,
                entries: entries.resolved_entries()?,
            }),
            Storage::Gather { parent, positions } => {
                let positions = positions.get().get(..data.domain)?;
                let parent = parent.0.get();
                if !matches!(parent.validity, Validity::AllValid) {
                    return None;
                }
                match &parent.storage {
                    Storage::Integer(values) => Some(Lanes::GatheredInteger {
                        positions,
                        values: values.get(..parent.domain)?,
                    }),
                    Storage::Dictionary { entries, codes } => Some(Lanes::Coded {
                        positions: Some(positions),
                        codes: codes.get().get(..parent.domain)?,
                        entries: entries.resolved_entries()?,
                    }),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn resolved_entries(&self) -> Option<Entries<'_>> {
        let data = self.0.get();
        if !matches!(data.validity, Validity::AllValid) {
            return None;
        }
        match &data.storage {
            Storage::Integer(values) => Some(Entries::Integer(values.get(..data.domain)?)),
            Storage::Scalar(values) => Some(Entries::Scalar(values.get(..data.domain)?)),
            Storage::Utf8 { bytes, offsets } => Some(Entries::Text {
                bytes,
                offsets: offsets.get(..=data.domain)?,
            }),
            _ => None,
        }
    }
}
