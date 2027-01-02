use super::auth::verify_password;
use super::{current_time_millis, normalize_role_name, Cassie, Instant, RoleMeta};
use crate::catalog::RoleGrantTarget;
use crate::embeddings::VectorIndexRecord;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_storage::adapter::QueryStorageRequest;
use cassie_storage::StorageError;
use std::collections::BTreeSet;

impl Cassie {
    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn hydrate_catalog(&self) -> Result<(), CassieError> {
        self.reload_catalog(None)
    }

    /// Loads the catalog. While a schema change in `changed_database` is open,
    /// its transaction can write to no other database, so nothing derived is
    /// rebuilt for one. A schema change leaves every vector as it was, so only
    /// startup restores vectors.
    pub(crate) fn reload_catalog(&self, changed_database: Option<&str>) -> Result<(), CassieError> {
        let started_at = Instant::now();
        self.reset_catalog_hydration();
        self.hydrate_databases()?;
        self.hydrate_namespaces();
        self.hydrate_collections()?;
        self.hydrate_projection_state()?;
        self.hydrate_operational_metadata(changed_database.is_none())?;
        self.hydrate_collection_cardinality_stats(changed_database)?;
        self.hydrate_programmable_metadata()?;
        let _healed = self.catalog.reconcile_embedded_composites();
        let _healed_enums = self.catalog.reconcile_embedded_enums();
        self.hydrate_time_series_metadata(changed_database.is_none())?;
        self.hydrate_maintenance_debt()?;
        self.hydrate_roles(changed_database.is_none())?;
        self.hydrate_role_object_grants()?;
        self.hydrate_object_comments()?;
        self.runtime.record_catalog_hydration(started_at.elapsed());
        Ok(())
    }

    fn reset_catalog_hydration(&self) {
        self.catalog.clear();
        self.invalidate_plan_cache();
    }

    fn hydrate_databases(&self) -> Result<(), CassieError> {
        let databases = self.midge.list_databases().map_err(|error| {
            self.runtime.record_storage_access("schema", false, false);
            CassieError::Storage(format!("list databases: {error}"))
        })?;
        self.runtime.record_storage_access("schema", false, true);
        for database in databases {
            self.catalog.register_database_metadata(database);
        }
        Ok(())
    }

    fn hydrate_namespaces(&self) {
        let namespaces = self.midge.list_namespaces_canonical();
        self.runtime.record_storage_access("schema", false, true);
        for namespace in namespaces {
            match self.midge.namespace_metadata(&namespace) {
                Ok(Some(mut metadata)) => {
                    metadata.name = namespace;
                    self.catalog.register_namespace_meta(metadata);
                }
                _ => self.catalog.register_namespace(&namespace, None),
            }
        }
    }

    fn hydrate_collections(&self) -> Result<(), CassieError> {
        let mut collections = self.midge.list_collections();
        self.runtime.record_storage_access("schema", false, true);
        if collections.is_empty() {
            collections = self.midge.list_collections_from_schema();
            self.runtime.record_storage_access("schema", false, true);
        }

        for name in collections {
            self.hydrate_collection(&name)?;
        }
        Ok(())
    }

    fn hydrate_collection(&self, name: &str) -> Result<(), CassieError> {
        self.runtime.record_storage_access("schema", false, true);
        let Some(schema) = self.midge.collection_schema(name) else {
            return Ok(());
        };
        let constraints = self
            .midge
            .load_constraints(name)
            .map(crate::catalog::constraints::attach_storage_constraints)
            .map_err(|error| {
                self.runtime.record_storage_access("schema", false, false);
                CassieError::Storage(format!("load constraints for collection '{name}': {error}"))
            })?;
        let metadata = self.midge.collection_metadata(name).map_err(|error| {
            self.runtime.record_storage_access("schema", false, false);
            CassieError::Storage(format!("load collection metadata for '{name}': {error}"))
        })?;
        if let Some(stored) = metadata.as_ref() {
            if !stored.has_supported_storage_version() {
                self.runtime.record_storage_access("schema", false, false);
                return Err(CassieError::Storage(format!(
                    "table '{name}' has unsupported storage version {}; this binary supports version {}",
                    stored.storage_version,
                    crate::catalog::collections::SUPPORTED_COLLECTION_STORAGE_VERSION
                )));
            }
        }
        self.runtime.record_storage_access("schema", false, true);
        self.catalog.register_collection_meta_with_constraints(
            metadata.unwrap_or_else(|| crate::catalog::CollectionMeta::new(name, None)),
            schema
                .fields
                .into_iter()
                .map(|field| (field.name, field.data_type))
                .collect(),
            constraints,
        );
        let projection_metadata = self
            .midge
            .projection_metadata(name)?
            .unwrap_or_else(|| crate::catalog::ProjectionMeta::new(name, 1));
        // Every column change bumps the persisted schema version, which is the
        // monotone revision of the table's row type.
        self.catalog
            .set_row_type_revision(name, u64::from(projection_metadata.schema_version));
        self.catalog
            .register_projection_metadata(projection_metadata);
        Ok(())
    }

