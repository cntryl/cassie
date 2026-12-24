//! Keeps COMMIT of staged rows apart from an `ALTER TABLE` that publishes as it
//! runs (#2011).
//!
//! Outside a transaction `ALTER TABLE` changes storage before the catalog. A
//! COMMIT in between would compare its rows with a definition that storage no
//! longer has. COMMITs run beside each other, and so do alterations, which order
//! themselves by the storage write gates. Only the two kinds exclude each other.
//!
//! Either side is taken after the catalog publication lock and before any
//! storage write gate.

use std::time::Duration;

use parking_lot::{Condvar, Mutex};

use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;

/// Interval at which a waiting alteration re-checks cancellation and deadline.
const WAIT_SLICE: Duration = Duration::from_millis(2);

#[derive(Debug, Default)]
pub(crate) struct TableAlteration {
    state: Mutex<Running>,
    changed: Condvar,
}

#[derive(Debug, Default)]
struct Running {
    commits: usize,
    alterations: usize,
    /// Alterations that wait for the running COMMITs. They hold back new ones,
    /// so that overlapping COMMITs cannot delay an alteration forever.
    waiting: usize,
}

impl Running {
    const fn admits_commit(&self) -> bool {
        self.alterations == 0 && self.waiting == 0
    }
}

/// Keeps alterations out while a COMMIT checks and publishes its rows.
#[derive(Debug)]
#[must_use = "dropping the permit lets alterations run"]
pub(crate) struct CommitPermit<'a>(&'a TableAlteration);

/// Keeps COMMITs of staged rows out while an `ALTER TABLE` runs.
#[derive(Debug)]
#[must_use = "dropping the permit lets commits run"]
pub(crate) struct AlterationPermit<'a>(&'a TableAlteration);

impl TableAlteration {
    /// Admits a COMMIT unless an alteration still runs or waits after `limit`.
    pub(crate) fn try_commit_for(&self, limit: Duration) -> Option<CommitPermit<'_>> {
        let mut running = self.state.lock();
        if !running.admits_commit() {
            self.changed
                .wait_while_for(&mut running, |running| !running.admits_commit(), limit);
            if !running.admits_commit() {
                return None;
            }
        }
        running.commits += 1;
        Some(CommitPermit(self))
    }

    /// Waits for the running COMMITs, then keeps new ones out.
    ///
    /// # Errors
    ///
    /// Returns the cancellation or deadline error of the waiting statement.
    pub(crate) fn alter(
        &self,
        controls: &QueryExecutionControls,
    ) -> Result<AlterationPermit<'_>, CassieError> {
        let mut running = self.state.lock();
        running.waiting += 1;
        let outcome = loop {
            if let Err(error) = controls.check_interruption() {
                break Err(error);
            }
            if running.commits == 0 {
                break Ok(());
            }
            self.changed.wait_for(&mut running, WAIT_SLICE);
        };
        running.waiting -= 1;
        if let Err(error) = outcome {
            self.changed.notify_all();
            return Err(error);
        }
        running.alterations += 1;
        Ok(AlterationPermit(self))
    }
}

impl Drop for CommitPermit<'_> {
    fn drop(&mut self) {
        self.0.state.lock().commits -= 1;
        self.0.changed.notify_all();
    }
}

impl Drop for AlterationPermit<'_> {
    fn drop(&mut self) {
        self.0.state.lock().alterations -= 1;
        self.0.changed.notify_all();
    }
}

#[cfg(test)]
#[path = "table_alteration_tests.rs"]
mod tests;
