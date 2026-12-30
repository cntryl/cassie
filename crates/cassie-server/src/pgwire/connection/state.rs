use super::trace_parent::RemoteParent;
use super::{CassieSession, ReadyState};
use crate::pgwire::protocol::{Portal, PreparedStatement};
use crate::runtime::{PgwireSecretKey, RuntimeState};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::CassieError;
use std::collections::HashMap;

#[path = "state/portal_directory.rs"]
mod portal_directory;
use portal_directory::PortalDirectory;

#[path = "state/portal_owners.rs"]
mod portal_owners;
use portal_owners::PortalOwners;

#[cfg(test)]
#[path = "state/portal_ownership_tests.rs"]
mod portal_ownership_tests;

#[derive(Debug)]
pub(super) enum HandshakeState {
    AwaitStartup,
    AwaitPassword {
        user: String,
        database: Option<String>,
    },
    Ready,
}

#[derive(Debug)]
pub(super) enum StartupFrame {
    CancelRequest {
        process_id: i32,
        secret_key: PgwireSecretKey,
    },
    Startup(StartupPacket),
    /// A request code that is not protocol 3.x, such as a repeated SSL or GSS
    /// negotiation request; PostgreSQL reports it as an unsupported protocol.
    UnsupportedProtocol {
        major: i32,
        minor: i32,
    },
}

#[derive(Debug)]
pub(super) struct StartupPacket {
    pub(super) minor: i32,
    pub(super) parameters: HashMap<String, String>,
    /// `_pq_.` protocol options in packet order; none are supported.
    pub(super) protocol_options: Vec<String>,
}

#[derive(Debug)]
pub(super) enum HandshakeError {
    Closed,
    /// Content error inside a correctly framed message; the stream stays aligned.
    Invalid(String),
    /// Text that is not valid in the client encoding (SQLSTATE 22021); recoverable.
    InvalidEncoding(String),
    /// A well-framed message above Cassie's size cap whose body was discarded;
    /// reported as SQLSTATE 54000 and the stream stays aligned.
    Oversize(String),
    /// Unrecoverable framing error; the byte stream can no longer be trusted.
    Fatal(String),
}

