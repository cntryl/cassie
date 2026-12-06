use std::time::{Duration, Instant};

use super::fixture_dir::FixtureDir;
use super::workloads::BenchContext;

pub(super) struct IsolatedColumnFixture {
    context: BenchContext,
    setup: Duration,
    // Field drop order closes the storage owner before removing its files.
    _directory: FixtureDir,
}

impl IsolatedColumnFixture {
    pub(super) fn prepare(
        column_selected: bool,
        only_column_selected: bool,
        build: impl FnOnce() -> BenchContext,
    ) -> Option<Self> {
        if !column_selected || only_column_selected {
            return None;
        }
        let started = Instant::now();
        let context = build();
        let directory = FixtureDir::new(context.data_dir.clone());
        Some(Self {
            context,
            setup: started.elapsed(),
            _directory: directory,
        })
    }

    pub(super) fn measurement(&self) -> (&BenchContext, Duration) {
        (&self.context, self.setup)
    }
}

impl Drop for IsolatedColumnFixture {
    fn drop(&mut self) {
        self.context.cassie.shutdown();
    }
}
