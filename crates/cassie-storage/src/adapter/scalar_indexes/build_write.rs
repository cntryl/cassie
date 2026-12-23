//! Writes of an index build, which wait for storage that cannot keep up.
//!
//! A build commits and flushes many times in a row, and so do the builds of
//! many small indexes at startup. Midge then refuses a write until it has
//! merged some of the files. It refuses before it applies anything, so the
//! same batch can be written again.

use super::{CassieError, Midge};
use crate::adapter::vector_indexes::retry_bulk_write_stall;
use crate::adapter::AdapterTransaction;

impl Midge {
    /// Commits what `stage` adds to a transaction on the data of `collection`.
    /// `stage` runs again for each attempt.
    ///
    /// # Errors
    ///
    /// Returns the error of `stage`, or of a commit that no waiting helps.
    pub(in crate::adapter) fn commit_index_build_batch(
        &self,
        collection: &str,
        stage: impl Fn(&mut AdapterTransaction) -> Result<(), CassieError>,
    ) -> Result<(), CassieError> {
        retry_bulk_write_stall(|| {
            let mut tx = self.begin_data_rw_tx_for(collection)?;
            stage(&mut tx)?;
            tx.commit(self.write_options_buffered())
                .map_err(CassieError::from)
        })
    }

    pub(super) fn flush_index_build(&self, collection: &str) -> Result<(), CassieError> {
        retry_bulk_write_stall(|| self.flush_data_family_for_collection(collection))
    }
}
