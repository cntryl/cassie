//! Runtime-only outcomes attached to the syntax AST by the engine.

use std::sync::{Arc, Mutex};

use cassie_core::types::Value;
use cassie_runtime::controls::QueryMemoryReservation;

/// The rows an executed subquery produced, or its deferred execution error.
#[derive(Debug, Clone)]
pub enum SubqueryOutcome {
    Rows(Arc<SubqueryRows>),
    Failed(Arc<Mutex<Option<cassie_runtime::CassieError>>>),
}

/// Wraps a failure so it is raised only if the expression is evaluated.
impl SubqueryOutcome {
    #[must_use]
    pub fn failed(error: cassie_runtime::CassieError) -> Self {
        Self::Failed(Arc::new(Mutex::new(Some(error))))
    }
}

/// Query rows retained under the query's admitted memory reservation.
#[derive(Debug)]
pub struct SubqueryRows {
    pub rows: Vec<Vec<Value>>,
    /// Finds a row by its values, for the comparisons that ask for one.
    pub index: Option<crate::membership::MembershipIndex>,
    pub memory: Option<QueryMemoryReservation>,
}

impl SubqueryExprWidthError for cassie_sql::ast::SubqueryExpr<SubqueryOutcome> {
    fn width_error(&self, actual: usize) -> cassie_runtime::CassieError {
        let message = match &self.kind {
            cassie_sql::ast::SubqueryKind::Scalar | cassie_sql::ast::SubqueryKind::Array => {
                "subquery must return only one column"
            }
            cassie_sql::ast::SubqueryKind::Row { left, .. }
            | cassie_sql::ast::SubqueryKind::Quantified { left, .. } => {
                if actual > left.len() {
                    "subquery has too many columns"
                } else {
                    "subquery has too few columns"
                }
            }
        };
        cassie_runtime::CassieError::Diagnostic(Box::new(cassie_runtime::DiagnosticError::new(
            "42601", message,
        )))
    }
}

pub trait SubqueryExprWidthError {
    fn width_error(&self, actual: usize) -> cassie_runtime::CassieError;
}
