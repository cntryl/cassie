use cassie_storage::adapter::{Midge, StagedDatabaseFamily};

use cassie_runtime::CassieError;

/// Keys and bytes that one commit of restored data may carry. Index builds use
/// the same bounds, which stay within the transaction limits of the storage
/// engine.
const COMMIT_ENTRIES: usize = 5_000;
const COMMIT_BYTES: usize = 1024 * 1024;

/// Restored entries that wait for their commit.
#[derive(Default)]
pub(super) struct StagedWrites {
    entries: Vec<(Vec<u8>, Vec<u8>)>,
    bytes: usize,
}

impl StagedWrites {
    /// Adds one entry and commits as soon as a bound is reached. An entry over
    /// the byte bound gets a commit of its own.
    pub(super) fn push(
        &mut self,
        midge: &Midge,
        staged: &StagedDatabaseFamily,
        (key, value): (Vec<u8>, Vec<u8>),
    ) -> Result<(), CassieError> {
        let bytes = key.len().saturating_add(value.len());
        if self.bytes.saturating_add(bytes) > COMMIT_BYTES {
            self.flush(midge, staged)?;
        }
        self.bytes = self.bytes.saturating_add(bytes);
        self.entries.push((key, value));
        if self.entries.len() >= COMMIT_ENTRIES {
            self.flush(midge, staged)?;
        }
        Ok(())
    }

    /// Commits what is left. The entries are gone after an error, so the
    /// restore must not go on.
    pub(super) fn flush(
        &mut self,
        midge: &Midge,
        staged: &StagedDatabaseFamily,
    ) -> Result<(), CassieError> {
        self.bytes = 0;
        midge.write_staged_database_entries(staged, std::mem::take(&mut self.entries))?;
        Ok(())
    }
}
