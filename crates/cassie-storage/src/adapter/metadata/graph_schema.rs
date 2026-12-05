//! Atomic publication of the reserved `cassie_graph` schema (#1268).
use super::composite_types::validate_composite_type;
use super::{key_encoding, CassieError, Midge};
use crate::adapter::{AdapterTransaction, StagedDatabaseFamily};
use crate::catalog::graph_schema::{build_graph_types, graph_schema_namespace};
use crate::catalog::{CompositeTypeMeta, NamespaceMeta};
use cassie_core::types::graph_identity::{GraphTypeKind, GRAPH_SCHEMA_OWNER};

const GRAPH_SCHEMA_ID_COUNT: usize = 1 + GraphTypeKind::ALL.len() * 3;

impl Midge {
    /// Creates the system-owned `cassie_graph` namespace and its three
    /// composite types (with their array and relation OIDs) in one transaction
    /// of the database family: the namespace, its registry entry and every type
    /// become visible together or not at all. The identity counter lives in the
    /// schema family, so identities are drawn from it first; a failed publish
    /// leaves only unused gaps in the counter.
    ///
    /// # Errors
    /// Returns `42710` when a namespace of that name already exists (it is
    /// never taken over) and any storage error; nothing is then published.
    pub fn publish_graph_schema(
        &self,
        database: &str,
    ) -> Result<(NamespaceMeta, Vec<CompositeTypeMeta>), CassieError> {
        let canonical = self.canonical_namespace_name(&graph_schema_namespace(database));
        let mut tx =
            self.begin_database_adapter_tx(database, cntryl_midge::TransactionMode::ReadWrite)?;
        tx.set_conflict_policy(cntryl_midge::ConflictPolicy::AbortOnWriteConflict);
        let namespace_key = Self::namespace_key(&canonical);
        if tx.get(&namespace_key).map_err(CassieError::from)?.is_some() {
            return Err(CassieError::diagnostic(
                "42710",
                format!(
                    "schema \"{}\" already exists",
                    cassie_core::types::graph_identity::GRAPH_SCHEMA
                ),
            ));
        }
        let ids = self.allocate_object_ids::<GRAPH_SCHEMA_ID_COUNT>()?;
        self.write_graph_schema(tx, database, canonical, ids)
    }

    pub(in crate::adapter) fn stage_restored_graph_schema(
        &self,
        staged: &StagedDatabaseFamily,
        schema_tx: &mut AdapterTransaction,
        imported_frontier: u64,
        canonical: String,
    ) -> Result<(NamespaceMeta, Vec<CompositeTypeMeta>), CassieError> {
        let database = &staged.metadata.name;
        let mut tx = self
            .begin_raw_adapter_tx(staged.handle.id(), cntryl_midge::TransactionMode::ReadWrite)?;
        tx.set_conflict_policy(cntryl_midge::ConflictPolicy::AbortOnWriteConflict);
        if tx
            .get(&Self::namespace_key(&canonical))
            .map_err(CassieError::from)?
            .is_some()
        {
            return Err(CassieError::InvalidQuery(format!(
                "staged graph namespace '{canonical}' changed during restore"
            )));
        }
        let ids = Self::allocate_object_ids_to_tx(schema_tx, imported_frontier)?;
        self.write_graph_schema(tx, database, canonical, ids)
    }

    fn write_graph_schema(
        &self,
        mut tx: AdapterTransaction,
        database: &str,
        canonical: String,
        [namespace_id, type_ids @ ..]: [u64; GRAPH_SCHEMA_ID_COUNT],
    ) -> Result<(NamespaceMeta, Vec<CompositeTypeMeta>), CassieError> {
        let mut namespace = NamespaceMeta::new(&canonical, None);
        namespace.object_id = namespace_id;
        namespace.system_owner = Some(GRAPH_SCHEMA_OWNER.to_owned());
        let mut type_ids = type_ids.into_iter();
        let types = build_graph_types(database, || {
            type_ids.next().ok_or_else(|| {
                CassieError::Execution("reserved graph schema object IDs exhausted".to_owned())
            })
        })?;
        for metadata in &types {
            validate_composite_type(metadata)?;
            let value = serde_json::to_vec(metadata).map_err(|error| {
                CassieError::Parse(format!("serialize composite type metadata: {error}"))
            })?;
            tx.put(
                key_encoding::composite_type_key(&metadata.name),
                value,
                None,
            )
            .map_err(CassieError::from)?;
        }
        let serialized = serde_json::to_vec(&namespace)
            .map_err(|error| CassieError::Parse(error.to_string()))?;
        tx.put(Self::namespace_key(&canonical), serialized, None)
            .map_err(CassieError::from)?;
        let mut namespaces = Self::load_namespaces(&tx)?;
        namespaces.push(canonical);
        namespaces.sort();
        namespaces.dedup();
        Self::save_namespaces(&mut tx, &namespaces)?;
        tx.commit(self.write_options_buffered())
            .map_err(CassieError::from)?;
        Ok((namespace, types))
    }
}
