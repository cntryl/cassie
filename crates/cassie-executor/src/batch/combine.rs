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
    kept: Kept,
}

/// The entries that combined rows keep.
#[derive(Default)]
enum Kept {
    #[default]
    All,
    /// `(row, entry name)` pairs, in the order of the combined row.
    Listed(Vec<(usize, String)>),
    Named(Box<dyn Fn(&str) -> bool + Send + Sync>),
}

impl std::fmt::Debug for Kept {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::All => formatter.write_str("All"),
            Self::Listed(entries) => formatter.debug_tuple("Listed").field(entries).finish(),
            Self::Named(_) => formatter.write_str("Named"),
        }
    }
}

#[derive(Debug)]
struct Layout {
    sources: Vec<Source>,
    /// Where each combined entry comes from: a row and its entry.
    entries: Vec<(usize, usize)>,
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

    /// Keeps only the entries named by `kept`, in that order. A row without
    /// such an entry adds nothing for it.
    #[must_use]
    pub fn keeping(kept: Vec<(usize, String)>) -> Self {
        Self {
            layouts: Vec::new(),
            kept: Kept::Listed(kept),
        }
    }

    /// Keeps only the entries whose names `keeps` accepts.
    #[must_use]
    pub fn keeping_names(keeps: impl Fn(&str) -> bool + Send + Sync + 'static) -> Self {
        Self {
            layouts: Vec::new(),
            kept: Kept::Named(Box::new(keeps)),
        }
    }

    /// The rows' entries and aliases side by side. The result owns copies of
    /// the values and carries none of the rows' leases.
    pub fn combine(&mut self, rows: &[&BatchRow]) -> BatchRow {
        let layout = self.layout(rows);
        let values = layout
            .entries
            .iter()
            .map(|(row, entry)| rows[*row].values[*entry].clone())
            .collect();
        let mut combined = BatchRow::from_projected_values(values);
        combined.shape = OnceLock::from(Arc::clone(&layout.shape));
        combined.data_types.clone_from(&layout.types);
        combined
    }

    /// What the names and types of `rows` need the first time they are
    /// combined. Later rows of the same relations share them.
    ///
    /// # Errors
    /// Returns retained-memory accounting overflow.
    pub fn layout_bytes(&self, rows: &[&BatchRow]) -> Result<usize, CassieError> {
        if self.position(rows).is_some() {
            return Ok(0);
        }
        let (mut width, mut aliases, mut bytes) = (0_usize, 0_usize, 0);
        for row in rows {
            width = add(width, row.values.len())?;
            aliases = add(aliases, row.aliases().len())?;
            let names = row.values.iter().map(|(name, _)| name);
            for name in names.chain(row.aliases().iter().map(|(name, _)| name)) {
                bytes = add(bytes, ColumnName::text_bytes(name.len()))?;
            }
            if let Some(types) = &row.data_types {
                bytes = add(bytes, type_list_bytes(types)?)?;
            }
        }
        bytes = add(bytes, SharedShape::bytes(add(width, aliases)?)?)?;
        bytes = add(bytes, mul(aliases, 2 * size_of::<(ColumnName, usize)>())?)?;
        // The combiner keeps the names it compares later rows with.
        let entry = size_of::<ColumnName>() + 2 * size_of::<(usize, usize)>();
        bytes = add(bytes, mul(width, entry + size_of::<DataType>())?)?;
        add(
            bytes,
            add(
                size_of::<Layout>() + size_of::<Vec<DataType>>() + 2 * size_of::<usize>(),
                mul(rows.len(), size_of::<Source>())?,
            )?,
        )
    }

    /// What [`Self::combine`] allocates for one more row, beside its own slot.
    ///
    /// # Errors
    /// Returns retained-memory accounting overflow.
    pub fn row_bytes(&mut self, rows: &[&BatchRow]) -> Result<usize, CassieError> {
        let layout = self.layout(rows);
        layout.entries.iter().try_fold(
            mul(layout.entries.len(), size_of::<(ColumnName, Value)>())?,
            |bytes, (row, entry)| add(bytes, value_clone_bytes(&rows[*row].values[*entry].1)?),
        )
    }

    fn layout(&mut self, rows: &[&BatchRow]) -> &Layout {
        let position = self.position(rows).unwrap_or_else(|| {
            if self.layouts.len() == LAYOUTS {
                self.layouts.remove(0);
            }
            self.layouts.push(Layout::new(rows, &self.kept));
            self.layouts.len() - 1
        });
        &self.layouts[position]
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
    fn new(rows: &[&BatchRow], kept: &Kept) -> Self {
        let every = || {
            rows.iter().enumerate().flat_map(|(position, row)| {
                (0..row.values.len()).map(move |entry| (position, entry))
            })
        };
        let entries: Vec<(usize, usize)> = match kept {
            Kept::All => every().collect(),
            Kept::Named(keeps) => every()
                .filter(|(row, entry)| keeps(rows[*row].values[*entry].0.as_str()))
                .collect(),
            Kept::Listed(kept) => kept
                .iter()
                .filter_map(|(position, name)| {
                    let entry = rows
                        .get(*position)?
                        .values
                        .iter()
                        .position(|(entry, _)| entry == name.as_str())?;
                    Some((*position, entry))
                })
                .collect(),
        };
        let aliases = match kept {
            Kept::Listed(_) => Self::entry_aliases(rows, &entries),
            _ => Self::row_aliases(rows, &entries),
        };
        let types = rows.iter().any(|row| row.data_types.is_some()).then(|| {
            let types = entries.iter().map(|(row, entry)| {
                let declared = rows[*row].data_types().get(*entry);
                declared.cloned().unwrap_or(DataType::Null)
            });
            Arc::new(types.collect::<Vec<_>>())
        });
        Self {
            sources: rows.iter().map(|row| Source::new(row)).collect(),
            entries,
            shape: Arc::new(RowShape::new(aliases, true)),
            types,
        }
    }

    /// Each entry's aliases in turn.
    fn entry_aliases(rows: &[&BatchRow], entries: &[(usize, usize)]) -> Vec<(ColumnName, usize)> {
        let mut aliases = Vec::new();
        for (at, (row, entry)) in entries.iter().enumerate() {
            let own = rows[*row].aliases().iter();
            aliases.extend(
                own.filter(|(_, aliased)| aliased == entry)
                    .map(|(alias, _)| (alias.clone(), at)),
            );
        }
        aliases
    }

    /// Each row's aliases in their own order, without those of dropped entries.
    fn row_aliases(rows: &[&BatchRow], entries: &[(usize, usize)]) -> Vec<(ColumnName, usize)> {
        let mut aliases = Vec::new();
        for (position, row) in rows.iter().enumerate() {
            let own = row.aliases().iter();
            aliases.extend(own.filter_map(|(name, index)| {
                let at = entries.binary_search(&(position, *index)).ok()?;
                Some((name.clone(), at))
            }));
        }
        aliases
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

#[cfg(test)]
#[path = "combine_tests.rs"]
mod tests;
