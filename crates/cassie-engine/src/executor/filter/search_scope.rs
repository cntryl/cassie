//! The settings of the columns that a write searches. A write evaluates its
//! expressions in many places, which pass no search context; each finds here
//! the settings of the column that it searches. A nested query hides them: its
//! columns are its own, also when they have the same names.

use super::SearchContext;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// Each searched column, as written, with the settings of its table.
pub(crate) type ColumnSettings = HashMap<String, Rc<SearchContext>>;

thread_local! {
    static ACTIVE: RefCell<Option<ColumnSettings>> = const { RefCell::new(None) };
}

/// The settings of the running write, until dropped.
#[must_use]
pub(crate) struct SearchScope {
    enclosing: Option<ColumnSettings>,
}

impl SearchScope {
    /// No settings, for a query that runs inside a write.
    pub(crate) fn nested() -> Self {
        Self {
            enclosing: ACTIVE.take(),
        }
    }
}

impl SearchScope {
    pub(crate) fn enter(settings: ColumnSettings) -> Self {
        Self {
            enclosing: ACTIVE.replace(Some(settings)),
        }
    }
}

impl Drop for SearchScope {
    fn drop(&mut self) {
        ACTIVE.set(self.enclosing.take());
    }
}

/// The settings of the column `field` in the running write.
pub(super) fn settings_of(field: &str) -> Option<Rc<SearchContext>> {
    ACTIVE.with_borrow(|settings| settings.as_ref()?.get(field).cloned())
}