#[derive(Debug)]
pub(super) enum FrontendMessage {
    Parse {
        name: String,
        query: String,
        parameter_type_oids: Vec<i32>,
    },
    Bind {
        portal: String,
        statement: String,
        parameter_formats: Vec<i16>,
        parameters: Vec<Option<Vec<u8>>>,
        result_formats: Vec<i16>,
    },
    Describe {
        target: DescribeTarget,
        name: String,
    },
    Execute {
        portal: String,
        max_rows: i32,
    },
    Close {
        target: DescribeTarget,
        name: String,
    },
    CopyData(Vec<u8>),
    CopyDone,
    CopyFail(String),
    FunctionCall,
    Sync,
    Flush,
    Terminate,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DescribeTarget {
    Statement,
    Portal,
}

#[derive(Debug)]
pub(super) struct SessionState {
    pub(super) session: Option<CassieSession>,
    /// Minor version of the protocol 3 dialect negotiated at startup.
    pub(super) protocol_minor: i32,
    pub(super) startup_user: Option<String>,
    pub(super) startup_database: Option<String>,
    pub(super) startup_parameters: HashMap<String, String>,
    /// `ParameterStatus` values most recently sent to the frontend.
    pub(super) parameter_statuses: HashMap<String, String>,
    pub(super) authenticated: bool,
    pub(super) ready: ReadyState,
    pub(super) prepared_statements: HashMap<String, PreparedStatement>,
    prepared_directory: Option<QueryMemoryReservation>,
    pub(super) prepared_result_descriptors:
        HashMap<u64, std::sync::Arc<crate::pgwire::protocol::PreparedResultDescriptor>>,
    pub(super) dml_plan_cache_keys: HashMap<u64, cassie_runtime::cache::PlanCacheKey>,
    pub(super) portals: HashMap<String, Portal>,
    portal_directory: Option<QueryMemoryReservation>,
    /// The statement each portal was bound from. A portal keeps what it needs
    /// to run independent of its statement's name entry (Close, re-Parse of
    /// the unnamed statement, or SQL DEALLOCATE).
    pub(super) portal_statements: HashMap<String, PreparedStatement>,
    portal_statement_directory: Option<QueryMemoryReservation>,
    pub(super) portal_owners: PortalOwners,
    pub(super) portal_cursors: HashMap<String, crate::app::transport::portal::RetainedPortal>,
    pub(super) portal_frames: super::result_frames::PortalFrameOwners,
    pub(super) portal_memory_controls: QueryExecutionControls,
    pub(super) sorted_portal: super::sorted_portal::Slot,
    pub(super) portal_reads: super::portal_reads::PortalReadOwners,
    pub(super) next_prepared_id: u64,
    /// The session's protocol-statement epoch this connection last applied.
    pub(super) prepared_wire_epoch: u64,
    pub(super) backend_registration: Option<crate::runtime::PgwireBackendRegistration>,
    pub(super) peer_ip: Option<std::net::IpAddr>,
    pub(super) activity: Option<crate::app::ActivityRegistration>,
    pub(super) invalidate_portals_on_sync: bool,
    pub(super) portal_invalidation_owner: Option<crate::app::FailureAuthority>,
    pub(super) extended_cycle: super::transactions::ExtendedCycle,
    #[cfg(feature = "replay-benchmark-observation")]
    pub(super) wire_cycle: Option<super::wire_cycle::Cycle>,
    pub(super) pending_trace_parent: Option<RemoteParent>,
    pub(super) commit_trace: super::statement_trace::CommitTrace,
}

pub(super) struct PortalBinding {
    pub(super) read_view: Option<std::sync::Arc<crate::app::BoundReadView>>,
    pub(super) statement: PreparedStatement,
    pub(super) trace_parent: Option<RemoteParent>,
}

impl SessionState {
    #[cfg(test)]
    pub(super) fn new(limits: &crate::config::CassieRuntimeLimits) -> Self {
        Self::with_portal_memory(QueryExecutionControls::from_limits(
            limits,
            std::time::Instant::now(),
        ))
    }

    pub(super) fn for_runtime(runtime: &RuntimeState) -> Self {
        let mut state = Self::with_portal_memory(runtime.query_controls(std::time::Instant::now()));
        state.sorted_portal =
            super::sorted_portal::Slot::configured(runtime.limits().pgwire_sort_spill.is_some());
        state
    }

    fn with_portal_memory(mut portal_memory_controls: QueryExecutionControls) -> Self {
        // A connection may retain portals longer than one statement deadline.
        // Live executions keep their own cancellation and deadline controls.
        portal_memory_controls.deadline = None;
        Self {
            session: None,
            protocol_minor: 0,
            startup_user: None,
            startup_database: None,
            startup_parameters: HashMap::new(),
            parameter_statuses: HashMap::new(),
            authenticated: false,
            ready: ReadyState::InTransaction,
            prepared_statements: HashMap::new(),
            prepared_directory: None,
            prepared_result_descriptors: HashMap::new(),
            dml_plan_cache_keys: HashMap::new(),
            portals: HashMap::new(),
            portal_directory: None,
            portal_statements: HashMap::new(),
            portal_statement_directory: None,
            portal_owners: PortalOwners::default(),
            portal_cursors: HashMap::new(),
            portal_frames: super::result_frames::PortalFrameOwners::default(),
            portal_memory_controls,
            sorted_portal: super::sorted_portal::Slot::default(),
            portal_reads: super::portal_reads::PortalReadOwners::default(),
            next_prepared_id: 1,
            prepared_wire_epoch: 0,
            backend_registration: None,
            peer_ip: None,
            activity: None,
            invalidate_portals_on_sync: false,
            portal_invalidation_owner: None,
            extended_cycle: super::transactions::ExtendedCycle::default(),
            #[cfg(feature = "replay-benchmark-observation")]
            wire_cycle: None,
            pending_trace_parent: None,
            commit_trace: super::statement_trace::CommitTrace::default(),
        }
    }

