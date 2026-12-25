//! `GRANT` and `REVOKE` on schemas and tables. Every object that a statement
//! names is resolved before the first grant changes, and all change in one
//! transaction.

use crate::app::{Cassie, CassieSession};
use crate::catalog::{
    normalize_role_name, RoleGrantTarget, RoleObjectGrantMeta, RoleObjectPrivilege,
};
use crate::sql::ast::ObjectPrivilegeTarget;
use cassie_runtime::CassieError;
use cassie_runtime::CatalogObjectKind;
use std::collections::BTreeSet;

impl Cassie {
    /// Grants or revokes the selected direct schema/table privileges.
    ///
    /// # Errors
    ///
    /// Returns an error when the actor is not an administrator, a role or
    /// target does not exist, or the grants cannot be committed.
    pub(crate) fn update_role_object_access(
        &self,
        actor: &CassieSession,
        role_name: &str,
        target: &ObjectPrivilegeTarget,
        privileges: &[RoleObjectPrivilege],
        enabled: bool,
    ) -> Result<(), CassieError> {
        if actor.is_transaction_active() {
            return Err(CassieError::Transaction {
                kind: cassie_runtime::error::TransactionErrorKind::ActiveTransaction,
                message: "GRANT and REVOKE object privileges are not supported inside an explicit transaction".to_owned(),
            });
        }
        if !self
            .lookup_role(&actor.user)?
            .is_some_and(|role| role.is_admin)
        {
            return Err(CassieError::InsufficientPrivilege);
        }
        let normalized = normalize_role_name(role_name);
        let Some(role) = self.find_role(&normalized)? else {
            return Err(CassieError::CatalogObjectNotFound {
                kind: CatalogObjectKind::Role,
                name: normalized,
            });
        };
        if role.is_admin {
            return Err(CassieError::Unsupported(
                "bootstrap administrators always have all object privileges".to_owned(),
            ));
        }
        let database = actor
            .current_database()
            .unwrap_or(self.default_database.as_str());
        self.ensure_database_exists(database)?;
        let database_meta = self.catalog.get_database(database).ok_or_else(|| {
            CassieError::CatalogObjectNotFound {
                kind: CatalogObjectKind::Database,
                name: database.to_owned(),
            }
        })?;
        if privileges.is_empty() {
            return Err(CassieError::Planner(
                "object privilege statement requires at least one privilege".to_owned(),
            ));
        }
        let grants = self
            .grant_targets(actor, database, target)?
            .into_iter()
            .map(|target| RoleObjectGrantMeta {
                database_family: database_meta.physical_family.clone(),
                role_id: role.object_id,
                target,
                privileges: BTreeSet::default(),
            })
            .collect::<Vec<_>>();
        self.with_current_role(&role, |_| {
            let updated = self
                .midge
                .update_role_object_grants(&grants, privileges, enabled)
                .map_err(|error| {
                    CassieError::Storage(format!("update role object privileges: {error}"))
                })?;
            for (grant, updated) in grants.iter().zip(updated) {
                if let Some(updated) = updated {
                    self.catalog.register_role_object_grant(updated);
                } else {
                    self.catalog.unregister_role_object_grant(grant);
                }
            }
            Ok(())
        })?;
        self.bump_schema_epoch_and_invalidate_query_cache()
    }

    /// The stable identity of every object that `target` names, each once.
    fn grant_targets(
        &self,
        actor: &CassieSession,
        database: &str,
        target: &ObjectPrivilegeTarget,
    ) -> Result<Vec<RoleGrantTarget>, CassieError> {
        let mut targets = Vec::new();
        match target {
            ObjectPrivilegeTarget::Schema(name) => {
                let (_, object_id) = self.grant_schema(database, name)?;
                targets.push(RoleGrantTarget::Schema(object_id));
            }
            ObjectPrivilegeTarget::Tables(names) => {
                let context = self.binding_context_for_session(Some(actor));
                for name in names {
                    let target = self.grant_table(name, &context)?;
                    if !targets.contains(&target) {
                        targets.push(target);
                    }
                }
            }
            ObjectPrivilegeTarget::TablesInSchema(names) => {
                let schemas = names
                    .iter()
                    .map(|name| self.grant_schema(database, name).map(|(schema, _)| schema))
                    .collect::<Result<BTreeSet<_>, _>>()?;
                for table in self.catalog.list_collections_canonical() {
                    let schema = crate::catalog::relation_schema_name(&table.name);
                    let granted = table.storage_id != 0
                        && crate::catalog::relation_belongs_to_database(&table.name, database)
                        && schemas
                            .contains(&crate::catalog::canonical_schema_name(database, &schema));
                    if granted {
                        targets.push(RoleGrantTarget::Table(table.storage_id));
                    }
                }
            }
        }
        Ok(targets)
    }

    /// The canonical name and identity of a schema that can be granted on.
    fn grant_schema(&self, database: &str, name: &str) -> Result<(String, u64), CassieError> {
        if crate::catalog::is_system_schema(name) {
            return Err(CassieError::InsufficientPrivilege);
        }
        let canonical = crate::catalog::canonical_schema_name(database, name);
        let Some(schema) = self.catalog.get_namespace(&canonical) else {
            return Err(CassieError::CatalogObjectNotFound {
                kind: CatalogObjectKind::Schema,
                name: name.to_owned(),
            });
        };
        Ok((canonical, schema.object_id))
    }

    fn grant_table(
        &self,
        name: &str,
        context: &cassie_binder::BindingContext,
    ) -> Result<RoleGrantTarget, CassieError> {
        let resolved = crate::sql::binder::resolve_relation_name(name, &self.catalog, context)?;
        let Some(table) = self.catalog.get_collection(&resolved) else {
            return Err(CassieError::CatalogObjectNotFound {
                kind: CatalogObjectKind::Relation,
                name: name.to_owned(),
            });
        };
        if table.storage_id == 0 {
            return Err(CassieError::Unsupported(
                "object privileges require a persisted table identity".to_owned(),
            ));
        }
        Ok(RoleGrantTarget::Table(table.storage_id))
    }
}