    fn hydrate_projection_state(&self) -> Result<(), CassieError> {
        let projection_metadata = self.midge.list_projection_metadata().map_err(|error| {
            self.runtime.record_storage_access("schema", false, false);
            CassieError::Storage(format!("list projection metadata: {error}"))
        })?;
        self.runtime.record_storage_access("schema", false, true);
        for metadata in projection_metadata {
            if metadata.kind == crate::catalog::ProjectionKind::Materialized {
                self.catalog.register_projection_metadata(metadata);
            }
        }

        let comparison_reports =
            self.midge
                .list_projection_comparison_reports()
                .map_err(|error| {
                    self.runtime.record_storage_access("schema", false, false);
                    CassieError::Storage(format!("list projection comparison reports: {error}"))
                })?;
        self.runtime.record_storage_access("schema", false, true);
        for report in comparison_reports {
            self.catalog.register_projection_comparison_report(report);
        }

        let consistency_reports =
            self.midge
                .list_projection_consistency_reports()
                .map_err(|error| {
                    self.runtime.record_storage_access("schema", false, false);
                    CassieError::Storage(format!("list projection consistency reports: {error}"))
                })?;
        self.runtime.record_storage_access("schema", false, true);
        for report in consistency_reports {
            self.catalog.register_projection_consistency_report(report);
        }

        let repair_reports = self
            .midge
            .list_projection_repair_reports()
            .map_err(|error| {
                self.runtime.record_storage_access("schema", false, false);
                CassieError::Storage(format!("list projection repair reports: {error}"))
            })?;
        self.runtime.record_storage_access("schema", false, true);
        for report in repair_reports {
            self.catalog.register_projection_repair_report(report);
        }
        Ok(())
    }

    fn hydrate_operational_metadata(&self, startup: bool) -> Result<(), CassieError> {
        let assignments = self.midge.list_operational_assignments().map_err(|error| {
            self.runtime.record_storage_access("schema", false, false);
            CassieError::Storage(format!("list operational assignments: {error}"))
        })?;
        self.runtime.record_storage_access("schema", false, true);
        for assignment in assignments {
            self.catalog.register_operational_assignment(assignment);
        }

        let indexes = self
            .midge
            .list_vector_indexes_canonical()
            .map_err(|error| {
                self.runtime.record_storage_access("schema", false, false);
                CassieError::Storage(format!("list vector indexes: {error}"))
            })?;
        self.runtime.record_storage_access("schema", false, true);
        for index in indexes {
            self.catalog.register_vector_index(index.clone());
            if startup {
                self.restore_vectors(&index)?;
            }
        }

        let mut indexes = self.midge.list_indexes().map_err(|error| {
            self.runtime.record_storage_access("schema", false, false);
            CassieError::Storage(format!("list indexes: {error}"))
        })?;
        self.runtime.record_storage_access("schema", false, true);
        // Reserve stored assignments before visiting legacy candidates in a
        // reproducible order, regardless of their physical scan order.
        indexes.sort_unstable_by(|left, right| {
            left.catalog_oid()
                .is_none()
                .cmp(&right.catalog_oid().is_none())
                .then_with(|| left.collection.cmp(&right.collection))
                .then_with(|| left.name.cmp(&right.name))
        });
        for mut index in indexes {
            if index.catalog_oid().is_none() {
                let candidate = crate::catalog::object_identity::catalog_index_oid(&index);
                let selected = self.catalog.legacy_index_oid_for_registration(&index);
                if selected != candidate {
                    self.midge.update_index_metadata(
                        &index.collection,
                        &index.name,
                        |stored| {
                            if *stored != index {
                                return Err(cassie_storage::adapter::StorageError::Execution(
                                    "legacy index changed during catalog hydration".into(),
                                ));
                            }
                            stored.set_catalog_oid_if_missing(selected);
                            Ok(())
                        },
                        |_| {},
                    )?;
                }
                index.set_catalog_oid_if_missing(selected);
            }
            index.clear_storage_ids();
            self.catalog.register_index(index);
        }

        // The removed CREATE GRAPH feature is not converted: its stored state is dropped.
        self.midge.purge_legacy_graph_state().map_err(|error| {
            self.runtime.record_storage_access("schema", false, false);
            CassieError::Storage(format!("remove legacy graph state: {error}"))
        })?;
        self.runtime.record_storage_access("schema", false, true);

        let property_graphs = self.midge.list_property_graphs().map_err(|error| {
            self.runtime.record_storage_access("schema", false, false);
            CassieError::Storage(format!("list property graphs: {error}"))
        })?;
        self.runtime.record_storage_access("schema", false, true);
        for graph in property_graphs {
            self.catalog.register_property_graph(graph);
        }

        let sequences = self.midge.list_sequences().map_err(|error| {
            self.runtime.record_storage_access("schema", false, false);
            CassieError::Storage(format!("list sequences: {error}"))
        })?;
        self.runtime.record_storage_access("schema", false, true);
        for mut sequence in sequences {
            // Only startup may write: an open schema change holds its database.
            if startup {
                sequence = self.repair_sequence_name(sequence)?;
                sequence = self.repair_restored_sequence_owner(sequence)?;
            }
            self.catalog.register_sequence(sequence);
        }
        if startup {
            self.repair_restored_constraints()?;
        }
        Ok(())
    }