    pub(super) fn next_prepared_id(&mut self) -> u64 {
        let id = self.next_prepared_id;
        self.next_prepared_id = self.next_prepared_id.saturating_add(1);
        id
    }

    pub(super) fn clear_portal_execution(&mut self, name: &str) {
        if let Some(sorted) = self.sorted_portal.take(name) {
            if let Some(cancellation) = sorted.cancellation.as_ref() {
                self.clear_query_cancellation(cancellation);
            }
            drop(sorted);
        }
        let cancellation = self
            .portals
            .get_mut(name)
            .and_then(|portal| portal.suspended.take())
            .and_then(|suspended| suspended.cancellation);
        self.portal_cursors.remove(name);
        self.portal_frames.remove(name);
        if let (Some(registration), Some(cancellation)) =
            (self.backend_registration.as_ref(), cancellation.as_ref())
        {
            registration.clear_query(cancellation);
        }
    }

    pub(super) fn remove_portal(&mut self, name: &str) -> Option<Portal> {
        self.clear_portal_execution(name);
        self.portal_reads.remove(name);
        self.portal_owners.remove(name);
        self.portal_statements.remove(name);
        let portal = self.portals.remove(name);
        portal_directory::release_empty(&mut self.portals, &mut self.portal_directory);
        portal_directory::release_empty(
            &mut self.portal_statements,
            &mut self.portal_statement_directory,
        );
        if let Some(portal) = portal.as_ref() {
            self.release_prepared_descriptor(portal.prepared_id);
        }
        portal
    }

    /// Drops the cached result descriptor of a prepared statement once neither
    /// its name entry nor any portal bound from it remains, so a portal keeps
    /// validating the result type it was described with after Close.
    pub(super) fn release_prepared_descriptor(&mut self, prepared_id: u64) {
        let named = self
            .prepared_statements
            .values()
            .any(|prepared| prepared.id == prepared_id);
        let bound = self
            .portals
            .values()
            .any(|portal| portal.prepared_id == prepared_id);
        if !named && !bound {
            self.prepared_result_descriptors.remove(&prepared_id);
            self.dml_plan_cache_keys.remove(&prepared_id);
        }
    }

    /// Called only inside the captured Bind owner's publication guard.
    pub(super) fn publish_bound_portal(
        &mut self,
        portal: Portal,
        identity: crate::app::FailureAuthorityIdentity,
        mut binding: Option<PortalBinding>,
        runtime: &RuntimeState,
        limit: usize,
    ) -> Result<(), cassie_runtime::CassieError> {
        let replaced = self.portals.contains_key(&portal.name);
        if !replaced && self.portals.len() >= limit {
            return Err(cassie_runtime::CassieError::ResourceLimit(
                "portal limit exceeded".to_owned(),
            ));
        }
        let portal_directory =
            PortalDirectory::prepare(&self.portals, &portal.name, &self.portal_memory_controls)?;
        let statement_directory = if binding.is_some() {
            PortalDirectory::prepare(
                &self.portal_statements,
                &portal.name,
                &self.portal_memory_controls,
            )?
        } else {
            None
        };
        let owner =
            self.portal_owners
                .prepare(&portal.name, identity, &self.portal_memory_controls)?;
        if let Some(read_view) = binding
            .as_mut()
            .and_then(|binding| binding.read_view.take())
        {
            if let Err(error) =
                self.portal_reads
                    .insert(&portal.name, read_view, &self.portal_memory_controls)
            {
                self.portal_owners.release_empty();
                return Err(error);
            }
        } else {
            self.portal_reads.remove(&portal.name);
        }
        self.clear_portal_execution(&portal.name);
        self.portal_owners.publish(owner);
        if let Some(replacement) = portal_directory {
            replacement.install(&mut self.portals, &mut self.portal_directory);
        }
        if let Some(replacement) = statement_directory {
            replacement.install(
                &mut self.portal_statements,
                &mut self.portal_statement_directory,
            );
        }
        if let Some(binding) = binding {
            self.portal_owners
                .attach_trace_parent(&portal.name, binding.trace_parent);
            if let Some(statement) = self.portal_statements.get_mut(&portal.name) {
                *statement = binding.statement;
            } else {
                self.portal_statements
                    .insert(portal.name.clone(), binding.statement);
            }
        }
        if let Some(previous) = self.portals.get_mut(&portal.name) {
            *previous = portal;
        } else {
            self.portals.insert(portal.name.clone(), portal);
        }
        if !replaced {
            runtime.record_pgwire_portal_delta(1);
        }
        Ok(())
    }

