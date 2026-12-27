//! What a foreign key declares beyond one column that is checked at once.

use serde::{Deserialize, Serialize};

/// A column of a foreign key after its first, with the column it refers to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForeignKeyColumn {
    pub field: String,
    /// `None` until the binder has named a column of the primary key.
    #[serde(default)]
    pub references_field: Option<String>,
}

/// When a foreign key is checked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForeignKeyTiming {
    /// `NOT DEFERRABLE`: at the end of each statement.
    #[default]
    NotDeferrable,
    /// `DEFERRABLE INITIALLY IMMEDIATE`: `SET CONSTRAINTS` can defer it.
    Deferrable,
    /// `DEFERRABLE INITIALLY DEFERRED`: when the transaction commits.
    InitiallyDeferred,
}

/// The parts of a foreign key that most keys do not have.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForeignKeyTerms {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub further_columns: Vec<ForeignKeyColumn>,
    #[serde(default)]
    pub timing: ForeignKeyTiming,
    /// `NOT VALID`: rows from before the key may lack their parent.
    #[serde(default)]
    pub not_valid: bool,
}

impl ForeignKeyTerms {
    /// `None` for a key over one column that is checked at once.
    #[must_use]
    pub fn declared(self) -> Option<Self> {
        (self != Self::default()).then_some(self)
    }
}
