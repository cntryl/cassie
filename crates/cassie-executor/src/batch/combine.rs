//! Builds joined rows that share everything but their values.
use std::mem::size_of;
use std::sync::{Arc, OnceLock};

use super::lease::type_list_bytes;
use super::shape::RowShape;
use super::{BatchRow, SharedShape};
use cassie_core::types::{ColumnName, DataType, Value};
use cassie_runtime::memory::retained::{add, mul, value_clone_bytes};
use cassie_runtime::CassieError;

/// An outer join alternates between matched and null-extended rows.
const LAYOUTS: usize = 3;

/// Places rows side by side. Rows combined from the same relations share one
/// alias list, one name lookup and one type list.
#[derive(Debug, Default)]
pub struct RowCombiner {
    layouts: Vec<Layout>,
}

#[derive(Debug)]
struct Layout {
    sources: Vec<Source>,
    shape: Arc<RowShape>,
    types: Option<Arc<Vec<DataType>>>,
}

#[derive(Debug)]
struct Source {
    names: Vec<ColumnName>,
    shape: Option<Arc<RowShape>>,
    types: Option<Arc<Vec<DataType>>>,
}

impl RowCombiner {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The rows' entries and aliases side by side. The result owns copies of
    /// the values and carries none of the rows' leases.
    ///
    /// # Panics
    /// Never: the layout is found or added before it is read.
    pub fn combine(&mut self, rows: &[&BatchRow]) -> BatchRow {
        let position = self.position(rows).unwrap_or_else(|| {
            if self.layouts.len() == LAYOUTS {
                self.layouts.remove(0);
            }
            self.layouts.push(Layout::new(rows));
            self.layouts.len() - 1
        });
        let layout = &self.layouts[position];
        let mut values = Vec::with_capacity(width(rows));
        for row in rows {
            values.extend(row.values.iter().cloned());
        }
        let mut combined = BatchRow::from_projected_values(values);
        combined.shape = OnceLock::from(Arc::clone(&layout.shape));
        combined.data_types.clone_from(&layout.types);
        combined
    }

    /// What [`Self::combine`] allocates for `rows`, beside the row's own slot.
    ///
    /// # Errors
    /// Returns retained-memory accounting overflow.
    pub fn bytes(&self, rows: &[&BatchRow]) -> Result<usize, CassieError> {
        let width = width(rows);
        let mut bytes = mul(width, size_of::<(ColumnName, Value)>())?;
        for (_, value) in rows.iter().flat_map(|row| &row.values) {
            bytes = add(bytes, value_clone_bytes(value)?)?;
        }
        if self.position(rows).is_some() {
            return Ok(bytes);
        }
        let aliases = rows.iter().fold(0_usize, |count, row| {
            count.saturating_add(row.aliases().len())
        });
        bytes = add(bytes, SharedShape::bytes(add(width, aliases)?)?)?;
        bytes = add(bytes, mul(aliases, size_of::<(ColumnName, usize)>())?)?;
        // The combiner keeps the names it compares later rows with.
        bytes = add(bytes, mul(width, size_of::<ColumnName>())?)?;
        for types in rows.iter().filter_map(|row| row.data_types.as_ref()) {
            bytes = add(bytes, type_list_bytes(types)?)?;
        }
        add(bytes, mul(width, size_of::<DataType>())?)
    }

    fn position(&self, rows: &[&BatchRow]) -> Option<usize> {
        self.layouts.iter().position(|layout| {
            layout.sources.len() == rows.len()
                && layout
                    .sources
                    .iter()
                    .zip(rows)
                    .all(|(source, row)| source.matches(row))
        })
    }
}

impl Layout {
    fn new(rows: &[&BatchRow]) -> Self {
        let mut aliases = Vec::new();
        let mut offset = 0;
        for row in rows {
            aliases.extend(
                row.aliases()
                    .iter()
                    .map(|(name, index)| (name.clone(), offset + index)),
            );
            offset += row.values.len();
        }
        let types = rows.iter().any(|row| row.data_types.is_some()).then(|| {
            let mut types = Vec::with_capacity(offset);
            for row in rows {
                let declared = row.data_types();
                types.extend(
                    (0..row.values.len())
                        .map(|index| declared.get(index).cloned().unwrap_or(DataType::Null)),
                );
            }
            Arc::new(types)
        });
        Self {
            sources: rows.iter().map(|row| Source::new(row)).collect(),
            shape: Arc::new(RowShape::new(aliases, true)),
            types,
        }
    }
}

impl Source {
    fn new(row: &BatchRow) -> Self {
        Self {
            names: row.values.iter().map(|(name, _)| name.clone()).collect(),
            shape: row.shape.get().cloned(),
            types: row.data_types.clone(),
        }
    }

    fn matches(&self, row: &BatchRow) -> bool {
        let same_types = match (&self.types, &row.data_types) {
            (Some(left), Some(right)) => Arc::ptr_eq(left, right) || left == right,
            (None, None) => true,
            _ => false,
        };
        let shared = matches!(
            (&self.shape, row.shape.get()),
            (Some(left), Some(right)) if left.is_shared() && Arc::ptr_eq(left, right)
        );
        same_types
            && self.names.len() == row.values.len()
            // Only rows with equal names share a shape.
            && (shared
                || (self.shape.as_ref().map_or(&[][..], |shape| shape.aliases())
                    == row.aliases()
                    && self
                        .names
                        .iter()
                        .zip(&row.values)
                        .all(|(name, (other, _))| name == other)))
    }
}

fn width(rows: &[&BatchRow]) -> usize {
    rows.iter()
        .fold(0_usize, |width, row| width.saturating_add(row.values.len()))
}

#[cfg(test)]
#[path = "combine_tests.rs"]
mod tests;
