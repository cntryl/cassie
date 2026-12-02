//! Observe Midge's naturally advancing WAL frontier without requesting a flush.
use std::time::{Duration, Instant};

use crate::adapter::CassieError;

#[derive(Clone, Copy)]
pub(super) enum FrontierKind {
    Local,
    Cloud,
}

pub(super) fn wait_for_frontier(
    kind: FrontierKind,
    sequence: u64,
    timeout: Duration,
    mut probe: impl FnMut() -> Result<(u64, u64), CassieError>,
) -> Result<(), CassieError> {
    let deadline = Instant::now() + timeout;
    loop {
        let (local, cloud) = probe()?;
        let observed = match kind {
            FrontierKind::Local => local,
            FrontierKind::Cloud => cloud,
        };
        if observed >= sequence {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(CassieError::StorageBootstrap(format!(
                "timed out waiting for compatibility marker WAL frontier {sequence}"
            )));
        }
        std::thread::park_timeout(Duration::from_millis(2));
    }
}

#[cfg(test)]
#[path = "frontier_tests.rs"]
mod tests;
