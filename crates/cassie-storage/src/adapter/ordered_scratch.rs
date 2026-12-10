use super::{Midge, StorageError};
use crate::native::{OrderedScratchLimits, OrderedScratchWriter};

impl Midge {
    /// Reports the exact storage mode selected by the opened native options.
    #[doc(hidden)]
    #[must_use]
    pub fn supports_local_ordered_scratch(&self) -> bool {
        self.native_memory_configuration.mode == "local"
    }

    /// Opens ordered scratch on the same persisted local engine that owns the statement read.
    ///
    /// # Errors
    /// Returns a storage-mode refusal or the original native admission error.
    #[doc(hidden)]
    pub fn open_local_ordered_scratch(
        &self,
        limits: OrderedScratchLimits,
    ) -> Result<OrderedScratchWriter, StorageError> {
        if !self.supports_local_ordered_scratch() {
            return Err(StorageError::Unsupported(
                "pgwire sort spill requires local persisted storage".into(),
            ));
        }
        self.engine
            .open_ordered_scratch(limits)
            .map_err(StorageError::Native)
    }
}
