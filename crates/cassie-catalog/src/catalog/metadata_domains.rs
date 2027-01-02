use super::Catalog;
use crate::catalog::{
    local_name, name_matches, normalize_role_name, parse_name, ExtensionMeta, FunctionMeta,
    MaintenanceDebtMeta, MaterializedProjectionMeta, NamespaceMeta, ParsedName, ProcedureMeta,
    ProjectionKind, ProjectionMeta, ProjectionVerificationState, RetentionPolicyMeta,
    RoleGrantTarget, RoleMeta, RoleObjectGrantMeta, RoleObjectPrivilege, RollupMeta, RollupState,
    ViewMeta, PUBLIC_ROLE_ID,
};
use crate::revisions::MaterializedNames;
use cassie_runtime::CassieError;
use std::collections::BTreeSet;

impl Catalog {
    /// Whether `table.field` is backed by a PRIMARY KEY, UNIQUE constraint or
    /// single-column unique scalar index other than `excluding_index`, which is
    /// what a FOREIGN KEY may reference.
    #[must_use]
    pub fn has_unique_key_on(
        &self,
        table: &str,
        field: &str,
        excluding_index: Option<&str>,
    ) -> bool {
        let constraints = self.get_constraints(table);
        constraints.iter().any(|candidate| {
            cassie_sql::column_identifier::ColumnIdentifierPath::same_stored_field(
                &candidate.field,
                field,
            ) && crate::catalog::enforces_single_column_uniqueness(candidate, &constraints)
        }) || self
            .list_indexes(table)
            .into_iter()
            .filter(|index| index.unique && index.kind == crate::catalog::IndexKind::Scalar)
            .filter(|index| {
                excluding_index.is_none_or(|name| !index.name.eq_ignore_ascii_case(name))
            })
            .any(|index| {
                let fields = index.normalized_fields();
                fields.len() == 1
                    && cassie_sql::column_identifier::ColumnIdentifierPath::same_stored_field(
                        &fields[0], field,
                    )
            })
    }

    /// Whether a unique index of `table` has exactly the columns `fields`, in any
    /// order. The rows it holds then are all rows of the table.
    #[must_use]
    pub fn has_unique_key_over(
        &self,
        table: &str,
        fields: &[String],
        excluding_index: Option<&str>,
    ) -> bool {
        if let [field] = fields {
            return self.has_unique_key_on(table, field, excluding_index);
        }
        self.list_indexes(table).into_iter().any(|index| {
            let columns = index.normalized_fields();
            index.unique
                && index.kind == crate::catalog::IndexKind::Scalar
                && index.predicate.is_none()
                && index.expressions.is_empty()
                && excluding_index.is_none_or(|name| !index.name.eq_ignore_ascii_case(name))
                && columns.len() == fields.len()
                && fields.iter().all(|field| {
                    columns.iter().any(|column| {
                        cassie_sql::column_identifier::ColumnIdentifierPath::same_stored_field(
                            column, field,
                        )
                    })
                })
        })
    }

    pub fn register_maintenance_debt(&self, metadata: MaintenanceDebtMeta) {
        let key = format!("{}\0{}", metadata.collection, metadata.artifact);
        let mut debts = self.state.objects().maintenance_debts.write();
        let debt = debts.entry(key).insert_entry(metadata);
        self.bump_maintenance_debt_version(&debt.get().artifact);
    }

    pub fn unregister_maintenance_debt(&self, collection: &str, artifact: &str) {
        let key = format!("{collection}\0{artifact}");
        let mut debts = self.state.objects().maintenance_debts.write();
        debts.remove(&key);
        self.bump_maintenance_debt_version(artifact);
    }

    fn bump_maintenance_debt_version(&self, artifact: &str) {
        // Only these post-DML paths report status without publishing schema
        // recovery state. Treat unknown journal and maintenance records as binding changes.
        if matches!(artifact, "rollup" | "materialized_projection") {
            self.bump_maintenance_version();
        } else {
            self.bump_version();
        }
    }