    fn hydrate_collection_cardinality_stats(
        &self,
        changed_database: Option<&str>,
    ) -> Result<(), CassieError> {
        for collection in self.catalog.list_collections_canonical() {
            let may_rebuild = changed_database.is_none_or(|database| {
                crate::catalog::relation_belongs_to_database(&collection.name, database)
            });
            self.hydrate_cardinality_stats(&collection.name, may_rebuild)?;
        }
        Ok(())
    }

    fn hydrate_programmable_metadata(&self) -> Result<(), CassieError> {
        let extensions = self.midge.list_extensions().map_err(|error| {
            self.runtime.record_storage_access("schema", false, false);
            CassieError::Storage(format!("list extension metadata: {error}"))
        })?;
        self.runtime.record_storage_access("schema", false, true);
        for metadata in extensions {
            self.catalog.register_extension(metadata);
        }

        let composite_types = self.midge.list_composite_types().map_err(|error| {
            self.runtime.record_storage_access("schema", false, false);
            CassieError::Storage(format!("list composite type metadata: {error}"))
        })?;
        self.runtime.record_storage_access("schema", false, true);
        for metadata in composite_types {
            self.catalog.register_composite_type(metadata);
        }

        let domain_types = self.midge.list_domain_types().map_err(|error| {
            self.runtime.record_storage_access("schema", false, false);
            CassieError::Storage(format!("list domain type metadata: {error}"))
        })?;
        self.runtime.record_storage_access("schema", false, true);
        for metadata in domain_types {
            self.catalog.register_domain_type(metadata);
        }

        let enum_types = self.midge.list_enum_types().map_err(|error| {
            self.runtime.record_storage_access("schema", false, false);
            CassieError::Storage(format!("list enum type metadata: {error}"))
        })?;
        self.runtime.record_storage_access("schema", false, true);
        for metadata in enum_types {
            self.catalog.register_enum_type(metadata);
        }

        let functions = self.midge.list_functions().map_err(|error| {
            self.runtime.record_storage_access("schema", false, false);
            CassieError::Storage(format!("list functions: {error}"))
        })?;
        self.runtime.record_storage_access("schema", false, true);
        for metadata in functions {
            self.catalog.register_function(metadata);
        }

        let procedures = self.midge.list_procedures().map_err(|error| {
            self.runtime.record_storage_access("schema", false, false);
            CassieError::Storage(format!("list procedures: {error}"))
        })?;
        self.runtime.record_storage_access("schema", false, true);
        for metadata in procedures {
            self.catalog.register_procedure(metadata);
        }

        let views = self.midge.list_views().map_err(|error| {
            self.runtime.record_storage_access("schema", false, false);
            CassieError::Storage(format!("list views: {error}"))
        })?;
        self.runtime.record_storage_access("schema", false, true);
        for metadata in views {
            self.catalog.register_view(metadata);
        }
        Ok(())
    }

