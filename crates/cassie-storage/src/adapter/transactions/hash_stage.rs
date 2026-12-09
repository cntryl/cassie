//! A feature-only probe owned by the hash transaction that submits it.

#[cfg(feature = "replay-benchmark-observation")]
use super::{AdapterCommitError, WriteOptions};
use super::{AdapterMutationError, AdapterTransaction, CassieError, Midge};
#[cfg(feature = "replay-benchmark-observation")]
use crate::adapter::native_metrics::{is_pgwire_worker_observed, HashCommitProbe, HashCommitStage};

// Keep observation state out of the ordinary transaction, whose size is part
// of native statement snapshot and scan memory accounting.
#[cfg(feature = "replay-benchmark-observation")]
pub(in crate::adapter) struct HashStageTransaction {
    transaction: AdapterTransaction,
    probe: Option<HashCommitProbe>,
}

#[cfg(not(feature = "replay-benchmark-observation"))]
pub(in crate::adapter) type HashStageTransaction = AdapterTransaction;

impl AdapterTransaction {
    pub(in crate::adapter) fn with_hash_stage(
        self,
        #[cfg(feature = "replay-benchmark-observation")] midge: &Midge,
        #[cfg(feature = "replay-benchmark-observation")] stage: Option<HashCommitStage>,
    ) -> HashStageTransaction {
        #[cfg(feature = "replay-benchmark-observation")]
        {
            let probe = stage
                .filter(|_| self.publishes_natively() && is_pgwire_worker_observed())
                .map(|stage| HashCommitProbe::new(stage, midge.engine.metrics()));
            HashStageTransaction {
                transaction: self,
                probe,
            }
        }
        #[cfg(not(feature = "replay-benchmark-observation"))]
        {
            self
        }
    }
}

impl Midge {
    pub(in crate::adapter) fn begin_hash_stage_tx(
        &self,
        collection: &str,
        #[cfg(feature = "replay-benchmark-observation")] stage: HashCommitStage,
    ) -> Result<HashStageTransaction, CassieError> {
        let transaction = self.begin_data_rw_tx_for(collection)?;
        Ok(transaction.with_hash_stage(
            #[cfg(feature = "replay-benchmark-observation")]
            self,
            #[cfg(feature = "replay-benchmark-observation")]
            Some(stage),
        ))
    }
}

#[cfg(feature = "replay-benchmark-observation")]
impl HashStageTransaction {
    pub(in crate::adapter) fn assert_value(
        &mut self,
        key: Vec<u8>,
        expected: Option<Vec<u8>>,
    ) -> Result<(), cntryl_midge::MidgeError> {
        self.transaction.assert_value(key, expected)
    }

    pub(in crate::adapter) fn put(
        &mut self,
        key: Vec<u8>,
        value: Vec<u8>,
        ttl_seconds: Option<u64>,
    ) -> Result<(), AdapterMutationError> {
        let (key_bytes, value_bytes) = (key.len(), value.len());
        self.transaction.put(key, value, ttl_seconds)?;
        if let Some(probe) = self.probe.as_mut() {
            probe.record_staged(key_bytes, value_bytes);
        }
        Ok(())
    }

    pub(in crate::adapter) fn delete(&mut self, key: Vec<u8>) -> Result<(), AdapterMutationError> {
        let key_bytes = key.len();
        self.transaction.delete(key)?;
        if let Some(probe) = self.probe.as_mut() {
            probe.record_staged(key_bytes, 0);
        }
        Ok(())
    }

    pub(in crate::adapter) fn commit(
        self,
        options: WriteOptions,
    ) -> Result<(), AdapterCommitError> {
        self.transaction.commit_inner(options, self.probe.as_ref())
    }
}

#[cfg(feature = "replay-benchmark-observation")]
impl std::ops::Deref for HashStageTransaction {
    type Target = AdapterTransaction;

    fn deref(&self) -> &Self::Target {
        &self.transaction
    }
}

/// Stage an encoded projection record through the owning ordinary or observed transaction.
pub(in crate::adapter) trait ProjectionPut {
    fn put_projection_value(
        &mut self,
        key: Vec<u8>,
        value: Vec<u8>,
    ) -> Result<(), AdapterMutationError>;
}

impl ProjectionPut for AdapterTransaction {
    fn put_projection_value(
        &mut self,
        key: Vec<u8>,
        value: Vec<u8>,
    ) -> Result<(), AdapterMutationError> {
        self.put(key, value, None)
    }
}

#[cfg(feature = "replay-benchmark-observation")]
impl ProjectionPut for HashStageTransaction {
    fn put_projection_value(
        &mut self,
        key: Vec<u8>,
        value: Vec<u8>,
    ) -> Result<(), AdapterMutationError> {
        self.put(key, value, None)
    }
}