    #[must_use]
    pub fn has_maintenance_debt(&self, collection: &str, artifact: &str) -> bool {
        let key = format!("{collection}\0{artifact}");
        self.state
            .objects()
            .maintenance_debts
            .read()
            .contains_key(&key)
    }

    #[must_use]
    pub fn list_maintenance_debts(&self) -> Vec<MaintenanceDebtMeta> {
        let mut out = self
            .state
            .objects()
            .maintenance_debts
            .read()
            .values()
            .cloned()
            .collect::<Vec<_>>();
        out.sort_by_key(|debt| {
            (
                debt.collection.to_ascii_lowercase(),
                debt.artifact.to_ascii_lowercase(),
            )
        });
        out
    }

    pub fn register_projection_metadata(&self, metadata: ProjectionMeta) {
        let mut projections = self.state.projections().write();
        projections.insert(metadata.collection.clone(), metadata);
        self.bump_version();
    }

    /// Refresh a collection's data-maintenance metadata after a write. A
    /// different or previously unknown projection still changes bindings.
    pub fn refresh_collection_projection_metadata(&self, metadata: ProjectionMeta) {
        let mut projections = self.state.projections().write();
        let same_collection_projection =
            projections
                .get(&metadata.collection)
                .is_some_and(|previous| {
                    previous.kind == ProjectionKind::Collection
                        && metadata.kind == ProjectionKind::Collection
                        && previous.materialized.is_none()
                        && metadata.materialized.is_none()
                        && previous.projection_id == metadata.projection_id
                        && previous.schema_version == metadata.schema_version
                });
        projections.insert(metadata.collection.clone(), metadata);
        if same_collection_projection {
            self.bump_maintenance_version();
        } else {
            self.bump_version();
        }
    }

    /// Hide hashes for the canonical collection while its committed generation
    /// awaits hash maintenance. This advances only the publication revision.
    pub fn mark_collection_projection_hashes_incomplete(&self, collection: &str) {
        let mut projections = self.state.projections().write();
        let Some(metadata) = projections.get_mut(collection).filter(|metadata| {
            metadata.kind == ProjectionKind::Collection && metadata.materialized.is_none()
        }) else {
            return;
        };
        let hashes = &mut metadata.hashes;
        let mut changed = false;
        for coverage in [&mut hashes.rows, &mut hashes.ranges, &mut hashes.root] {
            if coverage.state != ProjectionVerificationState::Incomplete
                || coverage.digest.is_some()
            {
                coverage.state = ProjectionVerificationState::Incomplete;
                coverage.digest = None;
                changed = true;
            }
        }
        if changed {
            self.bump_maintenance_version();
        }
    }

    #[must_use]
    pub fn get_projection_metadata(&self, collection: &str) -> Option<ProjectionMeta> {
        let projections = self.state.projections().read();
        let metadata = projections.get(collection).cloned().or_else(|| {
            projections
                .iter()
                .find(|(stored, _)| name_matches(stored, collection))
                .map(|(_, metadata)| metadata.clone())
        })?;
        if matches!(parse_name(collection), Ok(ParsedName::Unqualified(_))) {
            let mut display = metadata;
            display.collection = local_name(&display.collection);
            Some(display)
        } else {
            Some(metadata)
        }
    }

    #[must_use]
    pub fn list_projection_metadata(&self) -> Vec<ProjectionMeta> {
        let mut out = self
            .state
            .projections()
            .read()
            .values()
            .cloned()
            .collect::<Vec<_>>();
        out.sort_by_key(|projection| projection.collection.to_ascii_lowercase());
        out
    }

    /// Resolve the projection identities once per binding revision. Only
    /// names are retained, so maintenance updates stay visible to callers.
    fn materialized_names(
        &self,
        projections: &std::collections::HashMap<String, ProjectionMeta>,
    ) -> std::sync::Arc<MaterializedNames> {
        self.state.revisions().materialized(|| {
            #[cfg(test)]
            super::derived_memo_tests::record_projection_visits(projections.len());
            let mut names = MaterializedNames::default();
            for (key, projection) in projections {
                if projection.kind == ProjectionKind::Materialized
                    || projection.materialized.is_some()
                {
                    names.names.push(key.clone());
                }
                if projection.kind == ProjectionKind::Materialized {
                    for version in &projection.versions {
                        names
                            .outputs
                            .entry(version.output_collection.clone())
                            .or_insert_with(|| key.clone());
                    }
                }
            }
            names
        })
    }