    fn hydrate_time_series_metadata(&self, startup: bool) -> Result<(), CassieError> {
        let rollups = self.midge.list_rollups().map_err(|error| {
            self.runtime.record_storage_access("schema", false, false);
            CassieError::Storage(format!("list rollups: {error}"))
        })?;
        self.runtime.record_storage_access("schema", false, true);
        for metadata in rollups {
            // Only startup may write: an open schema change holds its database.
            let current = if startup {
                self.repair_stale_rollup(metadata)?
            } else {
                Some(metadata)
            };
            if let Some(metadata) = current {
                self.catalog.register_rollup(metadata);
            }
        }

        let retention_policies = self.midge.list_retention_policies().map_err(|error| {
            self.runtime.record_storage_access("schema", false, false);
            CassieError::Storage(format!("list retention policies: {error}"))
        })?;
        self.runtime.record_storage_access("schema", false, true);
        for metadata in retention_policies {
            self.catalog.register_retention_policy(metadata);
        }
        Ok(())
    }

    /// Publishes the normalized vectors of an index whose build did not finish.
    /// If the query memory budget refuses it, the index stays unpublished and
    /// searches read the rows.
    fn restore_vectors(&self, index: &VectorIndexRecord) -> Result<(), CassieError> {
        let mut controls = self.runtime.query_controls(Instant::now());
        controls.deadline = None;
        let restored = self
            .midge
            .restore_normalized_vectors_for_index(index, &controls.storage_request())
            .map_err(CassieError::from);
        match restored {
            Err(CassieError::ResourceLimit(reason)) => {
                tracing::warn!(
                    table = %index.collection,
                    field = %index.field,
                    %reason,
                    "the normalized vectors are left unpublished"
                );
                Ok(())
            }
            result => result,
        }
    }

    fn hydrate_maintenance_debt(&self) -> Result<(), CassieError> {
        let debts = self.midge.list_maintenance_debt().map_err(|error| {
            self.runtime.record_storage_access("data", false, false);
            CassieError::Storage(format!("list maintenance debt: {error}"))
        })?;
        self.runtime.record_storage_access("data", false, true);
        for debt in debts {
            self.catalog
                .register_maintenance_debt(crate::catalog::MaintenanceDebtMeta::new(
                    debt.collection,
                    debt.artifact,
                    debt.target_generation,
                    debt.retry_count,
                    debt.last_error,
                ));
        }
        Ok(())
    }

    fn hydrate_roles(&self, startup: bool) -> Result<(), CassieError> {
        let mut roles = self.midge.list_roles().map_err(|error| {
            self.runtime.record_storage_access("schema", false, false);
            CassieError::Storage(format!("list roles: {error}"))
        })?;
        self.runtime.record_storage_access("schema", false, true);

        let admin_name = normalize_role_name(&self.auth_user);
        if let Some(role) = roles.iter_mut().find(|role| role.name == admin_name) {
            self.reconcile_bootstrap_role_password(role)?;
        } else {
            let password_hash = self
                .initialize_bootstrap_password_hash()?
                .map(str::to_owned);
            let role = RoleMeta::bootstrap_admin(&self.auth_user, password_hash);
            self.midge.put_role(&role).map_err(|error| {
                self.runtime.record_storage_access("schema", false, false);
                CassieError::Storage(format!("create bootstrap role: {error}"))
            })?;
            self.runtime.record_storage_access("schema", false, true);
            roles.push(role);
        }
        for role in roles.iter_mut().filter(|role| !role.is_admin) {
            // Only startup may write: later, another session can change the
            // same role between this read and the write.
            if startup && self.revoke_grants_on_missing_databases(role) {
                self.persist_migrated_role(role)?;
            }
            if role.database_grants.is_none() {
                role.grant_database(&self.default_database);
                self.persist_migrated_role(role)?;
            }
        }

        for role in roles {
            self.catalog.register_role(role);
        }

        Ok(())
    }

    fn hydrate_object_comments(&self) -> Result<(), CassieError> {
        let comments = self.midge.list_object_comments().map_err(|error| {
            self.runtime.record_storage_access("schema", false, false);
            CassieError::Storage(format!("list object comments: {error}"))
        })?;
        self.runtime.record_storage_access("schema", false, true);
        for comment in comments {
            self.catalog.register_object_comment(comment);
        }
        Ok(())
    }

