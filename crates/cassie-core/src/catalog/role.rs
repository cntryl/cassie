//! Portable persisted role and grant declarations.

use crate::catalog::declarations::RoleObjectPrivilege;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoleMeta {
    pub name: String,
    pub can_login: bool,
    #[serde(default)]
    pub aws_iam_login: bool,
    pub is_admin: bool,
    pub password_hash: Option<String>,
    #[serde(default)]
    pub database_grants: Option<BTreeSet<String>>,
    /// The members of `database_grants` that a `GRANT` statement gave. A role
    /// gets the database of its creation without one.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub explicit_database_grants: BTreeSet<String>,
    /// Stable identity allocated at creation; zero for the bootstrap admin.
    #[serde(default)]
    pub object_id: u64,
}

/// The `role_id` of a grant to `PUBLIC`, which every role holds.
pub const PUBLIC_ROLE_ID: u64 = u64::MAX;

/// Stable target identity for the finite schema, table and view grant profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "object_id", rename_all = "snake_case")]
pub enum RoleGrantTarget {
    Schema(u64),
    Table(u64),
    /// A view or materialized view, by the OID that it keeps across renames.
    View(u64),
}

/// One role's direct privileges on one stable schema or table identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleObjectGrantMeta {
    pub database_family: String,
    pub role_id: u64,
    pub target: RoleGrantTarget,
    pub privileges: BTreeSet<RoleObjectPrivilege>,
}

impl RoleObjectGrantMeta {
    #[must_use]
    pub fn catalog_key(&self) -> String {
        let (kind, object_id) = match &self.target {
            RoleGrantTarget::Schema(object_id) => ("schema", object_id),
            RoleGrantTarget::Table(object_id) => ("table", object_id),
            RoleGrantTarget::View(oid) => ("view", oid),
        };
        format!(
            "{}\0{}\0{kind}\0{object_id}",
            self.database_family, self.role_id
        )
    }

    #[must_use]
    pub fn grants(&self, privilege: RoleObjectPrivilege) -> bool {
        self.privileges.contains(&privilege)
    }
}

impl RoleMeta {
    pub fn new(
        name: impl AsRef<str>,
        can_login: bool,
        is_admin: bool,
        password_hash: Option<String>,
    ) -> Self {
        Self {
            name: normalize_role_name(name),
            can_login,
            aws_iam_login: false,
            is_admin,
            password_hash,
            database_grants: Some(BTreeSet::new()),
            explicit_database_grants: BTreeSet::new(),
            object_id: 0,
        }
    }

    pub fn bootstrap_admin(name: impl AsRef<str>, password_hash: Option<String>) -> Self {
        Self::new(name, true, true, password_hash)
    }

    pub fn login(name: impl AsRef<str>, password_hash: String) -> Self {
        Self::new(name, true, false, Some(password_hash))
    }

    #[must_use]
    pub fn can_access_database(&self, database: &str) -> bool {
        self.is_admin
            || self.database_grants.as_ref().is_some_and(|grants| {
                grants
                    .iter()
                    .any(|grant| grant.eq_ignore_ascii_case(database))
            })
    }

    pub fn grant_database(&mut self, database: impl AsRef<str>) {
        self.database_grants
            .get_or_insert_with(BTreeSet::new)
            .insert(database.as_ref().trim().to_ascii_lowercase());
    }

    /// The effect of a `GRANT CONNECT` statement.
    pub fn grant_database_explicitly(&mut self, database: &str) {
        self.grant_database(database);
        self.explicit_database_grants
            .insert(database.trim().to_ascii_lowercase());
    }

    pub fn revoke_database(&mut self, database: &str) {
        self.explicit_database_grants
            .retain(|grant| !grant.eq_ignore_ascii_case(database));
        if let Some(grants) = &mut self.database_grants {
            grants.retain(|grant| !grant.eq_ignore_ascii_case(database));
        }
    }
}

/// The stored spelling of a role name. Names are compared exactly, with the
/// spaces that quotes keep; SQL folds an unquoted name to lower case before it
/// gets here.
pub fn normalize_role_name(name: impl AsRef<str>) -> String {
    name.as_ref().to_owned()
}

/// The spelling under which an older version stored a name that was written
/// with quotes: the quotes kept and the letters in lower case.
#[must_use]
pub fn quoted_legacy_role_name(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\"")).to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::{normalize_role_name, RoleGrantTarget, RoleMeta};

    /// Refs #2391.
    #[test]
    fn should_keep_explicit_database_grants_apart_from_the_one_of_creation() {
        // Arrange
        let stored = serde_json::json!({
            "name": "r", "can_login": true, "is_admin": false,
            "password_hash": null, "database_grants": ["postgres"]
        });
        let mut role: RoleMeta = serde_json::from_value(stored).expect("read an older record");
        let before = role.explicit_database_grants.len();

        // Act
        role.grant_database_explicitly("Postgres");
        let granted = role.explicit_database_grants.len();
        role.revoke_database("postgres");

        // Assert
        assert_eq!((before, granted), (0, 1));
        assert!(role.explicit_database_grants.is_empty());
        assert!(!role.can_access_database("postgres"));
    }

    #[test]
    fn should_preserve_normalized_role_grant_encoding() {
        // Arrange
        let role = RoleMeta::new(" Analyst ", true, false, None);

        // Act
        let encoded = serde_json::to_value(&role).expect("serialize role metadata");
        let target = serde_json::to_value(RoleGrantTarget::Table(42))
            .expect("serialize stable grant target");

        // Assert
        assert_eq!(role.name, " Analyst ");
        assert_eq!(encoded["database_grants"], serde_json::json!([]));
        assert!(encoded.get("explicit_database_grants").is_none());
        assert_eq!(
            target,
            serde_json::json!({"kind": "table", "object_id": 42})
        );
        assert_eq!(normalize_role_name("ROOT"), "ROOT");
    }
}
