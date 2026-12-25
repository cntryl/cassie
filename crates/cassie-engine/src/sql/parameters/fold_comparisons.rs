//! The type an undeclared parameter takes from the other operands of a comparison in a query,
//! as PostgreSQL resolves it.

use super::super::compared_types::{array_oid, compared_oid, element_oid, listed_oid};
use super::check_controls;
use super::{Fold, Frame, ParameterAdmissionError};
use crate::sql::{ast, binder};
use crate::types::DataType;

impl Fold<'_, '_> {
    /// Types the open `operands` of a comparison, which are those of the frame in order, by the
    /// first operand with a known type, or else by a column. A `list` keeps that type itself.
    pub(super) fn compared_inputs<'e>(
        &mut self,
        operands: impl IntoIterator<Item = &'e ast::Expr>,
        frame: &Frame<'_>,
        list: bool,
    ) -> Result<(), ParameterAdmissionError> {
        let known = self.summaries.values[frame.start..]
            .iter()
            .find(|summary| summary.oid != 705 && summary.qualified)
            .map(|summary| summary.oid);
        let candidate = known.or_else(|| {
            operands
                .into_iter()
                .find_map(|operand| self.typed_operand_oid(operand, frame.context))
        });
        let target = candidate.and_then(|candidate| {
            if list {
                listed_oid(candidate)
            } else {
                Some(compared_oid(candidate))
            }
        });
        let Some(target) = target else {
            return Ok(());
        };
        for index in frame.start..self.summaries.values.len() {
            check_controls(self.controls)?;
            self.occurrences
                .coerce(&mut self.summaries.values[index], target, true)?;
        }
        Ok(())
    }

    /// `value op ANY($1)` takes an array of the value's type, and `$1 op ANY(array)` the type
    /// of the array's elements.
    pub(super) fn quantified_inputs(
        &mut self,
        left: &ast::Expr,
        frame: &Frame<'_>,
    ) -> Result<(), ParameterAdmissionError> {
        let first = self.summaries.values[frame.start];
        let second = self.summaries.values[frame.start + 1];
        let (index, target) = if first.oid == 705 {
            (0, element_oid(second.oid))
        } else if second.oid == 705 && !matches!(left, ast::Expr::Binary { .. }) {
            // A computed value's type here need not be PostgreSQL's.
            (1, array_oid(first.oid))
        } else {
            return Ok(());
        };
        let Some(target) = target else {
            return Ok(());
        };
        self.occurrences.coerce(
            &mut self.summaries.values[frame.start + index],
            target,
            true,
        )
    }

    /// The type of a column, a cast or a subquery, which is the one PostgreSQL gives it.
    fn typed_operand_oid(&self, operand: &ast::Expr, context: usize) -> Option<i32> {
        if !matches!(
            operand,
            ast::Expr::Column(_)
                | ast::Expr::Cast { .. }
                | ast::Expr::Collate { .. }
                | ast::Expr::Subquery(_)
                | ast::Expr::ArraySubscript { .. }
                | ast::Expr::Function(_)
        ) {
            return None;
        }
        match self.known_operand_oid(operand, context)? {
            // Only a vector has no static identity; each database allocates its own.
            0 => self.vector_oid(),
            oid => binder::parameter_data_type_for_oid(oid).map(|_| oid),
        }
    }

    fn vector_oid(&self) -> Option<i32> {
        let database = self.scope?.database;
        crate::catalog::object_identity::type_oid_for_database(
            self.catalog,
            database,
            &DataType::Vector(None),
        )
        .and_then(|oid| i32::try_from(oid).ok())
    }
}