    /// Names of materialized projections whose source declarations match this write.
    /// The predicate only inspects the definition. No storage operation runs
    /// until this method has released the catalog read guard.
    #[must_use]
    pub fn materialized_projection_names_using(
        &self,
        matches: impl Fn(&MaterializedProjectionMeta) -> bool,
    ) -> Vec<String> {
        let projections = self.state.projections().read();
        let names = self.materialized_names(&projections);
        let mut affected = names
            .names
            .iter()
            .filter_map(|name| {
                let projection = projections.get(name)?;
                projection
                    .materialized
                    .as_ref()
                    .filter(|definition| matches(definition))?;
                Some(projection.collection.clone())
            })
            .collect::<Vec<_>>();
        drop(projections);
        affected.sort_by_key(|name| name.to_ascii_lowercase());
        affected
    }

    /// The projections `keep` accepts, cloned and ordered as
    /// [`Self::list_projection_metadata`] orders them. Rejected projections
    /// are never cloned.
    #[must_use]
    pub fn list_projection_metadata_matching(
        &self,
        keep: impl Fn(&ProjectionMeta) -> bool,
    ) -> Vec<ProjectionMeta> {
        let mut out = self
            .state
            .projections()
            .read()
            .values()
            .filter(|projection| keep(projection))
            .cloned()
            .collect::<Vec<_>>();
        out.sort_by_key(|projection| projection.collection.to_ascii_lowercase());
        out
    }

    #[must_use]
    pub fn get_materialized_projection(&self, name: &str) -> Option<ProjectionMeta> {
        let projections = self.state.projections().read();
        projections
            .get(name)
            .or_else(|| {
                let names = self.materialized_names(&projections);
                names.names.iter().find_map(|stored| {
                    projections.get(stored).filter(|metadata| {
                        metadata.kind == ProjectionKind::Materialized && name_matches(stored, name)
                    })
                })
            })
            .filter(|metadata| metadata.kind == ProjectionKind::Materialized)
            .cloned()
    }

    #[must_use]
    pub fn is_materialized_projection(&self, name: &str) -> bool {
        self.get_materialized_projection(name).is_some()
    }

    #[must_use]
    pub fn materialized_projection_for_output(&self, output: &str) -> Option<ProjectionMeta> {
        let projections = self.state.projections().read();
        let names = self.materialized_names(&projections);
        let owner = names.outputs.get(output)?;
        projections.get(owner).cloned()
    }

    pub fn unregister_projection_metadata(&self, collection: &str) {
        let mut projections = self.state.projections().write();
        projections.remove(collection);
        self.bump_version();
    }

    pub fn register_namespace(&self, name: &str, description: Option<String>) {
        self.register_namespace_meta(NamespaceMeta::new(name, description));
    }

    pub fn register_namespace_meta(&self, metadata: NamespaceMeta) {
        let mut namespaces = self.state.namespaces().write();
        namespaces.insert(metadata.name.clone(), metadata);
        self.bump_version();
    }

    pub fn unregister_namespace(&self, name: &str) {
        self.state.namespaces().write().remove(name);
        self.bump_version();
    }

    pub fn rename_namespace(&self, current_name: &str, next_name: &str) {
        let mut namespaces = self.state.namespaces().write();
        let Some(mut namespace) = namespaces.remove(current_name) else {
            return;
        };
        next_name.clone_into(&mut namespace.name);
        namespaces.insert(next_name.to_string(), namespace);
        self.bump_version();
    }

