//! Aliases and name lookups shared by rows with equal entry names.
use std::collections::HashMap;
use std::mem::size_of;
use std::sync::{Arc, OnceLock};

use super::{BatchRow, RowAliases, RowEntries};
use cassie_core::types::{ColumnName, Value};
use cassie_runtime::memory::retained::{add, hash_table_bytes, mul};
use cassie_runtime::CassieError;

/// What a row's names resolve to. The lookup depends on the entry names, so
/// only rows with the same names in the same order may share a shape.
#[derive(Debug, Default)]
pub(super) struct RowShape {
    aliases: RowAliases,
    /// Hashed with a random seed, since users choose the names.
    lookup: OnceLock<HashMap<ColumnName, usize, foldhash::fast::RandomState>>,
    /// Built for a relation's rows, whose operator charges it once.
    shared: bool,
}

impl RowShape {
    pub(super) fn new(aliases: RowAliases, shared: bool) -> Self {
        Self {
            aliases,
            lookup: OnceLock::new(),
            shared,
        }
    }

    pub(super) fn is_shared(&self) -> bool {
        self.shared
    }

    pub(super) fn aliases(&self) -> &[(ColumnName, usize)] {
        &self.aliases
    }

    /// The first entry named `name`, else the first such alias.
    pub(super) fn index_of(&self, values: &[(ColumnName, Value)], name: &str) -> Option<usize> {
        self.lookup
            .get_or_init(|| {
                let mut lookup = HashMap::with_capacity_and_hasher(
                    values.len() + self.aliases.len(),
                    foldhash::fast::RandomState::default(),
                );
                let entries = values
                    .iter()
                    .enumerate()
                    .map(|(index, (name, _))| (name, index));
                let aliases = self.aliases.iter().map(|(name, index)| (name, *index));
                for (name, index) in entries.chain(aliases) {
                    lookup.entry(name.clone()).or_insert(index);
                }
                lookup
            })
            .get(name)
            .copied()
    }

    pub(super) fn lookup_initialized(&self) -> bool {
        self.lookup.get().is_some()
    }

    pub(super) fn heap_bytes(&self) -> Result<usize, CassieError> {
        let mut bytes = add(
            BatchRow::SHAPE_BYTES,
            mul(self.aliases.capacity(), size_of::<(ColumnName, usize)>())?,
        )?;
        for (name, _) in &self.aliases {
            bytes = add(bytes, ColumnName::text_bytes(name.len()))?;
        }
        if let Some(lookup) = self.lookup.get() {
            bytes = add(
                bytes,
                hash_table_bytes::<(ColumnName, usize)>(lookup.capacity())?,
            )?;
        }
        Ok(bytes)
    }
}

impl BatchRow {
    /// One shape's own allocation, before its aliases and lookup.
    pub const SHAPE_BYTES: usize = size_of::<RowShape>() + 2 * size_of::<usize>();

    /// Whether both rows carry the same entry names and aliases in the same order.
    #[must_use]
    pub fn has_names_of(&self, other: &Self) -> bool {
        let same_shape = match (self.shape.get(), other.shape.get()) {
            (Some(left), Some(right)) if Arc::ptr_eq(left, right) => true,
            _ => self.aliases() == other.aliases(),
        };
        same_shape
            && self.values.len() == other.values.len()
            && self
                .values
                .iter()
                .zip(&other.values)
                .all(|((left, _), (right, _))| left == right)
    }

    pub(super) fn set_aliases(&mut self, aliases: RowAliases) {
        self.shape = OnceLock::new();
        if !aliases.is_empty() {
            self.shape = OnceLock::from(Arc::new(RowShape::new(aliases, false)));
        }
    }

    /// Drops a lookup that an entry change made stale and keeps the aliases.
    pub(super) fn forget_lookup(&mut self) {
        if self.lookup_initialized() || self.shape.get().is_some() {
            self.set_aliases(self.aliases().to_vec());
        }
    }
}

/// The shape of rows that have no aliases and are built with the same entry names.
#[derive(Debug, Clone)]
pub struct SharedShape(Arc<RowShape>);

impl Default for SharedShape {
    fn default() -> Self {
        Self(Arc::new(RowShape::new(Vec::new(), true)))
    }
}

