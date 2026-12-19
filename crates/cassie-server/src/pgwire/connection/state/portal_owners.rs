//! Accounted transaction-lifetime ownership for connection-local wire portals.

use crate::app::FailureAuthorityIdentity;
use crate::pgwire::connection::trace_parent::RemoteParent;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::owned as owned_memory;
use cassie_runtime::CassieError;

#[derive(Debug)]
struct PortalOwner {
    name: String,
    identity: FailureAuthorityIdentity,
    trace: Option<PortalTrace>,
    _name_memory: QueryMemoryReservation,
}

#[derive(Debug)]
struct PortalTrace {
    parent: RemoteParent,
    suspended: bool,
}

#[derive(Debug)]
pub(in crate::pgwire::connection) struct PreparedPortalOwner(PortalOwner);

#[derive(Debug, Default)]
pub(in crate::pgwire::connection) struct PortalOwners {
    owners: Vec<PortalOwner>,
    directory: Option<QueryMemoryReservation>,
}

fn same_lifetime(left: FailureAuthorityIdentity, right: FailureAuthorityIdentity) -> bool {
    left.transaction == right.transaction && left.generation == right.generation
}

impl PortalOwners {
    pub(in crate::pgwire::connection) fn prepare(
        &mut self,
        name: &str,
        identity: FailureAuthorityIdentity,
        controls: &QueryExecutionControls,
    ) -> Result<PreparedPortalOwner, CassieError> {
        let result = self.prepare_inner(name, identity, controls);
        if result.is_err() {
            self.release_empty();
        }
        result
    }

    fn prepare_inner(
        &mut self,
        name: &str,
        identity: FailureAuthorityIdentity,
        controls: &QueryExecutionControls,
    ) -> Result<PreparedPortalOwner, CassieError> {
        let name_memory = controls.reserve_query_memory(name.len())?;
        let mut owned_name = String::new();
        owned_name
            .try_reserve_exact(name.len())
            .map_err(|error| owned_memory::allocation_error(&error))?;
        if owned_name.capacity() > name.len() {
            return Err(CassieError::ResourceLimit(
                "allocator exceeded admitted portal owner name".to_owned(),
            ));
        }
        owned_name.push_str(name);
        if !self.owners.iter().any(|owner| owner.name == name) {
            if self.directory.is_none() {
                self.directory = Some(controls.reserve_query_memory(0)?);
            }
            owned_memory::grow_vec(
                &mut self.owners,
                1,
                self.directory.as_mut().expect("owner directory"),
            )?;
        }
        Ok(PreparedPortalOwner(PortalOwner {
            name: owned_name,
            identity,
            trace: None,
            _name_memory: name_memory,
        }))
    }

    pub(in crate::pgwire::connection) fn publish(&mut self, prepared: PreparedPortalOwner) {
        let PreparedPortalOwner(owner) = prepared;
        if let Some(previous) = self
            .owners
            .iter_mut()
            .find(|previous| previous.name == owner.name)
        {
            *previous = owner;
        } else {
            debug_assert!(self.owners.len() < self.owners.capacity());
            self.owners.push(owner);
        }
    }

    pub(in crate::pgwire::connection) fn attach_trace_parent(
        &mut self,
        name: &str,
        parent: Option<RemoteParent>,
    ) {
        if let Some(parent) = parent {
            self.owner_mut(name).expect("published Bind owner").trace = Some(PortalTrace {
                parent,
                suspended: false,
            });
        }
    }

    pub(in crate::pgwire::connection) fn begin_trace_execution(
        &mut self,
        name: &str,
    ) -> Option<(FailureAuthorityIdentity, RemoteParent)> {
        let owner = self.owner_mut(name)?;
        let trace = owner.trace.as_mut()?;
        trace.suspended = false;
        Some((owner.identity, trace.parent))
    }

    pub(in crate::pgwire::connection) fn report_trace_suspension(&mut self, name: &str) {
        if let Some(trace) = self.owner_mut(name).and_then(|owner| owner.trace.as_mut()) {
            trace.suspended = true;
        }
    }

    pub(in crate::pgwire::connection) fn finish_trace_execution(
        &mut self,
        name: &str,
        succeeded: bool,
    ) {
        if let Some(owner) = self.owner_mut(name) {
            if !succeeded || owner.trace.as_ref().is_some_and(|trace| !trace.suspended) {
                owner.trace = None;
            }
        }
    }

    pub(in crate::pgwire::connection) fn discard_unstarted_traces(&mut self) {
        for owner in &mut self.owners {
            if owner.trace.as_ref().is_some_and(|trace| !trace.suspended) {
                owner.trace = None;
            }
        }
    }

    fn owner_mut(&mut self, name: &str) -> Option<&mut PortalOwner> {
        self.owners.iter_mut().find(|owner| owner.name == name)
    }

    pub(in crate::pgwire::connection) fn belongs_to(
        &self,
        name: &str,
        identity: FailureAuthorityIdentity,
    ) -> bool {
        self.owners
            .iter()
            .any(|owner| owner.name == name && same_lifetime(owner.identity, identity))
    }

    /// Names of portals bound inside a savepoint scope that a `ROLLBACK TO`
    /// since the previous call discarded. Survivors adopt the current epoch
    /// and a depth clamped to the savepoints still open, so a `RELEASE` folds
    /// their scope into the enclosing one.
    pub(in crate::pgwire::connection) fn expire_rolled_back(
        &mut self,
        current: FailureAuthorityIdentity,
    ) -> Vec<String> {
        let mut expired = Vec::new();
        for owner in &mut self.owners {
            if !same_lifetime(owner.identity, current) {
                continue;
            }
            let depth = owner.identity.savepoint_depth.min(current.savepoint_depth);
            if owner.identity.rollback_epoch != current.rollback_epoch
                && depth >= current.savepoint_depth
            {
                expired.push(owner.name.clone());
            } else {
                owner.identity.savepoint_depth = depth;
                owner.identity.rollback_epoch = current.rollback_epoch;
            }
        }
        expired
    }

    pub(in crate::pgwire::connection) fn identity(
        &self,
        name: &str,
    ) -> Option<FailureAuthorityIdentity> {
        self.owners
            .iter()
            .find(|owner| owner.name == name)
            .map(|owner| owner.identity)
    }

    pub(in crate::pgwire::connection) fn adopt(
        &mut self,
        before: FailureAuthorityIdentity,
        after: FailureAuthorityIdentity,
    ) {
        if before.transaction.is_some() || after.transaction.is_none() {
            return;
        }
        for owner in &mut self.owners {
            if same_lifetime(owner.identity, before) {
                owner.identity = after;
            }
        }
    }

    pub(in crate::pgwire::connection) fn remove(&mut self, name: &str) {
        if let Some(index) = self.owners.iter().position(|owner| owner.name == name) {
            self.owners.swap_remove(index);
        }
        self.release_empty();
    }

    pub(in crate::pgwire::connection) fn release_empty(&mut self) {
        if self.owners.is_empty() {
            self.owners = Vec::new();
            self.directory = None;
        }
    }
}

#[cfg(test)]
#[path = "portal_owners/tests.rs"]
mod tests;
