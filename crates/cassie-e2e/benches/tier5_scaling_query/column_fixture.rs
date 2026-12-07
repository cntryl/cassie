use std::path::PathBuf;

use cassie::app::CassieError;

use super::fixture_dir::FixtureDir;
use super::workloads::BenchContext;

pub(super) struct IsolatedColumnFixture {
    context: BenchContext,
    // Field drop order closes the storage owner before removing its files.
    _directory: FixtureDir,
}

impl IsolatedColumnFixture {
    pub(super) fn prepare(
        path: PathBuf,
        build: impl FnOnce(PathBuf) -> Result<BenchContext, CassieError>,
    ) -> Result<Self, CassieError> {
        let directory = FixtureDir::new(path.clone());
        let context = build(path)?;
        Ok(Self {
            context,
            _directory: directory,
        })
    }

    pub(super) fn context(&self) -> &BenchContext {
        &self.context
    }
}

impl Drop for IsolatedColumnFixture {
    fn drop(&mut self) {
        self.context.cassie.shutdown();
    }
}