    pub(super) fn adopt_operation_portals(&mut self, authority: &crate::app::FailureAuthority) {
        if let Some((before, after)) = authority.portal_adoption() {
            self.portal_owners.adopt(before, after);
        }
    }

    pub(super) fn portal_owner_identity(
        &self,
        name: &str,
    ) -> Option<crate::app::FailureAuthorityIdentity> {
        self.portal_owners.identity(name)
    }

    pub(super) fn reconcile_portals(
        &mut self,
        identity: crate::app::FailureAuthorityIdentity,
        runtime: &RuntimeState,
    ) {
        let mut removed = self
            .portals
            .keys()
            .filter(|name| !self.portal_owners.belongs_to(name, identity))
            .cloned()
            .collect::<Vec<_>>();
        removed.extend(self.portal_owners.expire_rolled_back(identity));
        self.remove_owned_portal_names(&removed, runtime);
    }

    pub(super) fn clear_portals_owned_by(
        &mut self,
        identity: crate::app::FailureAuthorityIdentity,
        runtime: &RuntimeState,
    ) {
        let removed = self
            .portals
            .keys()
            .filter(|name| self.portal_owners.belongs_to(name, identity))
            .cloned()
            .collect::<Vec<_>>();
        self.remove_owned_portal_names(&removed, runtime);
    }

    fn remove_owned_portal_names(&mut self, names: &[String], runtime: &RuntimeState) {
        for name in names {
            self.remove_portal(name);
        }
        record_negative_delta(names.len(), |delta| {
            runtime.record_pgwire_portal_delta(delta);
        });
    }

    /// The statement a portal runs: its own retained copy, else the live entry.
    pub(super) fn statement_for_portal(&self, portal: &Portal) -> Option<&PreparedStatement> {
        self.portal_statements.get(&portal.name).or_else(|| {
            self.prepared_statements
                .get(&portal.statement_name)
                .filter(|prepared| prepared.id == portal.prepared_id)
        })
    }

    #[cfg(test)]
    pub(super) fn remove_portals_for_prepared_id(&mut self, prepared_id: u64) -> usize {
        let names = self
            .portals
            .iter()
            .filter_map(|(name, portal)| {
                (portal.prepared_id == prepared_id).then_some(name.clone())
            })
            .collect::<Vec<_>>();
        for name in &names {
            self.remove_portal(name);
        }
        names.len()
    }

