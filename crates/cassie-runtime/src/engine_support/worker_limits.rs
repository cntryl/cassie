//! Shared worker-capacity leases that return their units when dropped.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Units of shared worker capacity held until dropped.
#[derive(Debug)]
pub struct WorkerLease {
    active: Arc<AtomicU64>,
    workers: u64,
}

impl WorkerLease {
    /// Leases up to `requested` units from `active` without exceeding `limit`.
    ///
    /// Returns `None` when fewer than `min_workers` units are available. A
    /// request larger than `limit` is capped at `limit` first.
    #[must_use]
    pub fn try_acquire(
        active: &Arc<AtomicU64>,
        limit: u64,
        requested: usize,
        min_workers: u64,
    ) -> Option<Self> {
        let requested = u64::try_from(requested).unwrap_or(u64::MAX).min(limit);
        let mut current = active.load(Ordering::Acquire);
        loop {
            let available = limit.saturating_sub(current);
            let workers = requested.min(available);
            if workers < min_workers {
                return None;
            }
            match active.compare_exchange_weak(
                current,
                current + workers,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Some(Self {
                        active: Arc::clone(active),
                        workers,
                    });
                }
                Err(actual) => current = actual,
            }
        }
    }

    /// Number of capacity units held by this lease.
    #[must_use]
    pub fn workers(&self) -> usize {
        usize::try_from(self.workers).unwrap_or(usize::MAX)
    }
}

impl Drop for WorkerLease {
    fn drop(&mut self) {
        self.active.fetch_sub(self.workers, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    use super::WorkerLease;

    #[test]
    fn should_prevent_worker_lease_oversubscription_and_return_units_on_drop() {
        // Arrange
        let active = Arc::new(AtomicU64::new(0));
        let first = WorkerLease::try_acquire(&active, 2, 2, 2).expect("first lease");

        // Act
        let rejected = WorkerLease::try_acquire(&active, 2, 2, 2);
        let held = active.load(Ordering::Acquire);
        drop(first);
        let after_release = WorkerLease::try_acquire(&active, 2, 2, 2);

        // Assert
        assert!(rejected.is_none());
        assert_eq!(held, 2);
        assert_eq!(after_release.as_ref().map(WorkerLease::workers), Some(2));
        drop(after_release);
        assert_eq!(active.load(Ordering::Acquire), 0);
    }

    #[test]
    fn should_grant_only_the_remaining_capacity_when_it_meets_the_minimum() {
        // Arrange
        let active = Arc::new(AtomicU64::new(1));

        // Act
        let lease = WorkerLease::try_acquire(&active, 4, 8, 2);

        // Assert
        assert_eq!(lease.as_ref().map(WorkerLease::workers), Some(3));
    }
}
