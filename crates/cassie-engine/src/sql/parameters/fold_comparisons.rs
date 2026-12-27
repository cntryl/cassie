//! The type an undeclared parameter takes from the other operands of a comparison in a query,
//! as PostgreSQL resolves it.

use super::super::calculation_types::{beside_time, is_arithmetic, is_number, Calculation};
use super::super::compared_types::{
    array_oid, compared_oid, element_oid, is_comparison, is_computed, listed_oid,
};
use super::check_controls;
use super::{Fold, Frame, Node, ParameterAdmissionError, Summary};
use crate::sql::functions::{self, FunctionId};
use crate::sql::{ast, binder};
use crate::types::DataType;

impl Fold<'_, '_> {
    /// Types the open `operands` of a binary operator that the other operand decides.
    pub(super) fn binary_operands(
        &mut self,
        op: &ast::BinaryOp,
        operands: [&ast::Expr; 2],
        frame: &Frame<'_>,
    ) -> Result<(), ParameterAdmissionError> {
        if matches!(op, ast::BinaryOp::Quantified { .. }) {
            self.quantified_inputs(operands[0], frame)
        } else if is_comparison(op) {
            self.compared_inputs(operands, frame, false)
        } else {
            self.arithmetic_inputs(op, operands, frame)
        }
    }

    /// Makes the comparisons that `PostgreSQL` completes before it reads the child `next`:
    /// `a BETWEEN x AND y` is `a >= x AND a <= y`, and `CASE a WHEN x ... WHEN y ...` compares
    /// with each `WHEN` in turn. A parameter that is used again keeps the type of its first use.
    pub(super) fn compare_finished_operands(
        &mut self,
        frame_index: usize,
        next: usize,
    ) -> Result<(), ParameterAdmissionError> {
        let frame = self.frames.values[frame_index];
        match frame.node {
            Node::Expr(ast::Expr::Between { expr, low, .. }) if next == 2 => {
                self.compared_inputs([expr.as_ref(), low.as_ref()], &frame, false)
            }
            Node::Expr(ast::Expr::Case {
                operand: Some(operand),
                branches,
                ..
            }) if next > 0 && next.is_multiple_of(2) && next <= branches.len() * 2 => {
                let Some(target) = self.case_operand_oid(operand, &frame) else {
                    return Ok(());
                };
                let when = &mut self.summaries.values[frame.start + next - 1];
                self.occurrences.coerce(when, target, false)
            }
            _ => Ok(()),
        }
    }

    /// The type that the operand of `CASE` is compared in, when it is known.
    pub(super) fn case_operand_oid(&self, operand: &ast::Expr, frame: &Frame<'_>) -> Option<i32> {
        self.calculated_oid(operand, frame.context)
            .or_else(|| {
                self.summaries
                    .values
                    .get(frame.start)
                    .filter(|summary| summary.oid != 705)
                    .map(|summary| summary.oid)
            })
            .or_else(|| self.known_operand_oid(operand, frame.context))
            .map(compared_oid)
    }