    pub(super) fn admit_prepared_directory(&mut self, name: &str) -> Result<(), CassieError> {
        use cassie_runtime::memory::retained::{add, hash_table_bytes};

        if self.prepared_statements.contains_key(name) {
            return Ok(());
        }
        let needed = add(self.prepared_statements.len(), 1)?;
        if needed <= self.prepared_statements.capacity() {
            return Ok(());
        }
        let bytes = hash_table_bytes::<(String, PreparedStatement)>(needed)?;
        let lease = self.portal_memory_controls.reserve_query_memory(bytes)?;
        let mut replacement = HashMap::new();
        replacement.try_reserve(needed).map_err(|error| {
            CassieError::ResourceLimit(format!(
                "prepared statement directory allocation failed: {error}"
            ))
        })?;
        if hash_table_bytes::<(String, PreparedStatement)>(replacement.capacity())? > bytes {
            return Err(CassieError::ResourceLimit(
                "prepared statement directory exceeded admission".into(),
            ));
        }
        replacement.extend(self.prepared_statements.drain());
        self.prepared_statements = replacement;
        self.prepared_directory = Some(lease);
        Ok(())
    }

    pub(super) fn release_empty_prepared_directory(&mut self) {
        if self.prepared_statements.is_empty() {
            self.prepared_statements = HashMap::new();
            self.prepared_directory = None;
        }
    }

    pub(super) fn remove_prepared_statement(&mut self, name: &str) -> Option<PreparedStatement> {
        let removed = self.prepared_statements.remove(name);
        self.release_empty_prepared_directory();
        removed
    }

    pub(super) fn reset_unnamed_query_objects(&mut self, runtime: &RuntimeState) {
        if let Some(statement) = self.remove_prepared_statement("") {
            runtime.record_pgwire_prepared_delta(-1);
            self.release_prepared_descriptor(statement.id);
        }
        // Named portals own the statement they were bound from and survive.
        if self.remove_portal("").is_some() {
            runtime.record_pgwire_portal_delta(-1);
        }
    }

    /// Drops named protocol statements that SQL `DEALLOCATE` or
    /// `DISCARD ALL` removed from the session's shared namespace.
    pub(super) fn sync_sql_deallocations(
        &mut self,
        session: &CassieSession,
        runtime: &RuntimeState,
    ) {
        let epoch = session.prepared_wire_epoch();
        if epoch == self.prepared_wire_epoch {
            return;
        }
        self.prepared_wire_epoch = epoch;
        let removed = self
            .prepared_statements
            .iter()
            .filter(|(name, prepared)| {
                !name.is_empty() && !session.has_wire_prepared(name, prepared.id)
            })
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>();
        for name in removed {
            if let Some(prepared) = self.remove_prepared_statement(&name) {
                runtime.record_pgwire_prepared_delta(-1);
                self.release_prepared_descriptor(prepared.id);
            }
        }
    }

    pub(super) fn clear_query_cancellation(
        &self,
        cancellation: &cassie_runtime::controls::QueryCancellationHandle,
    ) {
        if let Some(registration) = self.backend_registration.as_ref() {
            registration.clear_query(cancellation);
        }
    }

    pub(super) fn cleanup_pgwire_objects(&mut self, runtime: &RuntimeState) {
        record_negative_delta(self.prepared_statements.len(), |delta| {
            runtime.record_pgwire_prepared_delta(delta);
        });
        record_negative_delta(self.portals.len(), |delta| {
            runtime.record_pgwire_portal_delta(delta);
        });
        self.prepared_statements.clear();
        self.release_empty_prepared_directory();
        self.prepared_result_descriptors.clear();
        self.dml_plan_cache_keys.clear();
        let portal_names = self.portals.keys().cloned().collect::<Vec<_>>();
        for name in portal_names {
            self.remove_portal(&name);
        }
    }

    #[cfg(test)]
    pub(super) fn clear_all_portals(&mut self, runtime: &RuntimeState) {
        record_negative_delta(self.portals.len(), |delta| {
            runtime.record_pgwire_portal_delta(delta);
        });
        let portal_names = self.portals.keys().cloned().collect::<Vec<_>>();
        for name in portal_names {
            self.remove_portal(&name);
        }
    }
}

fn record_negative_delta(count: usize, record: impl FnOnce(isize)) {
    if count == 0 {
        return;
    }
    let delta = isize::try_from(count).unwrap_or(isize::MAX);
    record(-delta);
}
