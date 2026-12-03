//! Observe Midge's naturally advancing WAL frontier without requesting a flush.
use std::time::{Duration, Instant};

use crate::adapter::{CassieError, Midge};

#[derive(Clone, Copy)]
pub(super) enum FrontierKind {
    Local,
    Cloud,
}

impl Midge {
    pub(in crate::adapter) fn wait_for_cloud_wal_sequence(
        &self,
        sequence: u64,
    ) -> Result<(), CassieError> {
        self.wait_for_wal_frontier(FrontierKind::Cloud, sequence)
    }

    pub(super) fn wait_for_wal_frontier(
        &self,
        kind: FrontierKind,
        sequence: u64,
    ) -> Result<(), CassieError> {
        wait_for_frontier(kind, sequence, Duration::from_secs(30), || {
            self.publication.ensure_recovered()?;
            let frontiers = self.engine.metrics().get_durability_frontiers();
            Ok((
                frontiers.wal_local_durable_seq,
                frontiers.wal_cloud_durable_seq,
            ))
        })
    }
}

pub(in crate::adapter) fn lock_interruptibly<T>(
    gate: &parking_lot::Mutex<T>,
) -> Result<parking_lot::MutexGuard<'_, T>, CassieError> {
    loop {
        crate::adapter::NativePublicationControlScope::check_current()?;
        if let Some(guard) = gate.try_lock_for(Duration::from_millis(2)) {
            crate::adapter::NativePublicationControlScope::check_current()?;
            return Ok(guard);
        }
    }
}

pub(super) fn wait_for_frontier(
    kind: FrontierKind,
    sequence: u64,
    timeout: Duration,
    mut probe: impl FnMut() -> Result<(u64, u64), CassieError>,
) -> Result<(), CassieError> {
    let deadline = Instant::now() + timeout;
    loop {
        crate::adapter::NativePublicationControlScope::check_current()?;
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
                "timed out waiting for durable WAL frontier {sequence}"
            )));
        }
        std::thread::park_timeout(Duration::from_millis(2));
    }
}

#[cfg(test)]
#[path = "frontier_tests.rs"]
mod tests;