    #[must_use]
    pub fn get_namespace(&self, name: &str) -> Option<NamespaceMeta> {
        let namespaces = self.state.namespaces().read();
        namespaces.get(name).cloned().or_else(|| {
            namespaces
                .iter()
                .find(|(stored, _)| name_matches(stored, name))
                .map(|(_, metadata)| metadata.clone())
        })
    }

    #[must_use]
    pub fn list_namespaces(&self) -> Vec<NamespaceMeta> {
        let namespaces = self.state.namespaces().read();
        let mut out = namespaces.values().cloned().collect::<Vec<_>>();
        out.sort_by_key(|entry| entry.name.to_ascii_lowercase());
        out
    }

    pub fn register_function(&self, metadata: FunctionMeta) {
        let mut functions = self.state.objects().functions.write();
        functions.insert(metadata.name.to_ascii_lowercase(), metadata);
        self.bump_version();
    }

    pub fn unregister_function(&self, name: &str) {
        self.state
            .objects()
            .functions
            .write()
            .remove(&name.to_ascii_lowercase());
        self.bump_version();
    }

    /// The volatility of the functions called `name`. If schemas hold several of
    /// the name, the least stable one counts, whichever a call would resolve to.
    #[must_use]
    pub fn function_volatility(&self, name: &str) -> Option<crate::catalog::Volatility> {
        use crate::catalog::Volatility;

        let functions = self.state.objects().functions.read();
        functions
            .values()
            .filter(|function| name_matches(&function.name, name))
            .map(|function| &function.volatility)
            .max_by_key(|volatility| match volatility {
                Volatility::Immutable => 0,
                Volatility::Stable => 1,
                Volatility::Volatile => 2,
            })
            .cloned()
    }

    #[must_use]
    pub fn get_function(&self, name: &str) -> Option<FunctionMeta> {
        let key = name.to_ascii_lowercase();
        let functions = self.state.objects().functions.read();
        functions.get(&key).cloned().or_else(|| {
            functions
                .values()
                .find(|function| name_matches(&function.name, name))
                .cloned()
        })
    }

    #[must_use]
    pub fn list_functions(&self) -> Vec<FunctionMeta> {
        let mut out = self
            .state
            .objects()
            .functions
            .read()
            .values()
            .cloned()
            .collect::<Vec<_>>();
        out.sort_by_key(|function| function.name.to_ascii_lowercase());
        out
    }

    pub fn register_view(&self, metadata: ViewMeta) {
        let mut views = self.state.objects().views.write();
        views.insert(metadata.name.clone(), metadata);
        self.bump_version();
    }

    pub fn unregister_view(&self, name: &str) {
        self.state.objects().views.write().remove(name);
        self.bump_version();
    }

    #[must_use]
    pub fn get_view(&self, name: &str) -> Option<ViewMeta> {
        let views = self.state.objects().views.read();
        views.get(name).cloned().or_else(|| {
            views
                .iter()
                .find(|(stored, _)| name_matches(stored, name))
                .map(|(_, metadata)| metadata.clone())
        })
    }

    #[must_use]
    pub fn list_views(&self) -> Vec<ViewMeta> {
        let mut out = self
            .state
            .objects()
            .views
            .read()
            .values()
            .cloned()
            .collect::<Vec<_>>();
        out.sort_by_key(|view| view.name.to_ascii_lowercase());
        out
    }

    pub fn register_extension(&self, metadata: ExtensionMeta) {
        let key = extension_catalog_key(&metadata.database, &metadata.name);
        self.state
            .objects()
            .extensions
            .write()
            .insert(key, metadata);
        self.bump_version();
    }

    pub fn unregister_extension(&self, database: &str, name: &str) {
        self.state
            .objects()
            .extensions
            .write()
            .remove(&extension_catalog_key(database, name));
        self.bump_version();
    }

    #[must_use]
    pub fn get_extension(&self, database: &str, name: &str) -> Option<ExtensionMeta> {
        self.state
            .objects()
            .extensions
            .read()
            .get(&extension_catalog_key(database, name))
            .cloned()
    }

