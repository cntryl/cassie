//! Converts what a query gives to the columns of a write.
//!
//! The binder records a cast where the type of the column needs one. It runs here
//! on the rows of the finished query, as `PostgreSQL` converts them above it.

use super::{
    filter, BatchRow, CassieSession, Expr, FunctionMeta, HashMap, QueryError,
    QueryExecutionControls, Value,
};
use crate::sql::ast::{AssignedCast, CastIdentity};
use cassie_mutations::InsertValue;

/// The casts of one query, ready to convert its rows.
pub(super) struct AssignedCasts<'a> {
    casts: Vec<(usize, Expr)>,
    row: BatchRow,
    functions: &'a HashMap<String, FunctionMeta>,
    session: Option<&'a CassieSession>,
    controls: &'a QueryExecutionControls,
}

impl<'a> AssignedCasts<'a> {
    /// `None` when no column needs a conversion.
    pub(super) fn new(
        casts: &[AssignedCast],
        functions: &'a HashMap<String, FunctionMeta>,
        session: Option<&'a CassieSession>,
        controls: &'a QueryExecutionControls,
    ) -> Option<Self> {
        if casts.is_empty() {
            return None;
        }
        let casts = casts
            .iter()
            .map(|cast| {
                let expression = Expr::Cast {
                    expr: Box::new(Expr::Param(0)),
                    data_type: cast.target.clone(),
                    source_type: Some(cast.source.clone()),
                    identity: CastIdentity::Scalar,
                };
                (cast.output, expression)
            })
            .collect();
        Some(Self {
            casts,
            row: BatchRow::new(Vec::new()),
            functions,
            session,
            controls,
        })
    }

    /// Converts the values of one row that `SET (a, b) = (SELECT ...)` assigns.
    pub(super) fn assigned(&self, row: &mut [Value]) -> Result<(), QueryError> {
        for (output, cast) in &self.casts {
            if let Some(value) = row.get_mut(*output) {
                self.convert(value, cast)?;
            }
        }
        Ok(())
    }

    /// Converts the rows that `INSERT ... SELECT` stores.
    pub(super) fn inserted(&self, rows: &mut [Vec<InsertValue>]) -> Result<(), QueryError> {
        for row in rows {
            super::check_timeout(self.controls)?;
            for (output, cast) in &self.casts {
                if let Some(InsertValue::Value(value)) = row.get_mut(*output) {
                    self.convert(value, cast)?;
                }
            }
        }
        Ok(())
    }

    fn convert(&self, value: &mut Value, cast: &Expr) -> Result<(), QueryError> {
        if value.is_null() {
            return Ok(());
        }
        let given = [std::mem::replace(value, Value::Null)];
        *value = filter::evaluate_expr_value(
            &self.row,
            cast,
            &given,
            None,
            self.functions,
            self.session,
            None,
        )?;
        Ok(())
    }
}
