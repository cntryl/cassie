//! What admission keeps for the check of the rows that a write locked.
//!
//! `PostgreSQL` evaluates the condition of a write again only for a row that
//! another transaction changed while the statement waited for it. Cassie checks
//! every locked row. That gives the same answer unless the condition calls
//! something volatile, so admission notes the rows that such a condition
//! selected, as they were then.

use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::fmt::Write;
use std::hash::Hasher;
use std::mem::size_of;

use super::super::super::volatile_plan_inspection::expression_evaluates_volatile;
use super::super::{
    check_timeout, row_id_from_batch_row, row_id_ref_from_batch_row, BatchRow, QueryError,
};
use crate::catalog::Catalog;
use crate::sql::ast::Expr;
use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};
use cassie_runtime::memory::retained::add;

/// The rows that a volatile condition selected. Empty for any other condition,
/// which is evaluated again for every locked row.
#[derive(Default)]
pub(in crate::executor::execution) struct SelectedRows {
    /// A digest of each row, by its identity.
    rows: HashMap<String, u64>,
    _memory: Option<QueryMemoryReservation>,
}

impl SelectedRows {
    /// Notes `rows`, which `condition` selected, when evaluating it again could
    /// leave out one that has not changed.
    pub(in crate::executor::execution) fn of<'a>(
        condition: Option<&Expr>,
        rows: impl IntoIterator<Item = &'a BatchRow>,
        catalog: &Catalog,
        controls: &QueryExecutionControls,
    ) -> Result<Self, QueryError> {
        if !condition.is_some_and(|condition| expression_evaluates_volatile(condition, catalog)) {
            return Ok(Self::default());
        }
        let mut memory = controls.reserve_query_memory(0)?;
        let mut selected = HashMap::new();
        for row in rows {
            check_timeout(controls)?;
            let id = row_id_from_batch_row(row)?;
            memory.try_grow(add(size_of::<(String, u64)>(), id.capacity())?)?;
            selected.insert(id, digest(row));
        }
        Ok(Self {
            rows: selected,
            _memory: Some(memory),
        })
    }

    pub(in crate::executor::execution) fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Whether `row` is one of these rows and holds what it held when it was
    /// selected. The condition is not evaluated again for such a row.
    pub(in crate::executor::execution) fn still_holds(&self, row: &BatchRow) -> bool {
        if self.is_empty() {
            return false;
        }
        row_id_ref_from_batch_row(row)
            .ok()
            .and_then(|id| self.rows.get(id))
            .is_some_and(|selected| *selected == digest(row))
    }
}

/// A digest of what `row` holds. It is taken over the printed values, because
/// `NaN` does not equal itself and equal numbers can differ in scale.
fn digest(row: &BatchRow) -> u64 {
    let mut printed = Digest(DefaultHasher::new());
    // Writing into a hasher cannot fail.
    write!(printed, "{:?}", row.entries()).ok();
    printed.0.finish()
}

struct Digest(DefaultHasher);

impl Write for Digest {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        self.0.write(text.as_bytes());
        Ok(())
    }
}
