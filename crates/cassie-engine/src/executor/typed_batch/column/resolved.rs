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

/// What one position of a dictionary-coded column holds.
pub(crate) enum Slot {
    /// The position is outside the column's domain.
    Outside,
    /// A NULL lane.
    Null,
    Code(usize),
}

/// The validity a dictionary-coded column carries when something is NULL.
pub(crate) struct Nulls<'a> {
    /// The dictionary's own validity: a NULL lane.
    lanes: Option<&'a Validity>,
    /// The entries' validity: a NULL entry.
    entries: Option<&'a Validity>,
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
        /// Present only when a lane or an entry is NULL.
        nulls: Option<Box<Nulls<'a>>>,
    },
}

fn outside() -> QueryError {
    invalid("column lane is outside domain")
}

impl<'a> Nulls<'a> {
    fn of(lanes: Option<&'a Validity>, entries: Option<&'a Validity>) -> Option<Box<Self>> {
        (lanes.is_some() || entries.is_some()).then(|| Box::new(Self { lanes, entries }))
    }

    #[inline]
    fn lane_is_null(&self, parent: usize) -> bool {
        self.lanes
            .is_some_and(|validity| !validity.is_valid(parent))
    }

    #[inline]
    fn entry_is_null(&self, code: usize, entries: usize) -> bool {
        self.entries
            .is_some_and(|validity| code >= entries || !validity.is_valid(code))
    }
}

impl Entries<'_> {
    fn len(&self) -> usize {
        match self {
            Self::Integer(values) => values.len(),
            Self::Scalar(values) => values.len(),
            Self::Text { offsets, .. } => offsets.len().saturating_sub(1),
        }
    }
}

impl<'a> Lanes<'a> {
    /// How many distinct entries a dictionary-coded column holds, or `None`
    /// for any other shape.
    pub(crate) fn entry_count(&self) -> Option<usize> {
        match self {
            Self::Coded { entries, .. } => Some(entries.len()),
            _ => None,
        }
    }

    /// The cell of dictionary entry `code`.
    pub(crate) fn entry(&self, code: usize) -> Option<Cell<'a>> {
        let Self::Coded { entries, nulls, .. } = self else {
            return None;
        };
        if nulls
            .as_ref()
            .is_some_and(|nulls| nulls.entry_is_null(code, entries.len()))
        {
            return Some(Cell::Null);
        }
        match entries {
            Entries::Integer(values) => values.get(code).map(|value| Cell::Integer(*value)),
            Entries::Scalar(values) => values.get(code).map(Cell::Scalar),
            Entries::Text { bytes, offsets } => bytes
                .get(*offsets.get(code)?..*offsets.get(code + 1)?)
                .map(Cell::Text),
        }
    }

    /// Whether some lane of this dictionary-coded column is NULL.
    pub(crate) fn has_nulls(&self) -> bool {
        matches!(self, Self::Coded { nulls: Some(_), .. })
    }

    /// What `position` of a dictionary-coded column holds.
    #[inline]
    pub(crate) fn slot(&self, position: usize) -> Slot {
        let Self::Coded {
            positions,
            codes,
            nulls,
            ..
        } = self
        else {
            return Slot::Outside;
        };
        let parent = match positions {
            Some(positions) => positions.get(position).copied(),
            None => Some(position),
        };
        let Some(code) = parent.and_then(|parent| codes.get(parent)).copied() else {
            return Slot::Outside;
        };
        match (nulls, parent) {
            (Some(nulls), Some(parent)) if nulls.lane_is_null(parent) => Slot::Null,
            _ => Slot::Code(code),
        }
    }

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
            Self::Coded { .. } => match self.slot(position) {
                Slot::Code(code) => u64::try_from(code).ok(),
                // No dictionary code is this large, so NULL lanes share it.
                Slot::Null => Some(u64::MAX),
                Slot::Outside => None,
            },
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
                nulls,
            } => {
                let parent = match positions {
                    Some(positions) => *positions.get(position)?,
                    None => position,
                };
                let code = *codes.get(parent)?;
                if let Some(nulls) = nulls {
                    if nulls.lane_is_null(parent) || nulls.entry_is_null(code, entries.len()) {
                        return Some(Cell::Null);
                    }
                }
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
    /// Direct lanes for a fully valid integer column, a dictionary, or a gather
    /// of either; `None` for any other shape, which keeps reading through
    /// [`Column::cell`].
    pub(crate) fn lanes(&self) -> Option<Lanes<'_>> {
        let data = self.0.get();
        let all_valid = matches!(data.validity, Validity::AllValid);
        match &data.storage {
            Storage::Integer(values) if all_valid => {
                Some(Lanes::Integer(values.get(..data.domain)?))
            }
            Storage::Dictionary { entries, codes } => {
                let (entries, entry_validity) = entries.resolved_entries()?;
                Some(Lanes::Coded {
                    positions: None,
                    codes: codes.get().get(..data.domain)?,
                    entries,
                    nulls: Nulls::of((!all_valid).then_some(&data.validity), entry_validity),
                })
            }
            Storage::Gather { parent, positions } if all_valid => {
                let positions = positions.get().get(..data.domain)?;
                let parent = parent.0.get();
                let parent_valid = matches!(parent.validity, Validity::AllValid);
                match &parent.storage {
                    Storage::Integer(values) if parent_valid => Some(Lanes::GatheredInteger {
                        positions,
                        values: values.get(..parent.domain)?,
                    }),
                    Storage::Dictionary { entries, codes } => {
                        let (entries, entry_validity) = entries.resolved_entries()?;
                        Some(Lanes::Coded {
                            positions: Some(positions),
                            codes: codes.get().get(..parent.domain)?,
                            entries,
                            nulls: Nulls::of(
                                (!parent_valid).then_some(&parent.validity),
                                entry_validity,
                            ),
                        })
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// The entries of a dictionary, with their validity when some entry is NULL.
    fn resolved_entries(&self) -> Option<(Entries<'_>, Option<&Validity>)> {
        let data = self.0.get();
        let validity = (!matches!(data.validity, Validity::AllValid)).then_some(&data.validity);
        let entries = match &data.storage {
            Storage::Integer(values) => Entries::Integer(values.get(..data.domain)?),
            Storage::Scalar(values) => Entries::Scalar(values.get(..data.domain)?),
            Storage::Utf8 { bytes, offsets } => Entries::Text {
                bytes,
                offsets: offsets.get(..=data.domain)?,
            },
            _ => return None,
        };
        Some((entries, validity))
    }
}
