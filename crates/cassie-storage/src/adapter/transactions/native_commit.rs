//! Submit one native transaction, retaining existing unknown-outcome probes.
use super::WriteOptions;
#[cfg(any(test, feature = "storage-test-hooks"))]
use super::{INJECT_NATIVE_ABORT_UNKNOWN, INJECT_NATIVE_COMMIT_UNKNOWN};
#[cfg(feature = "replay-benchmark-observation")]
use crate::adapter::native_metrics::HashCommitProbe;
use std::sync::atomic::{AtomicU64, Ordering};

/// Advances after every native commit attempt in this process, whatever its
/// outcome: an unknown outcome may have published. A reader that saw no change
/// since an earlier observation knows no durable write landed in between.
/// Shared by every Midge in the process, so a change elsewhere only costs a
/// redundant re-check.
static NATIVE_COMMIT_GENERATION: AtomicU64 = AtomicU64::new(1);

pub(in crate::adapter) fn native_commit_generation() -> u64 {
    NATIVE_COMMIT_GENERATION.load(Ordering::Acquire)
}

impl super::AdapterTransaction {
    pub(in crate::adapter) fn publishes_natively(&self) -> bool {
        !self.suppress_commit && self.overlay.is_none()
    }

    pub(in crate::adapter) fn commit_with_native_sequence(
        mut self,
        options: WriteOptions,
    ) -> Result<u64, super::AdapterCommitError> {
        require_buffered_policy(options)?;
        if !self.publishes_natively() || self.row_keys.is_some() {
            return Err(super::AdapterCommitError::Cassie(
                super::CassieError::Unsupported(
                    "a native compatibility marker commit is required".to_owned(),
                ),
            ));
        }
        let inner = self.inner.take().expect("commit consumes its transaction");
        let mut sequence = None;
        if let Some(publication) = self.publication {
            publication.publish_current(self.heap_ranges, &self.index_relations, || {
                let committed = commit_native_transaction_with_sequence(
                    inner,
                    options,
                    #[cfg(feature = "replay-benchmark-observation")]
                    None,
                )?;
                sequence = Some(committed);
                Ok(())
            })?;
        } else {
            sequence = Some(
                commit_native_transaction_with_sequence(
                    inner,
                    options,
                    #[cfg(feature = "replay-benchmark-observation")]
                    None,
                )
                .map_err(super::AdapterCommitError::Native)?,
            );
        }
        Ok(sequence.expect("successful native commit returns a sequence"))
    }
}

pub(super) fn require_buffered_policy(
    options: WriteOptions,
) -> Result<(), super::AdapterCommitError> {
    if matches!(
        options.policy(),
        cntryl_midge::DurabilityPolicy::Buffered | cntryl_midge::DurabilityPolicy::CloudAsync
    ) {
        Ok(())
    } else {
        Err(super::AdapterCommitError::Cassie(
            super::CassieError::Unsupported(
                "Cassie writes require WAL-backed buffered or cloud-async durability".to_owned(),
            ),
        ))
    }
}

pub(super) fn commit_native_transaction(
    transaction: cntryl_midge::Transaction,
    options: WriteOptions,
    #[cfg(feature = "replay-benchmark-observation")] hash_probe: Option<&HashCommitProbe>,
) -> Result<(), cntryl_midge::MidgeError> {
    commit_native_transaction_with_sequence(
        transaction,
        options,
        #[cfg(feature = "replay-benchmark-observation")]
        hash_probe,
    )
    .map(|_| ())
}

fn commit_native_transaction_with_sequence(
    transaction: cntryl_midge::Transaction,
    options: WriteOptions,
    #[cfg(feature = "replay-benchmark-observation")] hash_probe: Option<&HashCommitProbe>,
) -> Result<u64, cntryl_midge::MidgeError> {
    #[cfg(any(test, feature = "storage-test-hooks"))]
    if INJECT_NATIVE_ABORT_UNKNOWN.with(|flag| flag.replace(false)) {
        drop(transaction);
        return Err(cntryl_midge::MidgeError::OutcomeUnknown(
            "injected unknown outcome after dropping uncommitted native transaction".to_owned(),
        ));
    }
    #[cfg(feature = "replay-benchmark-observation")]
    let result = super::super::native_metrics::observe_native_commit(options, hash_probe, || {
        transaction.commit_with_sequence(options)
    });
    #[cfg(not(feature = "replay-benchmark-observation"))]
    let result = transaction.commit_with_sequence(options);
    NATIVE_COMMIT_GENERATION.fetch_add(1, Ordering::AcqRel);
    #[cfg(any(test, feature = "storage-test-hooks"))]
    if result.is_ok() && INJECT_NATIVE_COMMIT_UNKNOWN.with(|flag| flag.replace(false)) {
        return Err(cntryl_midge::MidgeError::OutcomeUnknown(
            "injected native commit response after actual successful commit".to_owned(),
        ));
    }
    result
}
