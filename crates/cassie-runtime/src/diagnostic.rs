//! PostgreSQL diagnostics that carry `DETAIL` and `HINT` fields.

/// An error whose SQLSTATE, message, detail and hint are reported as given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticError {
    pub sql_state: &'static str,
    pub message: String,
    pub detail: Option<String>,
    pub hint: Option<String>,
    pub position: Option<usize>,
    /// The violated constraint and its table, by their stored names.
    pub constraint: Option<Box<ViolatedConstraint>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViolatedConstraint {
    pub table: String,
    pub name: String,
}

/// The text of a key in the detail of a constraint violation: `Key (a, b)=(1, x)`.
#[must_use]
pub fn key_text(columns: &str, values: &[&serde_json::Value]) -> String {
    let values = values
        .iter()
        .map(|value| match value {
            serde_json::Value::String(text) => text.clone(),
            serde_json::Value::Bool(value) => if *value { "t" } else { "f" }.to_owned(),
            value => value.to_string(),
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("Key ({columns})=({values})")
}

/// The key that `row` holds in `columns`, a list with `, ` between the names.
/// `None` when the row does not hold each of them.
#[must_use]
pub fn row_key_text(columns: &str, row: &serde_json::Value) -> Option<String> {
    let values = columns
        .split(", ")
        .map(|column| row.get(column))
        .collect::<Option<Vec<_>>>()?;
    Some(key_text(columns, &values))
}

impl DiagnosticError {
    #[must_use]
    pub fn new(sql_state: &'static str, message: impl Into<String>) -> Self {
        Self {
            sql_state,
            message: message.into(),
            detail: None,
            hint: None,
            position: None,
            constraint: None,
        }
    }

    #[must_use]
    pub fn with_constraint(mut self, table: impl Into<String>, name: impl Into<String>) -> Self {
        self.constraint = Some(Box::new(ViolatedConstraint {
            table: table.into(),
            name: name.into(),
        }));
        self
    }

    #[must_use]
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    #[must_use]
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    #[must_use]
    pub fn with_position(mut self, position: usize) -> Self {
        self.position = Some(position);
        self
    }
}

#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct CassieErrorDescriptor {
    pub http_status: u16,
    pub sql_state: &'static str,
    pub message: String,
    pub table: Option<String>,
    pub column: Option<String>,
    pub constraint: Option<String>,
}
