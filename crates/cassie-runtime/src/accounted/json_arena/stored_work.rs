//! Structural work in one synchronous stored-value parse. Cursor and UTF-8
//! byte checkpoints still call the full interruption check directly.

use std::cell::Cell;

use crate::controls::QueryExecutionControls;
use crate::CassieError;

const INTERVAL: usize = 128;

thread_local! {
    static REMAINING: Cell<Option<usize>> = const { Cell::new(None) };
}

struct Restore(Option<usize>);

impl Drop for Restore {
    fn drop(&mut self) {
        REMAINING.set(self.0);
    }
}

/// The ordinary parser does not yield or call user code. Keep its counter
/// off query controls so it cannot escape in cloned controls or arena nodes.
pub(super) fn within<T>(parse: impl FnOnce() -> T) -> T {
    let _restore = Restore(REMAINING.replace(Some(0)));
    parse()
}

impl QueryExecutionControls {
    /// A multi-block copy makes progress without using the source cursor.
    /// Keep its own byte checks even during a sampled stored parse.
    pub(in crate::accounted::json_arena) fn check_json_copy(
        &self,
        bytes: usize,
    ) -> Result<(), CassieError> {
        if bytes >= super::cursor::INTERRUPTION_BLOCK_BYTES {
            self.check_interruption()
        } else {
            self.check_json_work()
        }
    }

    /// Structural operations have their own cadence because tree and output
    /// work can continue without consuming a new byte. A standalone caller
    /// gets the ordinary full check, including all observable test hooks.
    pub(in crate::accounted::json_arena) fn check_json_work(&self) -> Result<(), CassieError> {
        let due = REMAINING.with(|counter| {
            let Some(left) = counter.get() else {
                return true;
            };
            if left == 0 {
                counter.set(Some(INTERVAL - 1));
                true
            } else {
                counter.set(Some(left - 1));
                false
            }
        });
        if due || self.deadline_due(1) {
            self.check_interruption()
        } else {
            self.check_canceled()
        }
    }
}