    /// Types the open `operands` of a comparison, which are those of the frame in order, by the
    /// first operand with a known type, or else by a column or a calculation. A `list` keeps that
    /// type itself.
    pub(super) fn compared_inputs<'e>(
        &mut self,
        operands: impl IntoIterator<Item = &'e ast::Expr>,
        frame: &Frame<'_>,
        list: bool,
    ) -> Result<(), ParameterAdmissionError> {
        // A calculation is typed only for a parameter that still needs a type.
        let open = self.summaries.values[frame.start..]
            .iter()
            .copied()
            .any(is_open);
        let mut known = None;
        let mut typed = None;
        for (index, operand) in operands.into_iter().enumerate() {
            let Some(summary) = self.summaries.values.get(frame.start + index).copied() else {
                break;
            };
            if summary.oid != 705 && summary.qualified {
                let corrected = open
                    .then(|| self.corrected_oid(operand, summary.oid, frame.context))
                    .flatten();
                known = Some(corrected.unwrap_or(summary.oid));
                break;
            }
            if typed.is_none() {
                typed = self.typed_operand_oid(operand, frame.context).or_else(|| {
                    open.then(|| self.calculated_oid(operand, frame.context))
                        .flatten()
                });
            }
        }
        let candidate = known.or(typed);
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
        self.member_inputs(left, frame.start, frame.start + 1)
    }

    /// The result of an aggregate or a document builder without a fixed
    /// input signature, so that an enclosing expression sees its type.
    pub(super) fn aggregate_output(
        &self,
        metadata: Option<&functions::ScalarFunction>,
        frame: &Frame<'_>,
    ) -> Summary {
        use FunctionId::{Avg, CollectionAggregate, Count, Max, Min, StringAgg, Sum};
        let Some(metadata) = metadata else {
            return Summary::unqualified();
        };
        let id = metadata.id;
        if id == Count {
            return Summary::known(20);
        }
        match metadata.return_type {
            functions::FunctionReturnType::Json => return Summary::known(114),
            functions::FunctionReturnType::Jsonb => return Summary::known(3802),
            _ => {}
        }
        let input = self.summaries.values.get(frame.start);
        let Some(input) = input.filter(|input| input.qualified && input.oid != 705) else {
            return Summary::unqualified();
        };
        let output = match (id, input.oid) {
            (Min | Max, oid) => Some(compared_oid(oid)),
            (Sum, 21 | 23) => Some(20),
            (Sum, 20 | 1700) | (Avg, 20 | 21 | 23 | 1700) => Some(1700),
            (Sum, 700) => Some(700),
            (Sum, 701) | (Avg, 700 | 701) => Some(701),
            (StringAgg, oid) => Some(if oid == 17 { 17 } else { 25 }),
            (CollectionAggregate(functions::CollectionAggregate::Array), oid) => array_oid(oid),
            _ => None,
        };
        let mut summary = output.map_or_else(Summary::unqualified, Summary::known);
        // An array type is as certain here as the type of the input.
        summary.qualified |= output.is_some() && matches!(id, CollectionAggregate(_));
        summary
    }

    /// `NULLIF` compares its two arguments, and `array_position` the elements of
    /// an array with a value.
    pub(super) fn compared_arguments(
        &mut self,
        function: &ast::FunctionCall,
        function_id: FunctionId,
        frame: &Frame<'_>,
    ) -> Result<(), ParameterAdmissionError> {
        match (function_id, function.args.as_slice()) {
            // Declared types that do not fit are reported by the comparison.
            (FunctionId::NullIf, [left, right])
                if self.summaries.values[frame.start..]
                    .iter()
                    .copied()
                    .any(is_open) =>
            {
                self.compared_inputs([left, right], frame, false)
            }
            (FunctionId::ArrayPosition | FunctionId::ArrayPositions, [_, value, ..]) => {
                self.member_inputs(value, frame.start + 1, frame.start)
            }
            _ => Ok(()),
        }
    }

    /// Types an open `value` by the elements of its array, or an open array by
    /// the type of `value`. The two indexes are those of their summaries.
    fn member_inputs(
        &mut self,
        value: &ast::Expr,
        value_index: usize,
        array_index: usize,
    ) -> Result<(), ParameterAdmissionError> {
        let member = self.summaries.values[value_index];
        let array = self.summaries.values[array_index];
        let (index, target) = if member.oid == 705 {
            let element = element_oid(array.oid).or_else(|| self.enum_element_oid(array.oid));
            (value_index, element)
        } else if array.oid == 705 && !is_computed(value) {
            (array_index, array_oid(member.oid))
        } else {
            return Ok(());
        };
        let Some(target) = target else {
            return Ok(());
        };
        self.occurrences
            .coerce(&mut self.summaries.values[index], target, true)
    }

    /// An open operand of arithmetic takes the type the operator needs beside a date, time or
    /// interval, or else the number type of a calculation on the other side.
    fn arithmetic_inputs(
        &mut self,
        op: &ast::BinaryOp,
        [left, right]: [&ast::Expr; 2],
        frame: &Frame<'_>,
    ) -> Result<(), ParameterAdmissionError> {
        if !is_arithmetic(op) {
            return Ok(());
        }
        let first = self.summaries.values[frame.start];
        let second = self.summaries.values[frame.start + 1];
        let (index, other, summary) = match (is_open(first), is_open(second)) {
            (true, false) => (0, right, second),
            (false, true) => (1, left, first),
            _ => return Ok(()),
        };
        let calculated = self.calculated_oid(other, frame.context);
        let target = calculated
            .or_else(|| self.typed_operand_oid(other, frame.context))
            .or_else(|| summary.qualified.then_some(summary.oid))
            .and_then(|oid| beside_time(op, index == 1, oid))
            .or_else(|| calculated.filter(|oid| is_number(*oid)));
        let Some(target) = target else {
            return Ok(());
        };
        self.occurrences.coerce(
            &mut self.summaries.values[frame.start + index],
            target,
            true,
        )
    }

    /// An open argument of `GREATEST` or `LEAST` beside a date, a time or an interval has the
    /// type of that argument.
    pub(super) fn beside_time_argument(
        &mut self,
        function: &ast::FunctionCall,
        frame: &Frame<'_>,
    ) -> Result<(), ParameterAdmissionError> {
        if !["greatest", "least"]
            .iter()
            .any(|name| function.name.eq_ignore_ascii_case(name))
        {
            return Ok(());
        }
        let is_time = |oid: &i32| matches!(oid, 1082 | 1083 | 1114 | 1184 | 1186 | 1266);
        let mut found = function
            .args
            .iter()
            .filter_map(|argument| self.typed_operand_oid(argument, frame.context));
        let Some(target) = found.next().filter(is_time) else {
            return Ok(());
        };
        if found.any(|oid| oid != target) {
            return Ok(());
        }
        for summary in &mut self.summaries.values[frame.start..] {
            if is_open(*summary) {
                self.occurrences.coerce(summary, target, true)?;
            }
        }
        Ok(())
    }

    /// The type of a function or a subquery whose summary does not carry `PostgreSQL`'s: a root
    /// or a logarithm of a `numeric` is `numeric`, and a subquery has the type of its column.
    fn corrected_oid(&self, operand: &ast::Expr, summary: i32, context: usize) -> Option<i32> {
        match operand {
            ast::Expr::Subquery(_) => self.calculated_oid(operand, context),
            ast::Expr::Function(_) if summary == 701 => self
                .calculated_oid(operand, context)
                .filter(|oid| *oid == 1700),
            _ => None,
        }
    }

    /// The type of a calculation over the columns of this scope.
    fn calculated_oid(&self, operand: &ast::Expr, context: usize) -> Option<i32> {
        let column = |name: &str| {
            self.column_oid(context, name)
                .and_then(binder::parameter_data_type_for_oid)
        };
        Calculation {
            catalog: self.catalog,
            scope: self.scope,
            parameter_types: &self.occurrences.slots.values,
            column: &column,
        }
        .oid(operand)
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

/// A parameter that no context has typed yet.
const fn is_open(summary: Summary) -> bool {
    summary.occurrence.is_some() && matches!(summary.oid, 0 | 705)
}
