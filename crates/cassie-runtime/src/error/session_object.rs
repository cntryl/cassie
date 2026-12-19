//! Prepared statement, cursor and session-reset failures.

/// A prepared statement, cursor or session-reset failure with its
/// PostgreSQL SQLSTATE.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct SessionObjectError {
    pub sqlstate: &'static str,
    pub message: String,
}

impl SessionObjectError {
    #[must_use]
    pub fn new(sqlstate: &'static str, message: String) -> Self {
        Self { sqlstate, message }
    }

    #[must_use]
    pub fn missing_prepared(name: &str) -> Self {
        Self::new(
            "26000",
            format!("prepared statement \"{name}\" does not exist"),
        )
    }

    #[doc(hidden)]
    #[must_use]
    pub fn duplicate_prepared(name: &str) -> Self {
        Self::new(
            "42P05",
            format!("prepared statement \"{name}\" already exists"),
        )
    }

    #[must_use]
    pub fn missing_cursor(name: &str) -> Self {
        Self::new("34000", format!("cursor \"{name}\" does not exist"))
    }

    #[must_use]
    pub fn duplicate_cursor(name: &str) -> Self {
        Self::new("42P03", format!("cursor \"{name}\" already exists"))
    }

    #[must_use]
    pub fn scan_forward_only() -> Self {
        Self::new("55000", "cursor can only scan forward".to_string())
    }

    #[must_use]
    pub fn wrong_parameter_count(name: &str) -> Self {
        Self::new(
            "42601",
            format!("wrong number of parameters for prepared statement \"{name}\""),
        )
    }
}
