//! Shared statement slot for session-specific temporal settings.
use cassie_core::types::extended::temporal::TemporalSession;
use std::sync::Arc;

/// Holds temporal settings for the exact session installed on a statement.
#[derive(Debug)]
pub struct TemporalSlot {
    session: Option<Arc<TemporalSession>>,
    is_posix: bool,
    builtin_array_element_oid: fn(u32) -> Option<u32>,
}

impl Default for TemporalSlot {
    fn default() -> Self {
        Self {
            session: None,
            is_posix: false,
            builtin_array_element_oid: |_| None,
        }
    }
}

impl TemporalSlot {
    #[must_use]
    pub fn with_builtin_array_element_oid(
        builtin_array_element_oid: fn(u32) -> Option<u32>,
    ) -> Self {
        Self {
            builtin_array_element_oid,
            ..Self::default()
        }
    }

    /// Installs a temporal session and records whether it uses POSIX rules.
    pub fn install(&mut self, session: Arc<TemporalSession>, is_posix: bool) {
        self.session = Some(session);
        self.is_posix = is_posix;
    }

    /// Resolves the scalar element OID for a built-in array OID.
    #[must_use]
    pub fn builtin_array_element_oid(&self, array_oid: u32) -> Option<u32> {
        (self.builtin_array_element_oid)(array_oid)
    }

    /// Returns the session installed for this statement, when present.
    #[must_use]
    pub fn session(&self) -> Option<Arc<TemporalSession>> {
        self.session.clone()
    }

    /// Reports POSIX rules only for the same session instance that was installed.
    #[must_use]
    pub fn is_posix_for(&self, session: &TemporalSession) -> bool {
        self.is_posix
            && self
                .session
                .as_deref()
                .is_some_and(|current| std::ptr::eq(current, session))
    }
}
