//! Lets one thread reach a restored database before it is published.

use std::cell::RefCell;

use cntryl_midge::ColumnFamilyHandle;

use super::{Midge, StagedDatabaseFamily};

thread_local! {
    static STAGED: RefCell<Option<StagedDatabaseFamily>> = const { RefCell::new(None) };
}

struct Leave;

impl Drop for Leave {
    fn drop(&mut self) {
        STAGED.with(|staged| staged.replace(None));
    }
}

/// Runs `operation` with `staged` in the place of a published database.
pub(in crate::adapter) fn with_staged_database<T>(
    staged: &StagedDatabaseFamily,
    operation: impl FnOnce() -> T,
) -> T {
    STAGED.with(|current| current.replace(Some(staged.clone())));
    let _leave = Leave;
    operation()
}

fn staged_name() -> Option<String> {
    STAGED.with(|staged| Some(staged.borrow().as_ref()?.metadata.name.clone()))
}

pub(super) fn staged_family(database: &str) -> Option<ColumnFamilyHandle> {
    STAGED.with(|staged| {
        let staged = staged.borrow();
        let staged = staged.as_ref()?;
        let is_staged = staged.metadata.name.eq_ignore_ascii_case(database);
        is_staged.then(|| staged.handle.clone())
    })
}

impl Midge {
    /// The published databases, and the one this thread restores.
    pub(in crate::adapter) fn database_names(&self) -> Vec<String> {
        let published = self.database_families.read();
        published.keys().cloned().chain(staged_name()).collect()
    }
}
