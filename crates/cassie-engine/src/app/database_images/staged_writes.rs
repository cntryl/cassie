use cassie_storage::adapter::{Midge, StagedDatabaseFamily};

use cassie_runtime::CassieError;

/// Keys and bytes that one commit of restored data may carry. A small memory
/// budget of the storage engine makes it commit fewer at a time.
const COMMIT_ENTRIES: usize = 5_000;
const COMMIT_BYTES: usize = 1024 * 1024;
/// Commits between two flushes, as in an index build. All databases share the
/// memory for unflushed writes, and writes to each of them stop when it is full.
const COMMITS_PER_FLUSH: usize = 8;

/// Restored entries that wait for their commit.
#[derive(Default)]
pub(super) struct StagedWrites {
    entries: Vec<(Vec<u8>, Vec<u8>)>,
    bytes: usize,
    unflushed_commits: usize,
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
            self.commit(midge, staged)?;
        }
        self.bytes = self.bytes.saturating_add(bytes);
        self.entries.push((key, value));
        if self.entries.len() >= COMMIT_ENTRIES || self.bytes >= COMMIT_BYTES {
            self.commit(midge, staged)?;
        }
        Ok(())
    }

    /// Commits what is left. An error can leave a part of it committed, so the
    /// restore must not go on.
    pub(super) fn commit(
        &mut self,
        midge: &Midge,
        staged: &StagedDatabaseFamily,
    ) -> Result<(), CassieError> {
        midge.write_staged_database_entries(staged, &self.entries)?;
        self.entries.clear();
        self.bytes = 0;
        self.unflushed_commits += 1;
        if self.unflushed_commits >= COMMITS_PER_FLUSH {
            midge.flush_staged_database_family(staged)?;
            self.unflushed_commits = 0;
        }
        Ok(())
    }
}