    fn hydrate_role_object_grants(&self) -> Result<(), CassieError> {
        let grants = self.midge.list_role_object_grants().map_err(|error| {
            self.runtime.record_storage_access("schema", false, false);
            CassieError::Storage(format!("list role object grants: {error}"))
        })?;
        self.runtime.record_storage_access("schema", false, true);

        let role_ids = self
            .catalog
            .list_roles()
            .into_iter()
            .map(|role| role.object_id)
            .chain([crate::catalog::PUBLIC_ROLE_ID])
            .collect::<BTreeSet<_>>();
        let database_names = self
            .catalog
            .list_databases()
            .into_iter()
            .map(|database| (database.physical_family, database.name))
            .collect::<std::collections::HashMap<_, _>>();
        let namespaces = self.catalog.list_namespaces();
        let collections = self.catalog.list_collections_canonical();
        let views = self.view_grant_targets();
        let mut stale_roles = BTreeSet::new();
        let mut stale_targets = Vec::<(String, RoleGrantTarget)>::new();

        for grant in grants {
            if !role_ids.contains(&grant.role_id) {
                stale_roles.insert(grant.role_id);
                continue;
            }
            let database_name = database_names.get(&grant.database_family);
            let target_exists = match (&grant.target, database_name) {
                (RoleGrantTarget::Schema(object_id), Some(database)) => {
                    namespaces.iter().any(|namespace| {
                        namespace.object_id == *object_id
                            && crate::catalog::schema_database_name(&namespace.name)
                                .is_some_and(|name| name.eq_ignore_ascii_case(database))
                    })
                }
                (RoleGrantTarget::Table(object_id), Some(database)) => {
                    collections.iter().any(|collection| {
                        collection.storage_id == *object_id
                            && crate::catalog::relation_database_name(&collection.name)
                                .is_some_and(|name| name.eq_ignore_ascii_case(database))
                    })
                }
                (RoleGrantTarget::View(_), Some(database)) => views
                    .iter()
                    .any(|(owner, target)| owner == database && target == &grant.target),
                (_, None) => false,
            };
            if target_exists {
                self.catalog.register_role_object_grant(grant);
            } else if !stale_targets
                .iter()
                .any(|(family, target)| family == &grant.database_family && target == &grant.target)
            {
                stale_targets.push((grant.database_family, grant.target));
            }
        }

        for role_id in stale_roles {
            self.midge
                .delete_role_object_grants_for_role(role_id)
                .map_err(|error| {
                    self.runtime.record_storage_access("schema", false, false);
                    CassieError::Storage(format!("remove stale role object grants: {error}"))
                })?;
            self.runtime.record_storage_access("schema", false, true);
        }
        for (database_family, target) in stale_targets {
            self.midge
                .delete_role_object_grants_for_targets(&database_family, &[target])
                .map_err(|error| {
                    self.runtime.record_storage_access("schema", false, false);
                    CassieError::Storage(format!("remove stale target grants: {error}"))
                })?;
            self.runtime.record_storage_access("schema", false, true);
        }
        Ok(())
    }

    /// The database and the grant target of each view and materialized view.
    fn view_grant_targets(&self) -> Vec<(String, RoleGrantTarget)> {
        let views = self.catalog.list_views().into_iter().map(|view| view.name);
        let materialized = self
            .catalog
            .list_projection_metadata()
            .into_iter()
            .map(|projection| projection.collection);
        views
            .chain(materialized)
            .filter_map(|name| {
                let target = self.catalog.relation_grant_target(&name)?;
                Some((crate::catalog::relation_database_name(&name)?, target))
            })
            .collect()
    }

    /// Drops the CONNECT grants that an older version kept after `DROP
    /// DATABASE`. They would open the next database with the same name. A grant
    /// holds the name in lower case and the database keeps its own spelling.
    fn revoke_grants_on_missing_databases(&self, role: &mut RoleMeta) -> bool {
        let databases = self.catalog.list_databases();
        let missing = role
            .database_grants
            .iter()
            .flatten()
            .chain(&role.explicit_database_grants)
            .filter(|grant| {
                !databases
                    .iter()
                    .any(|database| database.name.eq_ignore_ascii_case(grant))
            })
            .cloned()
            .collect::<BTreeSet<_>>();
        for database in &missing {
            role.revoke_database(database);
        }
        !missing.is_empty()
    }

    fn persist_migrated_role(&self, role: &RoleMeta) -> Result<(), CassieError> {
        self.midge.put_role(role).map_err(|error| {
            self.runtime.record_storage_access("schema", false, false);
            CassieError::Storage(format!("migrate role database grants: {error}"))
        })?;
        self.runtime.record_storage_access("schema", false, true);
        Ok(())
    }