impl SharedShape {
    /// A row whose names must be the ones every other row of this shape has.
    #[must_use]
    pub fn row(&self, values: RowEntries) -> BatchRow {
        let mut row = BatchRow::from_projected_values(values);
        row.shape = OnceLock::from(Arc::clone(&self.0));
        row
    }

    /// Whether rows this wide would each build a lookup if they shared none.
    #[must_use]
    pub const fn saves_a_lookup(names: usize) -> bool {
        names > super::LINEAR_LOOKUP_NAMES
    }

    /// The shape and the lookup its rows may build between them.
    ///
    /// # Errors
    /// Returns retained-memory accounting overflow.
    pub fn bytes(names: usize) -> Result<usize, CassieError> {
        if names <= super::LINEAR_LOOKUP_NAMES {
            return Ok(BatchRow::SHAPE_BYTES);
        }
        add(
            BatchRow::SHAPE_BYTES,
            hash_table_bytes::<(ColumnName, usize)>(names)?,
        )
    }
}

/// Gives consecutive rows with equal names one copy of those names and one
/// shape, so a relation's names are stored once instead of once for each row.
#[derive(Debug, Default)]
pub struct ShapeCache {
    names: Vec<ColumnName>,
    source: Option<Arc<RowShape>>,
    shape: Option<Arc<RowShape>>,
}

impl ShapeCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the row's aliases with `aliases(entries, existing aliases)`,
    /// which must depend on nothing but the names it is given.
    #[must_use]
    pub fn realias(
        &mut self,
        mut row: BatchRow,
        aliases: impl FnOnce(&RowEntries, &[(ColumnName, usize)]) -> RowAliases,
    ) -> BatchRow {
        if let Some(shape) = self.shape.as_ref().filter(|_| self.matches(&row)) {
            for ((name, _), shared) in row.values.iter_mut().zip(&self.names) {
                name.clone_from(shared);
            }
            row.shape = OnceLock::from(Arc::clone(shape));
            return row;
        }
        let shape = Arc::new(RowShape::new(aliases(&row.values, row.aliases()), true));
        self.names = row.values.iter().map(|(name, _)| name.clone()).collect();
        self.source = row.shape.take();
        self.shape = Some(Arc::clone(&shape));
        row.shape = OnceLock::from(shape);
        row
    }

    /// Whether [`Self::realias`] would give `row` the shape it already holds.
    #[must_use]
    pub fn covers(&self, row: &BatchRow) -> bool {
        self.shape.is_some() && self.matches(row)
    }

    fn matches(&self, row: &BatchRow) -> bool {
        let same_source = match (&self.source, row.shape.get()) {
            (None, None) => true,
            (Some(source), Some(shape)) => {
                Arc::ptr_eq(source, shape) || source.aliases == shape.aliases
            }
            (Some(shape), None) | (None, Some(shape)) => shape.aliases.is_empty(),
        };
        same_source
            && self.names.len() == row.values.len()
            && self
                .names
                .iter()
                .zip(&row.values)
                .all(|(shared, (name, _))| shared == name)
    }
}

/// Appends one column, read by its name or its alias, to a relation's rows.
#[derive(Debug)]
pub struct ColumnAppender {
    name: ColumnName,
    alias: ColumnName,
    shapes: ShapeCache,
}

impl ColumnAppender {
    #[must_use]
    pub fn new(name: &str, alias: &str) -> Self {
        Self {
            name: name.into(),
            alias: alias.into(),
            shapes: ShapeCache::new(),
        }
    }

    /// # Errors
    /// Returns a resource-limit error when the row cannot grow by one value.
    pub fn append(&mut self, row: &mut BatchRow, value: Value) -> Result<(), CassieError> {
        row.values.try_reserve_exact(1).map_err(|error| {
            CassieError::ResourceLimit(format!("unable to retain window output slot: {error}"))
        })?;
        let index = row.values.len();
        row.values.push((self.name.clone(), value));
        let owned = std::mem::replace(row, BatchRow::from_projected_values(Vec::new()));
        *row = self.shapes.realias(owned, |_, aliases| {
            let mut aliases = aliases.to_vec();
            aliases.push((self.alias.clone(), index));
            aliases
        });
        Ok(())
    }
}

#[cfg(test)]
#[path = "shape_tests.rs"]
mod tests;