    #[must_use]
    pub fn list_extensions_for_database(&self, database: &str) -> Vec<ExtensionMeta> {
        let database = database.to_ascii_lowercase();
        let mut extensions = self
            .state
            .objects()
            .extensions
            .read()
            .values()
            .filter(|extension| extension.database.eq_ignore_ascii_case(&database))
            .cloned()
            .collect::<Vec<_>>();
        extensions.sort_by_key(|extension| extension.name.to_ascii_lowercase());
        extensions
    }

    #[must_use]
    pub fn list_extensions(&self) -> Vec<ExtensionMeta> {
        let mut extensions = self
            .state
            .objects()
            .extensions
            .read()
            .values()
            .cloned()
            .collect::<Vec<_>>();
        extensions.sort_by_key(|extension| {
            (
                extension.database.to_ascii_lowercase(),
                extension.name.to_ascii_lowercase(),
            )
        });
        extensions
    }

    #[must_use]
    pub fn resolve_pgcrypto_digest(
        &self,
        database: &str,
        function_name: &str,
        search_path: &[String],
    ) -> Option<ExtensionMeta> {
        let parsed = parse_name(function_name).ok()?;
        self.list_extensions_for_database(database)
            .into_iter()
            .find(|extension| {
                if !extension.name.eq_ignore_ascii_case("pgcrypto") {
                    return false;
                }
                let extension_schema = local_name(&extension.schema);
                match &parsed {
                    crate::catalog::ParsedName::Unqualified(name) => {
                        name.eq_ignore_ascii_case("digest")
                            && search_path.iter().any(|schema| {
                                local_name(schema).eq_ignore_ascii_case(&extension_schema)
                            })
                    }
                    crate::catalog::ParsedName::SchemaQualified { schema, name } => {
                        name.eq_ignore_ascii_case("digest")
                            && schema.eq_ignore_ascii_case(&extension_schema)
                    }
                    crate::catalog::ParsedName::DatabaseQualified {
                        database: qualified_database,
                        schema,
                        name,
                    } => {
                        qualified_database.eq_ignore_ascii_case(database)
                            && name.eq_ignore_ascii_case("digest")
                            && schema.eq_ignore_ascii_case(&extension_schema)
                    }
                }
            })
    }

    pub fn register_procedure(&self, metadata: ProcedureMeta) {
        let mut procedures = self.state.objects().procedures.write();
        procedures.insert(metadata.name.to_ascii_lowercase(), metadata);
        self.bump_version();
    }

    pub fn unregister_procedure(&self, name: &str) {
        self.state
            .objects()
            .procedures
            .write()
            .remove(&name.to_ascii_lowercase());
        self.bump_version();
    }

    #[must_use]
    pub fn get_procedure(&self, name: &str) -> Option<ProcedureMeta> {
        let key = name.to_ascii_lowercase();
        let procedures = self.state.objects().procedures.read();
        procedures.get(&key).cloned().or_else(|| {
            procedures
                .values()
                .find(|procedure| name_matches(&procedure.name, name))
                .cloned()
        })
    }

    #[must_use]
    pub fn list_procedures(&self) -> Vec<ProcedureMeta> {
        let mut out = self
            .state
            .objects()
            .procedures
            .read()
            .values()
            .cloned()
            .collect::<Vec<_>>();
        out.sort_by_key(|procedure| procedure.name.to_ascii_lowercase());
        out
    }

    pub fn register_role(&self, metadata: RoleMeta) {
        let mut roles = self.state.objects().roles.write();
        roles.insert(normalize_role_name(&metadata.name), metadata);
        self.bump_version();
    }

    pub fn unregister_role(&self, name: &str) {
        self.state
            .objects()
            .roles
            .write()
            .remove(&normalize_role_name(name));
        self.bump_version();
    }

    #[must_use]
    pub fn get_role(&self, name: &str) -> Option<RoleMeta> {
        self.state
            .objects()
            .roles
            .read()
            .get(&normalize_role_name(name))
            .cloned()
    }

