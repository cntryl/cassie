//! What the rows of a table hold in a column that is being added.

use std::collections::BTreeMap;

/// The values that a new column's default gives the rows of its table.
#[derive(Debug, Clone)]
pub enum AddedColumnValues {
    /// One value for every row, or SQL NULL.
    Same(Option<serde_json::Value>),
    /// The value of each row by its row id.
    ByRow(BTreeMap<String, serde_json::Value>),
}

impl AddedColumnValues {
    /// The value of the row `id`, or `None` for SQL NULL.
    #[must_use]
    pub fn of_row(&self, id: &str) -> Option<&serde_json::Value> {
        match self {
            Self::Same(value) => value.as_ref(),
            Self::ByRow(values) => values.get(id),
        }
        .filter(|value| !value.is_null())
    }

    /// Whether every row holds SQL NULL.
    #[must_use]
    pub fn are_null(&self) -> bool {
        match self {
            Self::Same(value) => value.as_ref().is_none_or(serde_json::Value::is_null),
            Self::ByRow(values) => values.is_empty(),
        }
    }

    /// The default that a recorded backfill repeats after an interruption.
    pub(super) fn recorded_default(&self) -> Option<serde_json::Value> {
        match self {
            Self::Same(value) => value.clone(),
            Self::ByRow(_) => None,
        }
    }
}
