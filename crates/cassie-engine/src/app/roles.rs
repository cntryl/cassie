use super::auth::hash_password;
use super::{normalize_role_name, Cassie, CassieSession, NetworkRole, RoleMeta};
use crate::catalog::RoleGrantTarget;
use cassie_core::catalog::quoted_legacy_role_name;
use cassie_runtime::CassieError;
use cassie_runtime::CatalogObjectKind;
use cassie_runtime::DiagnosticError;
use std::collections::HashSet;

#[cfg(test)]
#[path = "roles/connect_concurrency_tests.rs"]
mod connect_concurrency_tests;
#[path = "roles/object_grants.rs"]
mod object_grants;

impl Cassie {
    /// Creates a database-scoped REST session after applying the authenticated role snapshot.
    ///
    /// # Errors
    ///
    /// Returns an error when the database does not exist or the role lacks access.
    #[doc(hidden)]
    pub fn network_database_session(
        &self,
        session: &CassieSession,
        role: Option<&NetworkRole>,
        database: &str,
    ) -> Result<CassieSession, CassieError> {
        self.ensure_database_exists(database)?;
        if let Some(authority) = session.external_role.as_ref() {
            self.check_external_role(authority, &session.user)?;
            if !authority.allows_database(database) || self.midge.get_database(database)?.is_none()
            {
                return Err(CassieError::InsufficientPrivilege);
            }
            let mut scoped = CassieSession::authenticated(
                session.user.clone(),
                Some(database.to_owned()),
                false,
            );
            scoped.external_role = Some(std::sync::Arc::clone(authority));
            return Ok(scoped);
        }
        if role.is_some_and(|role| !role.can_access_database(database)) {
            return Err(CassieError::InsufficientPrivilege);
        }
        Ok(CassieSession::authenticated(
            session.user.clone(),
            Some(database.to_string()),
            role.is_some_and(NetworkRole::is_admin),
        ))
    }

    #[must_use]
    pub fn create_session(&self, user: &str, database: Option<String>) -> CassieSession {
        let database = database.or_else(|| Some(self.default_database.clone()));
        let mut session = CassieSession::new(user.to_string(), database);
        session.attach_initial_schema_context(self);
        session
    }

    #[must_use]
    #[doc(hidden)]
    pub fn database_catalog_enforced(&self) -> bool {
        self.is_started() || !self.catalog.list_databases().is_empty()
    }

    #[doc(hidden)]
    pub fn ensure_database_exists(&self, database: &str) -> Result<(), CassieError> {
        if !self.database_catalog_enforced() || self.catalog.database_exists(database) {
            return Ok(());
        }

        if self.midge.get_database(database)?.is_some() {
            return Ok(());
        }

        Err(CassieError::CatalogObjectNotFound {
            kind: CatalogObjectKind::Database,
            name: database.to_string(),
        })
    }

    #[doc(hidden)]
    pub fn ensure_session_database_exists(
        &self,
        session: &CassieSession,
    ) -> Result<(), CassieError> {
        let database = session
            .current_database()
            .unwrap_or(self.default_database.as_str());
        self.ensure_database_exists(database)
    }

    #[doc(hidden)]
    pub fn ensure_session_database_access(
        &self,
        session: &CassieSession,
    ) -> Result<(), CassieError> {
        self.ensure_session_database_exists(session)?;
        session.attach_schema_context(self)?;
        self.ensure_session_connect_privilege(session)
    }

    /// Checks live database authorization without attaching a session schema context.
    pub(super) fn ensure_session_connect_privilege(
        &self,
        session: &CassieSession,
    ) -> Result<(), CassieError> {
        if !session.is_network_authenticated() {
            return Ok(());
        }
        let database = session
            .current_database()
            .unwrap_or(self.default_database.as_str());
        let role = self.current_network_role(session)?;
        if session
            .external_database_access(database)
            .unwrap_or_else(|| role.is_some_and(|role| role.can_access_database(database)))
        {
            Ok(())
        } else {
            Err(CassieError::InsufficientPrivilege)
        }
    }

    pub(super) fn current_network_role(
        &self,
        session: &CassieSession,
    ) -> Result<Option<RoleMeta>, CassieError> {
        if let Some(authority) = session.external_role.as_deref() {
            return self.check_external_role(authority, &session.user).map(Some);
        }
        if let Some(authority) = session.aws_iam_authority.as_deref() {
            return self
                .check_aws_iam_authority(authority, &session.user)
                .map(Some);
        }
        Ok(self.lookup_role(&session.user)?.or_else(|| {
            (normalize_role_name(&session.user) == normalize_role_name(&self.auth_user))
                .then(|| RoleMeta::bootstrap_admin(&self.auth_user, None))
        }))
    }