    #[must_use]
    pub fn list_roles(&self) -> Vec<RoleMeta> {
        let mut out = self
            .state
            .objects()
            .roles
            .read()
            .values()
            .cloned()
            .collect::<Vec<_>>();
        out.sort_by_key(|role| role.name.to_ascii_lowercase());
        out
    }

    pub fn register_role_object_grant(&self, grant: RoleObjectGrantMeta) {
        self.state
            .objects()
            .role_object_grants
            .write()
            .insert(grant.catalog_key(), grant);
        self.bump_version();
    }

    pub fn unregister_role_object_grant(&self, grant: &RoleObjectGrantMeta) {
        self.state
            .objects()
            .role_object_grants
            .write()
            .remove(&grant.catalog_key());
        self.bump_version();
    }

    pub fn unregister_role_object_grants_for_role(&self, role_id: u64) {
        let mut grants = self.state.objects().role_object_grants.write();
        let previous_len = grants.len();
        grants.retain(|_, grant| grant.role_id != role_id);
        if grants.len() != previous_len {
            self.bump_version();
        }
    }

    pub fn unregister_role_object_grants_for_database(&self, database_family: &str) {
        let mut grants = self.state.objects().role_object_grants.write();
        let previous_len = grants.len();
        grants.retain(|_, grant| grant.database_family != database_family);
        if grants.len() != previous_len {
            self.bump_version();
        }
    }

    /// Takes CONNECT on `database` from every role.
    pub fn revoke_database_connect_grants(&self, database: &str) {
        let mut roles = self.state.objects().roles.write();
        for role in roles.values_mut() {
            role.revoke_database(database);
        }
        self.bump_version();
    }

    pub fn unregister_role_object_grants_for_target(&self, target: &RoleGrantTarget) {
        let mut grants = self.state.objects().role_object_grants.write();
        let previous_len = grants.len();
        grants.retain(|_, grant| &grant.target != target);
        if grants.len() != previous_len {
            self.bump_version();
        }
    }

    #[must_use]
    pub fn get_role_object_grant(
        &self,
        database_family: &str,
        role_id: u64,
        target: &RoleGrantTarget,
    ) -> Option<RoleObjectGrantMeta> {
        let probe = RoleObjectGrantMeta {
            database_family: database_family.to_owned(),
            role_id,
            target: target.clone(),
            privileges: BTreeSet::default(),
        };
        self.state
            .objects()
            .role_object_grants
            .read()
            .get(&probe.catalog_key())
            .cloned()
    }

    /// Whether the role or `PUBLIC` was granted `privilege` on `target`.
    #[must_use]
    pub fn role_holds(
        &self,
        database_family: &str,
        role_id: u64,
        target: &RoleGrantTarget,
        privilege: RoleObjectPrivilege,
    ) -> bool {
        [role_id, PUBLIC_ROLE_ID].into_iter().any(|role_id| {
            self.get_role_object_grant(database_family, role_id, target)
                .is_some_and(|grant| grant.grants(privilege))
        })
    }

    /// What a grant on the table, view or materialized view `relation` names.
    #[must_use]
    pub fn relation_grant_target(&self, relation: &str) -> Option<RoleGrantTarget> {
        if let Some(table) = self.get_collection(relation) {
            return (table.storage_id != 0).then_some(RoleGrantTarget::Table(table.storage_id));
        }
        if self.get_view(relation).is_none() && !self.is_sql_materialized_view(relation) {
            return None;
        }
        crate::object_identity::stored_relation_oid(self, relation)
            .map(|oid| RoleGrantTarget::View(u64::from(oid)))
    }

    #[must_use]
    pub fn list_role_object_grants(&self) -> Vec<RoleObjectGrantMeta> {
        let mut out = self
            .state
            .objects()
            .role_object_grants
            .read()
            .values()
            .cloned()
            .collect::<Vec<_>>();
        out.sort_by_key(RoleObjectGrantMeta::catalog_key);
        out
    }

