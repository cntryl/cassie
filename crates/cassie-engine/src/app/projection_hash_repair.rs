//! The local server drains persisted projection hash debt in bounded pages.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};

use cassie_runtime::CassieError;

use super::Cassie;

#[cfg(all(test, feature = "replay-benchmark-observation"))]
mod tests;

#[cfg(test)]
mod schema_change_tests;

const DEBT_PAGE_SIZE: usize = 4;

#[derive(Default)]
pub(super) struct ProjectionHashRepair {
    active: AtomicBool,
    dirty: AtomicBool,
}

impl ProjectionHashRepair {
    pub(super) fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    pub(super) fn request_sweep(&self) {
        self.dirty.store(true, Ordering::Release);
    }
}

struct DatabaseDebtCursor {
    database: String,
    after: Option<Vec<u8>>,
}

/// The server's exclusive lifetime owner for deferred local hash repair.
pub struct ProjectionHashRepairOwner {
    cassie: Cassie,
    sweep: VecDeque<DatabaseDebtCursor>,
}

impl Cassie {
    /// Enables deferred hash repair for the started local server until the
    /// returned owner is dropped.
    #[must_use]
    #[doc(hidden)]
    pub fn begin_deferred_projection_hash_repair(&self) -> Option<ProjectionHashRepairOwner> {
        if !self.is_started()
            || self.midge.native_memory_configuration().mode != "local"
            || self
                .projection_hash_repair
                .active
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            return None;
        }
        self.projection_hash_repair.request_sweep();
        Some(ProjectionHashRepairOwner {
            cassie: self.clone(),
            sweep: VecDeque::new(),
        })
    }
}

impl ProjectionHashRepairOwner {
    #[must_use]
    pub fn has_work(&self) -> bool {
        !self.sweep.is_empty()
            || self
                .cassie
                .projection_hash_repair
                .dirty
                .load(Ordering::Acquire)
    }

    /// Visits one durable debt page. A busy table is retried on a later sweep.
    ///
    /// # Errors
    /// Returns errors from the storage scan or repair.
    pub fn advance(&mut self) -> Result<(), CassieError> {
        let cassie = &self.cassie;
        let repair = &cassie.projection_hash_repair;
        cassie.check_storage_recovery_required()?;
        if self.sweep.is_empty() {
            // Clear dirty only at a sweep boundary. A newly written key behind
            // the cursor must leave a request for a complete subsequent pass.
            if !repair.dirty.swap(false, Ordering::AcqRel) {
                return Ok(());
            }
            self.sweep = cassie
                .publication_catalog
                .list_databases()
                .into_iter()
                .map(|database| DatabaseDebtCursor {
                    database: database.name,
                    after: None,
                })
                .collect();
        }
        let Some(mut cursor) = self.sweep.pop_front() else {
            return Ok(());
        };
        let page = cassie.midge.scan_projection_hash_debt_page(
            &cursor.database,
            cursor.after.as_deref(),
            DEBT_PAGE_SIZE,
        );

        let collections = match page {
            Ok((collections, after)) => {
                if after.is_some() {
                    cursor.after = after;
                    self.sweep.push_back(cursor);
                }
                collections
            }
            Err(error) => {
                // Try the failed database again next sweep so the others can
                // still take their turns.
                repair.request_sweep();
                return Err(error.into());
            }
        };

        let mut first_error = None;
        for collection in collections {
            let Some(_catalog) = cassie.catalog_publication.try_read() else {
                repair.request_sweep();
                break;
            };
            match cassie
                .midge
                .try_finish_deferred_projection_hashes(&collection, |metadata| {
                    cassie
                        .publication_catalog
                        .refresh_collection_projection_metadata(metadata);
                }) {
                Ok(true) => {}
                Ok(false) => repair.request_sweep(),
                Err(error) => {
                    repair.request_sweep();
                    if first_error.is_none() {
                        first_error = Some(error.into());
                    }
                    cassie.check_storage_recovery_required()?;
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

impl Drop for ProjectionHashRepairOwner {
    fn drop(&mut self) {
        self.cassie
            .projection_hash_repair
            .active
            .store(false, Ordering::Release);
    }
}
