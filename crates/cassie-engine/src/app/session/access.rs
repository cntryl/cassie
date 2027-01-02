//! How a session was admitted, and the stored role that it stays with.

use super::CassieSession;
use crate::catalog::RoleMeta;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SessionAccess {
    TrustedEmbedded,
    AuthenticatedAdmin,
    AuthenticatedReadOnly,
}

impl CassieSession {
    /// Binds the session to the role that logged in. A later role of the same
    /// name is another principal. The administrator cannot be dropped.
    pub(crate) fn bound_to_role(mut self, role: &RoleMeta) -> Self {
        self.login_role_id = (!role.is_admin).then_some(role.object_id);
        self
    }

    /// Carries the login of `other` over to this session of the same user.
    pub(crate) fn with_login_of(mut self, other: &Self) -> Self {
        self.login_role_id = other.login_role_id;
        self
    }

    /// Whether `role`, found by name, is the one that logged in.
    pub(crate) fn is_login_role(&self, role: &RoleMeta) -> bool {
        self.login_role_id.is_none_or(|id| id == role.object_id)
    }
}