    /// Removes a collection and every catalog entry keyed by it.
    ///
    /// # Errors
    ///
    /// Returns `CollectionNotFound` when no collection is stored under exactly
    /// `collection`; dependent entries under that key are still cleared.
    pub fn unregister_collection(&self, collection: &str) -> Result<(), CassieError> {
        self.state
            .objects()
            .rollups
            .write()
            .retain(|_, rollup| rollup.source_collection != collection);
        self.forget_collection(collection)
    }

    /// Forgets a maintained output that the caller makes anew. The rollups
    /// built on it stay and are stale.
    ///
    /// # Errors
    ///
    /// As [`Self::unregister_collection`].
    pub fn unregister_replaced(&self, collection: &str) -> Result<(), CassieError> {
        for rollup in self.state.objects().rollups.write().values_mut() {
            if rollup.source_collection == collection {
                rollup.state = RollupState::Stale;
            }
        }
        self.forget_collection(collection)
    }

    pub fn register_rollup(&self, metadata: RollupMeta) {
        self.state
            .objects()
            .rollups
            .write()
            .insert(metadata.name.to_ascii_lowercase(), metadata);
        self.bump_version();
    }

    pub fn unregister_rollup(&self, name: &str) {
        self.state
            .objects()
            .rollups
            .write()
            .remove(&name.to_ascii_lowercase());
        self.bump_version();
    }

    #[must_use]
    pub fn get_rollup(&self, name: &str) -> Option<RollupMeta> {
        let key = name.to_ascii_lowercase();
        let rollups = self.state.objects().rollups.read();
        rollups.get(&key).cloned().or_else(|| {
            rollups
                .values()
                .find(|rollup| name_matches(&rollup.name, name))
                .cloned()
        })
    }

    #[must_use]
    pub fn list_rollups(&self) -> Vec<RollupMeta> {
        let mut out = self
            .state
            .objects()
            .rollups
            .read()
            .values()
            .cloned()
            .collect::<Vec<_>>();
        out.sort_by_key(|rollup| rollup.name.to_ascii_lowercase());
        out
    }

    #[must_use]
    pub fn list_rollups_for_source(&self, source_collection: &str) -> Vec<RollupMeta> {
        let mut out = self
            .state
            .objects()
            .rollups
            .read()
            .values()
            .filter(|rollup| rollup.source_collection == source_collection)
            .cloned()
            .collect::<Vec<_>>();
        out.sort_by_key(|rollup| rollup.name.to_ascii_lowercase());
        out
    }

    pub fn register_retention_policy(&self, metadata: RetentionPolicyMeta) {
        self.state
            .objects()
            .retention_policies
            .write()
            .insert(metadata.name.to_ascii_lowercase(), metadata);
        self.bump_version();
    }

    pub fn unregister_retention_policy(&self, name: &str) {
        self.state
            .objects()
            .retention_policies
            .write()
            .remove(&name.to_ascii_lowercase());
        self.bump_version();
    }

    #[must_use]
    pub fn get_retention_policy(&self, name: &str) -> Option<RetentionPolicyMeta> {
        let key = name.to_ascii_lowercase();
        let policies = self.state.objects().retention_policies.read();
        policies.get(&key).cloned().or_else(|| {
            policies
                .values()
                .find(|policy| name_matches(&policy.name, name))
                .cloned()
        })
    }

    #[must_use]
    pub fn list_retention_policies(&self) -> Vec<RetentionPolicyMeta> {
        let mut out = self
            .state
            .objects()
            .retention_policies
            .read()
            .values()
            .cloned()
            .collect::<Vec<_>>();
        out.sort_by_key(|policy| policy.name.to_ascii_lowercase());
        out
    }
}

fn extension_catalog_key(database: &str, name: &str) -> String {
    format!(
        "{}\0{}",
        database.to_ascii_lowercase(),
        name.to_ascii_lowercase()
    )
}

impl Catalog {
    pub fn rename_materialized_view_metadata(&self, previous: &str, metadata: ProjectionMeta) {
        let mut projections = self.state.projections().write();
        projections.remove(previous);
        projections.insert(metadata.collection.clone(), metadata);
        self.bump_version();
    }
}