    pub(crate) fn lookup_role(&self, name: &str) -> Result<Option<RoleMeta>, CassieError> {
        let normalized = normalize_role_name(name);
        if normalized.is_empty() {
            return Ok(None);
        }

        if let Some(role) = self.catalog.get_role(&normalized) {
            return Ok(Some(role));
        }

        self.midge
            .get_role(&normalized)
            .map_err(|error| CassieError::Storage(format!("load role '{normalized}': {error}")))
    }

    /// The role that a name in SQL stands for: the role of exactly that name,
    /// or one that an older version stored under the quoted form of it.
    pub(crate) fn find_role(&self, name: &str) -> Result<Option<RoleMeta>, CassieError> {
        if let Some(role) = self.lookup_role(name)? {
            return Ok(Some(role));
        }
        self.lookup_role(&quoted_legacy_role_name(&normalize_role_name(name)))
    }

    /// The role that a client names when it logs in. A client may type
    /// capitals for a name in lower case, as before; an exact name wins.
    pub(super) fn find_login_role(&self, name: &str) -> Result<Option<RoleMeta>, CassieError> {
        if let Some(role) = self.lookup_role(name)? {
            return Ok(Some(role));
        }
        self.find_role(&name.to_ascii_lowercase())
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn authenticate_role(
        &self,
        user: &str,
        password: Option<&str>,
        database: Option<String>,
    ) -> Result<CassieSession, CassieError> {
        self.authenticate_principal(user, password, database)
            .map(|principal| principal.session)
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn create_role(
        &self,
        name: &str,
        login: bool,
        password: Option<String>,
        if_not_exists: bool,
    ) -> Result<(), CassieError> {
        self.create_role_in_database(name, login, password, if_not_exists, &self.default_database)
    }

    /// Creates a role that may connect to `database`, the database of the
    /// session issuing `CREATE ROLE`.
    ///
    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub(crate) fn create_role_in_database(
        &self,
        name: &str,
        login: bool,
        password: Option<String>,
        if_not_exists: bool,
        database: &str,
    ) -> Result<(), CassieError> {
        let Some(normalized) = self.admit_new_role(name, if_not_exists)? else {
            return Ok(());
        };

        let password_hash = match (login, password) {
            (true, Some(password)) if password.is_empty() => {
                return Err(CassieError::Planner(
                    "login roles require a password".into(),
                ));
            }
            (true, Some(password)) => Some(hash_password(&password)?),
            (true, None) => {
                return Err(CassieError::Planner(
                    "login roles require a password".into(),
                ));
            }
            (false, Some(_)) => {
                return Err(CassieError::Unsupported(
                    "PASSWORD is only supported for login roles".into(),
                ));
            }
            (false, None) => None,
        };

        self.store_new_role(
            RoleMeta::new(normalized, login, false, password_hash),
            database,
            if_not_exists,
        )
    }

    pub(super) fn admit_new_role(
        &self,
        name: &str,
        if_not_exists: bool,
    ) -> Result<Option<String>, CassieError> {
        let normalized = normalize_role_name(name);
        if normalized.is_empty() {
            return Err(CassieError::Planner("CREATE ROLE requires a name".into()));
        }
        if self.is_workload_pgwire_selector(&normalized) {
            return Err(CassieError::Planner(
                "the pgwire workload startup selector is reserved".into(),
            ));
        }
        if self.find_role(&normalized)?.is_some() {
            if if_not_exists {
                return Ok(None);
            }
            return Err(CassieError::Planner(format!(
                "role '{normalized}' already exists"
            )));
        }
        Ok(Some(normalized))
    }

    pub(super) fn store_new_role(
        &self,
        mut role: RoleMeta,
        database: &str,
        if_not_exists: bool,
    ) -> Result<(), CassieError> {
        let created = self.midge.with_role_publication(|| {
            if self.midge.get_role(&role.name)?.is_some() {
                if if_not_exists {
                    return Ok(false);
                }
                return Err(CassieError::Planner(format!(
                    "role '{}' already exists",
                    role.name
                )));
            }
            role.grant_database(database);
            role.object_id = self.midge.allocate_object_id()?;
            self.midge.put_role(&role).map_err(|error| {
                CassieError::Storage(format!("persist role '{}': {error}", role.name))
            })?;
            self.catalog.register_role(role);
            Ok(true)
        })??;
        if created {
            self.bump_schema_epoch_and_invalidate_query_cache()?;
        }
        Ok(())
    }

    fn with_current_role(
        &self,
        observed: &RoleMeta,
        operation: impl FnOnce(RoleMeta) -> Result<(), CassieError>,
    ) -> Result<(), CassieError> {
        self.midge.with_role_publication(|| {
            // Other commands may have updated the same role while we waited.
            // A same-name replacement does not inherit an outstanding change.
            let name = &observed.name;
            let current = self
                .midge
                .get_role(name)
                .map_err(|error| CassieError::Storage(format!("load role '{name}': {error}")))?
                .filter(|current| current.object_id == observed.object_id)
                .ok_or_else(|| CassieError::CatalogObjectNotFound {
                    kind: CatalogObjectKind::Role,
                    name: name.clone(),
                })?;
            operation(current)
        })?
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn alter_role(
        &self,
        name: &str,
        login: Option<bool>,
        password: Option<String>,
    ) -> Result<(), CassieError> {
        let normalized = normalize_role_name(name);
        let Some(observed) = self.find_role(&normalized)? else {
            return Err(CassieError::CatalogObjectNotFound {
                kind: CatalogObjectKind::Role,
                name: normalized,
            });
        };

        #[cfg(test)]
        connect_concurrency_tests::pause_after_role_lookup();

        if observed.is_admin {
            if let Some(false) = login {
                return Err(CassieError::Unsupported(
                    "cannot disable the bootstrap admin role".into(),
                ));
            }
        }

        if observed.aws_iam_login && password.is_some() {
            return Err(CassieError::Unsupported(
                "AWS IAM external roles cannot have a password".into(),
            ));
        }

        if password.as_deref().is_some_and(str::is_empty) {
            return Err(CassieError::Planner(
                "login roles require a password".into(),
            ));
        }

        let password_hash = password
            .map(|password| hash_password(&password))
            .transpose()?;
        self.with_current_role(&observed, |mut role| {
            if let Some(login) = login {
                role.can_login = login;
            }
            if let Some(password_hash) = password_hash {
                role.password_hash = Some(password_hash);
            }
            if role.can_login && !role.aws_iam_login && role.password_hash.is_none() {
                return Err(CassieError::Planner(
                    "login roles require a password".into(),
                ));
            }
            self.midge
                .put_role(&role)
                .map_err(|error| CassieError::Storage(format!("persist role '{name}': {error}")))?;
            self.catalog.register_role(role);
            Ok(())
        })?;
        self.bump_schema_epoch_and_invalidate_query_cache()?;
        Ok(())
    }

    /// Grant a non-admin role read and connection access to one database.
    ///
    /// # Errors
    ///
    /// Returns an error when the actor is not an administrator or persistence fails.
    pub fn grant_role_database_access(
        &self,
        actor: &CassieSession,
        role_name: &str,
        database: &str,
    ) -> Result<(), CassieError> {
        self.update_role_database_access(actor, role_name, database, true)
    }

    /// Revoke a non-admin role's read and connection access to one database.
    ///
    /// # Errors
    ///
    /// Returns an error when the actor is not an administrator or persistence fails.
    pub fn revoke_role_database_access(
        &self,
        actor: &CassieSession,
        role_name: &str,
        database: &str,
    ) -> Result<(), CassieError> {
        self.update_role_database_access(actor, role_name, database, false)
    }

    pub(crate) fn cleanup_role_object_grants_for_target(
        &self,
        database_family: &str,
        target: &RoleGrantTarget,
    ) -> Result<(), CassieError> {
        self.cleanup_role_object_grants_for_targets(database_family, std::slice::from_ref(target))
    }

    pub(crate) fn cleanup_role_object_grants_for_targets(
        &self,
        database_family: &str,
        targets: &[RoleGrantTarget],
    ) -> Result<(), CassieError> {
        let removed = self
            .midge
            .delete_role_object_grants_for_targets(database_family, targets)
            .map_err(|error| {
                CassieError::Storage(format!("remove dropped-object privileges: {error}"))
            })?;
        if removed.is_empty() {
            return Ok(());
        }
        for grant in removed {
            self.catalog.unregister_role_object_grant(&grant);
        }
        self.bump_schema_epoch_and_invalidate_query_cache()
    }

    pub(crate) fn role_grant_targets_removed_by_transaction(
        &self,
        committed_catalog: &crate::catalog::Catalog,
        database_family: Option<&str>,
    ) -> Vec<(String, Vec<RoleGrantTarget>)> {
        let retained = committed_catalog
            .list_role_object_grants()
            .into_iter()
            .map(|grant| grant.catalog_key())
            .collect::<HashSet<_>>();
        let mut removed: Vec<(String, Vec<RoleGrantTarget>)> = Vec::new();
        for grant in self.publication_catalog.list_role_object_grants() {
            if database_family.is_some_and(|owner| grant.database_family != owner)
                || retained.contains(&grant.catalog_key())
            {
                continue;
            }
            if let Some((_, targets)) = removed
                .iter_mut()
                .find(|(family, _)| family == &grant.database_family)
            {
                if !targets.contains(&grant.target) {
                    targets.push(grant.target);
                }
            } else {
                removed.push((grant.database_family, vec![grant.target]));
            }
        }
        removed
    }

    fn update_role_database_access(
        &self,
        actor: &CassieSession,
        role_name: &str,
        database: &str,
        grant: bool,
    ) -> Result<(), CassieError> {
        if !self
            .lookup_role(&actor.user)?
            .is_some_and(|role| role.is_admin)
        {
            return Err(CassieError::InsufficientPrivilege);
        }
        self.ensure_database_exists(database)?;
        let normalized = normalize_role_name(role_name);
        let Some(observed) = self.find_role(&normalized)? else {
            return Err(CassieError::CatalogObjectNotFound {
                kind: CatalogObjectKind::Role,
                name: normalized,
            });
        };
        #[cfg(test)]
        connect_concurrency_tests::pause_after_role_lookup();
        self.with_current_role(&observed, |mut role| {
            self.ensure_database_exists(database)?;
            if role.is_admin {
                return Err(CassieError::Unsupported(
                    "bootstrap administrators always have access to every database".to_string(),
                ));
            }
            if grant {
                role.grant_database(database);
            } else {
                role.revoke_database(database);
            }
            self.midge.put_role(&role).map_err(|error| {
                CassieError::Storage(format!("persist role database access: {error}"))
            })?;
            self.catalog.register_role(role);
            Ok(())
        })?;
        self.bump_schema_epoch_and_invalidate_query_cache()
    }

    /// # Errors
    ///
    /// Returns an error when validation, storage, or execution fails.
    pub fn drop_role(&self, name: &str, if_exists: bool) -> Result<(), CassieError> {
        let normalized = normalize_role_name(name);
        let Some(observed) = self.find_role(&normalized)? else {
            if if_exists {
                return Ok(());
            }
            return Err(CassieError::CatalogObjectNotFound {
                kind: CatalogObjectKind::Role,
                name: normalized,
            });
        };
        let object_grants = self
            .midge
            .list_role_object_grants()
            .map_err(CassieError::from)?;
        if object_grants
            .iter()
            .any(|grant| grant.role_id == observed.object_id)
        {
            return Err(CassieError::from(
                DiagnosticError::new(
                    "2BP01",
                    format!(
                        "role \"{}\" cannot be dropped because some objects depend on it",
                        observed.name
                    ),
                )
                .with_detail("Drop the dependent objects or revoke the role's privileges first."),
            ));
        }
        let owner_oid =
            crate::catalog::object_identity::catalog_role_oid(&observed).unwrap_or_default();
        let owns_objects = owner_oid != 0
            && (self
                .catalog
                .list_composite_types()
                .iter()
                .any(|object| object.owner_oid == owner_oid)
                || self
                    .catalog
                    .list_enum_types()
                    .iter()
                    .any(|object| object.owner_oid == owner_oid)
                || self
                    .catalog
                    .list_domain_types()
                    .iter()
                    .any(|object| object.owner_oid == owner_oid)
                || self
                    .catalog
                    .list_functions()
                    .iter()
                    .any(|object| object.owner_oid == owner_oid)
                || self
                    .catalog
                    .list_procedures()
                    .iter()
                    .any(|object| object.owner_oid == owner_oid)
                || self
                    .catalog
                    .list_extensions()
                    .iter()
                    .any(|object| object.owner_oid == owner_oid));
        if owns_objects {
            return Err(CassieError::from(
                DiagnosticError::new(
                    "2BP01",
                    format!(
                        "role \"{}\" cannot be dropped because some objects depend on it",
                        observed.name
                    ),
                )
                .with_detail("Reassign or drop the objects owned by the role first."),
            ));
        }

        let removed = self.with_current_role(&observed, |role| {
            if role.is_admin {
                return Err(CassieError::Unsupported(
                    "cannot drop the bootstrap admin role".into(),
                ));
            }
            self.midge
                .delete_role(&role.name)
                .map_err(|error| CassieError::Storage(format!("delete role '{name}': {error}")))?;
            self.catalog
                .unregister_role_object_grants_for_role(role.object_id);
            self.catalog.unregister_role(&role.name);
            Ok(())
        });
        if if_exists
            && matches!(
                &removed,
                Err(CassieError::CatalogObjectNotFound {
                    kind: CatalogObjectKind::Role,
                    ..
                })
            )
        {
            return Ok(());
        }
        removed?;
        self.bump_schema_epoch_and_invalidate_query_cache()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{RoleGrantTarget, RoleObjectGrantMeta, RoleObjectPrivilege};
    use std::collections::BTreeSet;

    fn cassie() -> Cassie {
        Cassie::new_in_memory_with_config(crate::config::CassieRuntimeConfig::default())
            .expect("in-memory Cassie")
    }

    fn cassie_with_password(password: &str) -> Cassie {
        let config = crate::config::CassieRuntimeConfig {
            password: password.to_string(),
            ..crate::config::CassieRuntimeConfig::default()
        };
        let cassie = Cassie::new_in_memory_with_config(config).expect("in-memory Cassie");
        cassie.startup().expect("Cassie startup");
        cassie
    }

    #[test]
    fn should_reject_empty_password_given_login_role_creation() {
        // Arrange
        let cassie = cassie();

        // Act
        let result = cassie.create_role_in_database(
            "empty_password",
            true,
            Some(String::new()),
            false,
            "postgres",
        );

        // Assert
        assert!(matches!(result, Err(CassieError::Planner(_))));
    }

    #[test]
    fn should_preserve_existing_password_given_empty_role_password_change() {
        // Arrange
        let cassie = cassie();
        let password = uuid::Uuid::new_v4().to_string();
        cassie
            .create_role_in_database("reader", true, Some(password.clone()), false, "postgres")
            .expect("create reader role");

        // Act
        let result = cassie.alter_role("reader", None, Some(String::new()));
        let authentication = cassie.authenticate_principal("reader", Some(&password), None);

        // Assert
        assert!(matches!(result, Err(CassieError::Planner(_))));
        assert!(authentication.is_ok());
    }

    #[test]
    fn should_preserve_bootstrap_password_given_empty_password_change() {
        // Arrange
        let password = uuid::Uuid::new_v4().to_string();
        let cassie = cassie_with_password(&password);

        // Act
        let result = cassie.alter_role("root", None, Some(String::new()));
        let authentication = cassie.authenticate_role("root", Some(&password), None);

        // Assert
        assert!(matches!(result, Err(CassieError::Planner(_))));
        assert!(authentication.is_ok());
    }

    #[test]
    fn should_refuse_drop_role_with_object_privileges_and_start_recreated_role_clean() {
        // Arrange
        let cassie = cassie();
        cassie.startup().expect("Cassie startup");
        cassie
            .create_role_in_database("rr", false, None, false, "postgres")
            .expect("create role");
        let role = cassie
            .find_role("rr")
            .expect("find role")
            .expect("stored role");
        let grant = RoleObjectGrantMeta {
            database_family: cassie
                .catalog
                .get_database("postgres")
                .expect("postgres database")
                .physical_family,
            role_id: role.object_id,
            target: RoleGrantTarget::Table(41),
            privileges: BTreeSet::from([RoleObjectPrivilege::Select]),
        };
        cassie
            .midge
            .update_role_object_grant(&grant, &[RoleObjectPrivilege::Select], true)
            .expect("grant table");

        // Act
        let refused = cassie.drop_role("rr", false);
        cassie
            .midge
            .update_role_object_grant(&grant, &[RoleObjectPrivilege::Select], false)
            .expect("revoke table");
        cassie.drop_role("rr", false).expect("drop role");
        cassie
            .create_role_in_database("rr", false, None, false, "postgres")
            .expect("recreate role");
        let replacement = cassie
            .find_role("rr")
            .expect("find replacement")
            .expect("replacement role");
        let leftover = cassie
            .midge
            .list_role_object_grants()
            .expect("list grants")
            .into_iter()
            .filter(|grant| grant.role_id == replacement.object_id)
            .count();

        // Assert
        assert_eq!(refused.expect_err("dependent role").sql_state(), "2BP01");
        assert_eq!(leftover, 0);
    }
}
