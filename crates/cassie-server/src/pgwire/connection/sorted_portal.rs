//! Lifetime of a native sorted portal outside the blocking query worker.

use std::future::Future;
use std::sync::Arc;
use std::time::Instant;

use crate::app::transport::portal::sorted::{
    ActiveSortSpillMemory, SortSpillCancellation, SortedPortal,
};
use cassie_runtime::controls::QueryCancellationHandle;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::CassieError;

use super::worker_lease::RetirementLease;

pub(super) struct Owner {
    reader: Option<SortedPortal>,
    lease: RetirementLease,
    name: Option<PortalName>,
    active: Option<ActiveSortSpillMemory>,
    pub(super) native: Option<SortSpillCancellation>,
    pub(super) cancellation: Option<QueryCancellationHandle>,
}

impl Owner {
    pub(super) fn new(mut reader: SortedPortal, lease: RetirementLease) -> Self {
        let active = reader.take_initial_request_memory();
        Self {
            reader: Some(reader),
            lease,
            name: None,
            active,
            native: None,
            cancellation: None,
        }
    }

    pub(super) fn prepare_retention(
        &mut self,
        name: &str,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        if self.name.is_none() {
            let bytes =
                cassie_runtime::memory::retained::add(std::mem::size_of::<Self>(), name.len())?;
            let memory = controls.reserve_query_memory(bytes)?;
            self.name = Some(PortalName {
                value: name.to_owned(),
                _memory: memory,
            });
        }
        Ok(())
    }

    pub(super) fn reader(&mut self) -> &mut SortedPortal {
        self.reader.as_mut().expect("live sorted portal")
    }

    pub(super) fn expose_execute_memory(
        &mut self,
        controls: &QueryExecutionControls,
    ) -> Result<ActiveSortSpillMemory, CassieError> {
        if let Some(active) = self.active.as_ref() {
            return Ok(active.clone());
        }
        let exposure = self.reader().expose_request_memory(controls)?;
        self.active = Some(exposure.clone());
        Ok(exposure)
    }

    pub(super) fn suspend(&mut self) {
        self.active = None;
    }

    pub(super) fn cancel_guard(&self) -> Option<CancelWhileRunning> {
        Some(CancelWhileRunning::new(
            self.native.clone()?,
            self.lease.clone(),
            self.active.clone(),
        ))
    }

    pub(super) fn retire_on_worker(mut self) {
        drop(self.reader.take());
    }

    pub(super) async fn retire(mut self) -> Result<(), CassieError> {
        if let Some(job) = self.start_retirement() {
            job.await
                .map_err(|_| CassieError::Execution("sorted portal retirement failed".into()))?;
        }
        Ok(())
    }

    fn start_retirement(&mut self) -> Option<tokio::task::JoinHandle<()>> {
        let reader = self.reader.take()?;
        let name = self.name.take();
        let active = self.active.take();
        Some(self.lease.clone().retire(move || {
            drop(reader);
            drop(name);
            drop(active);
        }))
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        drop(self.start_retirement());
    }
}

#[derive(Default)]
pub(super) struct Slot {
    retained: Option<Box<Owner>>,
    permits: Option<Arc<tokio::sync::Semaphore>>,
}

struct PortalName {
    value: String,
    _memory: QueryMemoryReservation,
}

impl std::fmt::Debug for Slot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_tuple("SortedPortal")
            .field(&self.name())
            .finish()
    }
}

impl Slot {
    pub(super) fn configured(enabled: bool) -> Self {
        Self {
            retained: None,
            permits: enabled.then(|| Arc::new(tokio::sync::Semaphore::new(1))),
        }
    }

    pub(super) fn permits(&self) -> Option<Arc<tokio::sync::Semaphore>> {
        self.permits.clone()
    }

    fn name(&self) -> Option<&str> {
        self.retained
            .as_ref()?
            .name
            .as_ref()
            .map(|name| name.value.as_str())
    }

    pub(super) fn take(&mut self, name: &str) -> Option<Owner> {
        (self.name() == Some(name))
            .then(|| *self.retained.take().expect("matching named sorted portal"))
    }

    pub(super) fn retain(&mut self, owner: Owner) {
        assert!(
            self.retained.is_none() && owner.name.is_some(),
            "retaining one admitted named portal"
        );
        self.retained = Some(Box::new(owner));
    }
}

pub(super) struct CancelWhileRunning {
    native: Option<SortSpillCancellation>,
    lease: RetirementLease,
    active: Option<ActiveSortSpillMemory>,
}

impl CancelWhileRunning {
    pub(super) fn new(
        native: SortSpillCancellation,
        lease: RetirementLease,
        active: Option<ActiveSortSpillMemory>,
    ) -> Self {
        Self {
            native: Some(native),
            lease,
            active,
        }
    }

    pub(super) async fn wait<T>(
        mut self,
        work: impl Future<Output = Result<T, CassieError>>,
        cancellation: &QueryCancellationHandle,
        deadline: Option<Instant>,
    ) -> Result<T, CassieError> {
        tokio::pin!(work);
        let interruption = async {
            let deadline = async {
                if let Some(deadline) = deadline {
                    tokio::time::sleep_until(deadline.into()).await;
                } else {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                biased;
                () = cancellation.wait_canceled() => CassieError::QueryCanceled,
                () = deadline => CassieError::DeadlineExceeded,
            }
        };
        tokio::select! {
            biased;
            error = interruption => {
                let cancel = self.start().expect("active native cancellation");
                let (result, _) = tokio::join!(work, cancel);
                result.and(Err(error))
            }
            result = &mut work => {
                self.native = None;
                result
            }
        }
    }

    fn start(&mut self) -> Option<tokio::task::JoinHandle<()>> {
        let native = self.native.take()?;
        let active = self.active.take();
        Some(self.lease.clone().retire(move || {
            native.cancel();
            drop(active);
        }))
    }
}

impl Drop for CancelWhileRunning {
    fn drop(&mut self) {
        drop(self.start());
    }
}