    fn reconcile_bootstrap_role_password(&self, role: &mut RoleMeta) -> Result<(), CassieError> {
        let password_matches = match role.password_hash.as_deref() {
            Some(hash) if !self.auth_password.is_empty() => {
                verify_password(hash, &self.auth_password).unwrap_or(false)
            }
            None => self.auth_password.is_empty(),
            Some(_) => false,
        };
        if password_matches {
            if let Some(hash) = role.password_hash.as_deref() {
                self.remember_bootstrap_password_hash(hash);
            }
            return Ok(());
        }

        role.password_hash = self
            .initialize_bootstrap_password_hash()?
            .map(str::to_owned);
        self.midge.put_role(role).map_err(|error| {
            self.runtime.record_storage_access("schema", false, false);
            CassieError::Storage(format!("rotate bootstrap role credentials: {error}"))
        })?;
        self.runtime.record_storage_access("schema", false, true);
        Ok(())
    }

    fn hydrate_cardinality_stats(
        &self,
        collection: &str,
        may_rebuild: bool,
    ) -> Result<(), CassieError> {
        self.runtime.record_cardinality_read();
        match self.midge.get_cardinality_stats(collection) {
            Ok(Some(stats)) if stats.hydrated => {
                self.catalog.hydrate_cardinality_stats(collection, stats);
                Ok(())
            }
            Ok(_) => {
                self.runtime.record_cardinality_unavailable();
                if !may_rebuild {
                    return Ok(());
                }
                let controls = self.runtime.query_controls(Instant::now());
                self.rebuild_cardinality_hint(collection, &controls)
                    .map(|_| ())
            }
            Err(error) => Err(CassieError::Storage(format!(
                "load cardinality stats for collection '{collection}': {error}"
            ))),
        }
    }

    pub(crate) fn refresh_cardinality_stats(&self, collection: &str) -> Result<(), CassieError> {
        let controls = self.runtime.query_controls(Instant::now());
        self.refresh_cardinality_stats_with_controls(collection, &controls)
    }

    pub(super) fn refresh_cardinality_stats_with_controls(
        &self,
        collection: &str,
        controls: &QueryExecutionControls,
    ) -> Result<(), CassieError> {
        if !self.rebuild_cardinality_hint(collection, controls)? {
            self.runtime.record_cardinality_unavailable();
        }
        Ok(())
    }

    fn rebuild_cardinality_hint(
        &self,
        collection: &str,
        controls: &QueryExecutionControls,
    ) -> Result<bool, CassieError> {
        match self
            .midge
            .rebuild_cardinality_stats_with_controls(collection, &controls.storage_request())
        {
            Ok(stats) => {
                let (stats, _admission) = stats.into_parts();
                self.runtime.record_cardinality_rebuild();
                self.runtime.record_cardinality_write();
                self.catalog.hydrate_cardinality_stats(collection, stats);
                Ok(true)
            }
            Err(
                StorageError::ResourceLimit(_)
                | StorageError::QueryCanceled
                | StorageError::DeadlineExceeded
                | StorageError::RestDeadlineExceeded,
            ) => {
                self.catalog.clear_cardinality_stats(collection);
                Ok(false)
            }
            Err(error) => Err(CassieError::Storage(format!(
                "rebuild cardinality stats for collection '{collection}': {error}"
            ))),
        }
    }

    pub(crate) fn hydrate_runtime_feedback(&self) -> Result<(), CassieError> {
        let records = self
            .midge
            .list_runtime_feedback_records()
            .map_err(|error| {
                self.runtime.record_storage_access("schema", false, false);
                CassieError::Storage(format!("list operator feedback: {error}"))
            })?;
        self.runtime.record_storage_access("schema", false, true);

        let current_epoch = self.runtime.schema_epoch();
        let effective_epoch = if current_epoch == 0 {
            records
                .iter()
                .map(|(key, _record)| key.schema_epoch)
                .max()
                .unwrap_or(current_epoch)
        } else {
            current_epoch
        };
        if effective_epoch != current_epoch {
            self.runtime.set_schema_epoch(effective_epoch);
        }
        let now_ms = current_time_millis();
        let ttl_ms = self
            .runtime
            .limits()
            .feedback_ttl_seconds
            .saturating_mul(1_000);
        let hydrated = records
            .into_iter()
            .filter(|(key, record)| {
                key.schema_epoch == effective_epoch
                    && (ttl_ms == 0 || now_ms.saturating_sub(record.last_seen_ms) <= ttl_ms)
            })
            .collect::<Vec<_>>();
        self.runtime.replace_feedback_records(hydrated);
        self.persist_runtime_feedback();
        Ok(())
    }
}
