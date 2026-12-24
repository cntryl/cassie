//! Expression outputs are separate from parameter input identities.

use super::super::compared_types::{compared_oid, is_comparison};
use super::check_controls;
use super::{Fold, Frame, ParameterAdmissionError, Summary};
use crate::sql::{ast, binder};

/// A type of the text family, which `||` joins with a value of any type.
const fn is_text_oid(oid: i32) -> bool {
    matches!(oid, 18 | 19 | 25 | 1042 | 1043)
}

/// Whether a sign, a root or an absolute value gives `double precision` whatever
/// type its operand has.
fn returns_double(op: ast::UnaryNumericOp, operand: &ast::Expr) -> bool {
    match op {
        ast::UnaryNumericOp::SquareRoot | ast::UnaryNumericOp::CubeRoot => true,
        ast::UnaryNumericOp::Absolute | ast::UnaryNumericOp::Plus => {
            binder::unary_numeric::is_unknown_operand(operand)
        }
        _ => false,
    }
}

fn array_subscript_summary(first: Summary, subscripts: &[ast::ArraySubscript]) -> Summary {
    let Some(mut data_type) = binder::parameter_data_type_for_oid(first.oid) else {
        return first;
    };
    let mut element_type = data_type.clone();
    while let crate::types::DataType::Array(inner) = &element_type {
        element_type = (**inner).clone();
    }
    let mut contains_slice = false;
    for subscript in subscripts {
        match subscript {
            ast::ArraySubscript::Index(_) => {
                if let crate::types::DataType::Array(inner) = &data_type {
                    data_type = (**inner).clone();
                }
            }
            ast::ArraySubscript::Slice { .. } => contains_slice = true,
        }
    }
    if contains_slice {
        data_type = crate::types::DataType::Array(Box::new(element_type));
    }
    Summary::known(i32::try_from(data_type.type_oid()).unwrap_or(i32::MAX))
}

impl Fold<'_, '_> {
    pub(super) fn expression(
        &mut self,
        expr: &ast::Expr,
        frame: &Frame<'_>,
    ) -> Result<Summary, ParameterAdmissionError> {
        let first = || {
            self.summaries
                .values
                .get(frame.start)
                .copied()
                .unwrap_or_else(Summary::unqualified)
        };
        match expr {
            ast::Expr::Param(slot) => {
                self.occurrences
                    .parameter(*slot, self.controls, frame.qualified)
            }
            ast::Expr::StringLiteral(_) | ast::Expr::Null => Ok(Summary::literal()),
            ast::Expr::IntegerLiteral(value) => {
                Ok(Summary::known(oid(&binder::integer_literal_type(*value))))
            }
            ast::Expr::NumberLiteral(_) => Ok(Summary::known(701)),
            ast::Expr::NumericLiteral(_) => Ok(Summary::known(1700)),
            ast::Expr::Column(name) => Ok(self.column_summary(frame.context, name)),
            ast::Expr::UnaryNumeric { expr, op } => Ok(if returns_double(*op, expr) {
                Summary::known(701)
            } else {
                first()
            }),
            ast::Expr::IntegerNegate { width, .. } => Ok(Summary::known(oid(&width.data_type()))),
            ast::Expr::Cast { data_type, .. } => Ok(Summary::known(oid(data_type))),
            ast::Expr::Collate { expr, .. } => self.expression(expr, frame),
            ast::Expr::ArraySubscript { subscripts, .. } => {
                Ok(array_subscript_summary(first(), subscripts))
            }
            ast::Expr::BoolLiteral(_)
            | ast::Expr::IsNull { .. }
            | ast::Expr::TruthTest { .. }
            | ast::Expr::Not { .. }
            | ast::Expr::Exists(_) => Ok(Summary::known(16)),
            ast::Expr::Subquery(subquery) => self.sublink(subquery, frame),
            ast::Expr::RowCompare(comparison) => {
                self.row_inputs(comparison, frame)?;
                Ok(Summary::known(16))
            }
            ast::Expr::Function(_) => Ok(first()),
            ast::Expr::Binary { op, left, right } => {
                if matches!(
                    op,
                    ast::BinaryOp::JsonbCompare { .. }
                        | ast::BinaryOp::Eq
                        | ast::BinaryOp::NotEq
                        | ast::BinaryOp::IsDistinctFrom
                        | ast::BinaryOp::IsNotDistinctFrom
                        | ast::BinaryOp::Lt
                        | ast::BinaryOp::Lte
                        | ast::BinaryOp::Gt
                        | ast::BinaryOp::Gte
                        | ast::BinaryOp::And
                        | ast::BinaryOp::Or
                ) {
                    self.invalid_boolean_comparison_literals(
                        [left.as_ref(), right.as_ref()],
                        frame,
                    )?;
                }
                if matches!(op, ast::BinaryOp::Quantified { .. }) {
                    self.quantified_inputs(left, frame)?;
                } else if is_comparison(op) {
                    self.compared_inputs([left.as_ref(), right.as_ref()], frame, false)?;
                }
                self.binary(op, frame)
            }
            ast::Expr::Like { .. } => self.like_inputs(frame),
            ast::Expr::Between {
                expr, low, high, ..
            } => {
                self.invalid_boolean_comparison_literals(
                    [expr.as_ref(), low.as_ref(), high.as_ref()],
                    frame,
                )?;
                let operands = [expr.as_ref(), low.as_ref(), high.as_ref()];
                self.compared_inputs(operands, frame, false)?;
                Ok(Summary::known(16))
            }
            ast::Expr::InList { expr, values, .. } => {
                self.invalid_boolean_comparison_literals(
                    std::iter::once(expr.as_ref()).chain(values.iter()),
                    frame,
                )?;
                // PostgreSQL compares a single value as `=` does.
                let list = values
                    .iter()
                    .filter(|value| !matches!(value, ast::Expr::Column(_)))
                    .count()
                    > 1;
                let operands = std::iter::once(expr.as_ref()).chain(values.iter());
                self.compared_inputs(operands, frame, list)?;
                Ok(Summary::known(16))
            }
            ast::Expr::Case {
                operand,
                branches,
                else_expr,
            } => self.case(operand.as_deref(), branches, else_expr.as_deref(), frame),
        }
    }

    /// An unknown operand compared with a subquery takes that column's type,
    /// as in `$1 IN (SELECT n FROM t)`.
    fn sublink(
        &mut self,
        subquery: &ast::SubqueryExpr,
        frame: &Frame<'_>,
    ) -> Result<Summary, ParameterAdmissionError> {
        let result = self
            .subquery_output_summary(subquery, frame)
            .unwrap_or_else(Summary::unqualified);
        let operands = subquery.operands().len();
        let ast::QueryStatement::Select(select) = &subquery.query.statement else {
            return Ok(result);
        };
        if operands == 0 {
            return Ok(result);
        }
        let Ok(schema) = binder::infer_select_schema(select, self.catalog) else {
            return Ok(result);
        };
        for (index, field) in schema.fields.iter().take(operands).enumerate() {
            let Some(summary) = self.summaries.values.get_mut(frame.start + index) else {
                break;
            };
            if matches!(summary.oid, 0 | 705) {
                self.occurrences
                    .coerce(summary, compared_oid(oid(&field.data_type)), true)?;
            }
        }
        Ok(result)
    }

    /// Operators over network, bit-string and `pg_lsn` operands select their
    /// result by operand type; an unknown operand takes the other's type.
    fn extended_binary(
        &mut self,
        op: &ast::BinaryOp,
        frame: &Frame<'_>,
    ) -> Result<Option<Summary>, ParameterAdmissionError> {
        use crate::types::extended::operations;
        let Some(operator) = op.typed_operator() else {
            return Ok(None);
        };
        let kind = |oid: i32| {
            u32::try_from(oid)
                .ok()
                .and_then(crate::types::builtin::parameter_builtin_for_oid)
                .map(|metadata| metadata.kind.data_type())
        };
        let (left_oid, right_oid) = (
            self.summaries.values[frame.start].oid,
            self.summaries.values[frame.start + 1].oid,
        );
        let (left, right) = (kind(left_oid), kind(right_oid));
        let owned =
            |kind: &Option<crate::types::DataType>| kind.as_ref().is_some_and(operations::handles);
        if !owned(&left) && !owned(&right) {
            return Ok(None);
        }
        let (left, right) = match (left, right) {
            (Some(left), Some(right)) => (left, right),
            (Some(known), None) | (None, Some(known)) => {
                let index = usize::from(!matches!(left_oid, 0 | 705));
                let oid = i32::try_from(known.type_oid()).unwrap_or(0);
                let summary = &mut self.summaries.values[frame.start + index];
                self.occurrences.coerce(summary, oid, true)?;
                (known.clone(), known)
            }
            (None, None) => return Ok(None),
        };
        Ok(operations::operator_type(operator, &left, &right)
            .and_then(|result| i32::try_from(result.type_oid()).ok())
            .map(Summary::known))
    }

    fn json_key_operator(
        &mut self,
        op: &ast::BinaryOp,
        frame: &Frame<'_>,
    ) -> Result<Option<Summary>, ParameterAdmissionError> {
        let right_oid = match op {
            ast::BinaryOp::JsonbKeyExists => 25,
            ast::BinaryOp::JsonbKeyExistsAny | ast::BinaryOp::JsonbKeyExistsAll => 1009,
            _ => return Ok(None),
        };
        let json_oid = if self.summaries.values[frame.start].oid == 114 {
            114
        } else {
            3802
        };
        self.occurrences
            .coerce(&mut self.summaries.values[frame.start], json_oid, true)?;
        self.occurrences
            .coerce(&mut self.summaries.values[frame.start + 1], right_oid, true)?;
        Ok(Some(Summary::known(16)))
    }

    fn json_delete_key(
        &mut self,
        op: &ast::BinaryOp,
        frame: &Frame<'_>,
    ) -> Result<Option<Summary>, ParameterAdmissionError> {
        if !matches!(op, ast::BinaryOp::Sub)
            || !matches!(self.summaries.values[frame.start].oid, 114 | 3802)
        {
            return Ok(None);
        }
        self.occurrences
            .coerce(&mut self.summaries.values[frame.start + 1], 25, true)?;
        Ok(Some(Summary::known(self.summaries.values[frame.start].oid)))
    }

    fn json_delete_path(
        &mut self,
        op: &ast::BinaryOp,
        frame: &Frame<'_>,
    ) -> Result<Option<Summary>, ParameterAdmissionError> {
        if !matches!(op, ast::BinaryOp::JsonbDeletePath)
            || !matches!(self.summaries.values[frame.start].oid, 114 | 3802)
        {
            return Ok(None);
        }
        self.occurrences
            .coerce(&mut self.summaries.values[frame.start + 1], 1009, true)?;
        Ok(Some(Summary::known(self.summaries.values[frame.start].oid)))
    }

    fn shift_binary(
        &mut self,
        op: &ast::BinaryOp,
        frame: &Frame<'_>,
    ) -> Result<Option<Summary>, ParameterAdmissionError> {
        let ast::BinaryOp::Bitwise { operation } = op else {
            return Ok(None);
        };
        if !operation.is_shift() {
            return Ok(None);
        }
        let left = &mut self.summaries.values[frame.start];
        if matches!(left.oid, 0 | 705) {
            self.occurrences.coerce(left, 23, true)?;
        }
        let result = left.oid;
        let right = &mut self.summaries.values[frame.start + 1];
        if !matches!(right.oid, 0 | 705 | 21 | 23) {
            self.occurrences
                .undefined_function(operation.symbol(), 2, Some(right.oid))?;
        }
        self.occurrences.coerce(right, 23, true)?;
        Ok(Some(Summary::known(result)))
    }

    fn json_concat(
        &mut self,
        op: &ast::BinaryOp,
        frame: &Frame<'_>,
    ) -> Result<Option<Summary>, ParameterAdmissionError> {
        if *op != ast::BinaryOp::Concat {
            return Ok(None);
        }
        let args = &mut self.summaries.values[frame.start..];
        let Some(json_oid) = args
            .iter()
            .find_map(|argument| matches!(argument.oid, 114 | 3802).then_some(argument.oid))
        else {
            return Ok(None);
        };
        // `jsonb[] || jsonb` appends an element to the array.
        if args.iter().any(|argument| {
            matches!(
                binder::parameter_data_type_for_oid(argument.oid),
                Some(crate::types::DataType::Array(_))
            )
        }) {
            return Ok(None);
        }
        // `text || jsonb` concatenates text.
        if args.iter().any(|argument| is_text_oid(argument.oid)) {
            return Ok(None);
        }
        if args
            .iter()
            .any(|argument| !matches!(argument.oid, 0 | 705) && argument.oid != json_oid)
        {
            self.occurrences.undefined_function("||", 2, None)?;
        }
        for argument in args.iter_mut() {
            if matches!(argument.oid, 0 | 705) {
                self.occurrences.coerce(argument, json_oid, true)?;
            }
        }
        Ok(Some(Summary::known(json_oid)))
    }

    fn json_containment(
        &mut self,
        op: &ast::BinaryOp,
        frame: &Frame<'_>,
    ) -> Result<Option<Summary>, ParameterAdmissionError> {
        let Some(symbol) = crate::sql::binder::json_containment::operator_symbol(op) else {
            return Ok(None);
        };
        let args = &mut self.summaries.values[frame.start..];
        let Some(json_oid) = args
            .iter()
            .find_map(|argument| matches!(argument.oid, 114 | 3802).then_some(argument.oid))
        else {
            return Ok(None);
        };
        if args
            .iter()
            .any(|argument| !matches!(argument.oid, 0 | 705) && argument.oid != json_oid)
        {
            self.occurrences.undefined_function(symbol, 2, None)?;
        }
        for argument in args.iter_mut() {
            if matches!(argument.oid, 0 | 705) {
                self.occurrences.coerce(argument, json_oid, true)?;
            }
        }
        Ok(Some(Summary::known(16)))
    }

    fn specialized_binary(
        &mut self,
        op: &ast::BinaryOp,
        frame: &Frame<'_>,
    ) -> Result<Option<Summary>, ParameterAdmissionError> {
        if let Some(summary) = self.json_delete_path(op, frame)? {
            return Ok(Some(summary));
        }
        if let Some(summary) = self.json_delete_key(op, frame)? {
            return Ok(Some(summary));
        }
        if let Some(summary) = self.json_key_operator(op, frame)? {
            return Ok(Some(summary));
        }
        self.enum_quantified(op, frame)?;
        if matches!(
            op,
            ast::BinaryOp::And | ast::BinaryOp::Or | ast::BinaryOp::Quantified { .. }
        ) {
            return Ok(Some(Summary::known(16)));
        }
        if let Some(summary) = self.json_containment(op, frame)? {
            return Ok(Some(summary));
        }
        if let Some(summary) = self.extended_binary(op, frame)? {
            return Ok(Some(summary));
        }
        self.json_concat(op, frame)
    }

    fn json_extraction(
        &mut self,
        path: bool,
        as_text: bool,
        frame: &Frame<'_>,
    ) -> Result<Summary, ParameterAdmissionError> {
        let json_oid = if self.summaries.values[frame.start].oid == 114 {
            114
        } else {
            3802
        };
        self.occurrences
            .coerce(&mut self.summaries.values[frame.start], json_oid, true)?;
        let selector = &mut self.summaries.values[frame.start + 1];
        let oid = if path {
            1009
        } else if matches!(selector.oid, 21 | 23 | 20) {
            23
        } else {
            25
        };
        self.occurrences.coerce(selector, oid, true)?;
        Ok(Summary::known(if as_text { 25 } else { json_oid }))
    }

    fn binary(
        &mut self,
        op: &ast::BinaryOp,
        frame: &Frame<'_>,
    ) -> Result<Summary, ParameterAdmissionError> {
        if let ast::BinaryOp::JsonExtract { path, as_text, .. } = op {
            return self.json_extraction(*path, *as_text, frame);
        }
        if let Some(summary) = self.specialized_binary(op, frame)? {
            return Ok(summary);
        }
        if let Some(summary) = self.array_concat(op, frame)? {
            return Ok(summary);
        }
        if matches!(op, ast::BinaryOp::Concat | ast::BinaryOp::ByteaConcat) {
            let args = &mut self.summaries.values[frame.start..];
            let bytea = *op == ast::BinaryOp::ByteaConcat
                || args.iter().any(|argument| argument.oid == 17)
                    && args
                        .iter()
                        .all(|argument| matches!(argument.oid, 0 | 705 | 17));
            if bytea {
                if args
                    .iter()
                    .any(|argument| !matches!(argument.oid, 0 | 705 | 17))
                {
                    self.occurrences.undefined_function("||", 2, None)?;
                }
                for argument in args {
                    if matches!(argument.oid, 0 | 705) {
                        self.occurrences.coerce(argument, 17, true)?;
                    }
                }
                return Ok(Summary::known(17));
            }
            if args
                .iter()
                .all(|argument| !matches!(argument.oid, 0 | 705) && !is_text_oid(argument.oid))
            {
                self.occurrences.undefined_function("||", 2, None)?;
            }
            for argument in args {
                if matches!(argument.oid, 0 | 705) {
                    self.occurrences.coerce(argument, 25, true)?;
                }
            }
            return Ok(Summary::known(25));
        }
        if let Some(summary) = self.shift_binary(op, frame)? {
            return Ok(summary);
        }
        if matches!(op, ast::BinaryOp::Power) {
            return self.power_inputs(frame, "^");
        }
        self.comparison_inputs(frame)?;
        Ok(match op {
            ast::BinaryOp::Concat => Summary::known(25),
            ast::BinaryOp::ByteaConcat => Summary::known(17),
            ast::BinaryOp::Integer { width, .. } => {
                Summary::known(super::expressions::oid(&width.data_type()))
            }
            ast::BinaryOp::Add
            | ast::BinaryOp::Sub
            | ast::BinaryOp::Mul
            | ast::BinaryOp::Div
            | ast::BinaryOp::Modulo
            | ast::BinaryOp::Bitwise { .. } => {
                let left = self.summaries.values[frame.start];
                let right = self.summaries.values[frame.start + 1];
                common(left, right).map_or_else(Summary::unqualified, |oid| {
                    let mut result = Summary::known(oid);
                    result.qualified = false;
                    result
                })
            }
            ast::BinaryOp::Power
            | ast::BinaryOp::PgvectorCosine
            | ast::BinaryOp::PgvectorL2
            | ast::BinaryOp::PgvectorDot => Summary::known(701),
            ast::BinaryOp::JsonbCompare { .. }
            | ast::BinaryOp::Eq
            | ast::BinaryOp::Typed { .. }
            | ast::BinaryOp::Quantified { .. }
            | ast::BinaryOp::NotEq
            | ast::BinaryOp::IsDistinctFrom
            | ast::BinaryOp::IsNotDistinctFrom
            | ast::BinaryOp::Lt
            | ast::BinaryOp::Lte
            | ast::BinaryOp::Gt
            | ast::BinaryOp::Gte
            | ast::BinaryOp::Like
            | ast::BinaryOp::JsonbKeyExists
            | ast::BinaryOp::JsonbKeyExistsAny
            | ast::BinaryOp::JsonbKeyExistsAll
            | ast::BinaryOp::JsonPathExists
            | ast::BinaryOp::JsonPathMatch
            | ast::BinaryOp::And
            | ast::BinaryOp::Or => Summary::known(16),
            ast::BinaryOp::JsonbDeletePath => Summary::known(114),
            ast::BinaryOp::JsonExtract { as_text, .. } => {
                Summary::known(if *as_text { 25 } else { 114 })
            }
        })
    }

    pub(super) fn power_inputs(
        &mut self,
        frame: &Frame<'_>,
        name: &'static str,
    ) -> Result<Summary, ParameterAdmissionError> {
        let args = &mut self.summaries.values[frame.start..];
        let [left, right] = args else {
            return Ok(Summary::unqualified());
        };
        let selected = crate::types::extended::numeric_types::power_oid(left.oid, right.oid);
        for summary in [left, right] {
            check_controls(self.controls)?;
            if summary.qualified
                && !matches!(summary.oid, 0 | 20 | 21 | 23 | 700 | 701 | 705 | 1700)
            {
                self.occurrences
                    .undefined_function(name, 2, Some(summary.oid))?;
            }
            if matches!(summary.oid, 0 | 705) {
                self.occurrences.coerce(summary, selected, true)?;
            }
        }
        Ok(Summary::known(selected))
    }

    fn array_concat(
        &mut self,
        op: &ast::BinaryOp,
        frame: &Frame<'_>,
    ) -> Result<Option<Summary>, ParameterAdmissionError> {
        if *op != ast::BinaryOp::Concat {
            return Ok(None);
        }
        let args = &mut self.summaries.values[frame.start..];
        let types = [args[0].oid, args[1].oid].map(binder::parameter_data_type_for_oid);
        if !types
            .iter()
            .any(|kind| matches!(kind, Some(crate::types::DataType::Array(_))))
        {
            return Ok(None);
        }
        let mut element = crate::types::DataType::Null;
        for kind in types.into_iter().flatten() {
            let kind = match kind {
                crate::types::DataType::Array(inner) => *inner,
                kind => kind,
            };
            // `timestamptz[] || timestamp` is a `timestamptz[]`.
            let Some(common) =
                crate::executor::filter::temporal::arrays::common_type(&element, &kind)
                    .or_else(|| cassie_binder::conditional::common_case_type(element, kind))
            else {
                self.occurrences.undefined_function("||", 2, None)?;
                return Ok(Some(Summary::known(0)));
            };
            element = common;
        }
        let result = i32::try_from(crate::types::DataType::Array(Box::new(element)).type_oid())
            .unwrap_or(i32::MAX);
        for argument in args {
            if matches!(argument.oid, 0 | 705) {
                self.occurrences.coerce(argument, result, true)?;
            }
        }
        Ok(Some(Summary::known(result)))
    }

    fn row_inputs(
        &mut self,
        comparison: &ast::RowComparison,
        frame: &Frame<'_>,
    ) -> Result<(), ParameterAdmissionError> {
        for index in 0..comparison.left.len() {
            check_controls(self.controls)?;
            let indices = [
                frame.start + index,
                frame.start + comparison.left.len() + index,
            ];
            let candidate = indices
                .iter()
                .map(|index| self.summaries.values[*index])
                .find(|summary| summary.oid != 705 && summary.qualified)
                .map_or(25, |summary| summary.oid);
            for (index, expr) in indices
                .into_iter()
                .zip([&comparison.left[index], &comparison.right[index]])
            {
                if candidate == 16 && self.summaries.values[index].oid == 705 {
                    if let ast::Expr::StringLiteral(input) = expr {
                        self.occurrences
                            .invalid_boolean_literal(input, self.controls)?;
                    }
                }
                self.occurrences
                    .coerce(&mut self.summaries.values[index], candidate, true)?;
            }
        }
        Ok(())
    }

    fn comparison_inputs(&mut self, frame: &Frame<'_>) -> Result<(), ParameterAdmissionError> {
        let end = self.summaries.values.len();
        let mut candidate = None;
        for summary in &self.summaries.values[frame.start..end] {
            check_controls(self.controls)?;
            if summary.oid != 705 && summary.qualified {
                candidate = Some(*summary);
                break;
            }
        }
        if let Some(candidate) = candidate {
            for index in frame.start..end {
                check_controls(self.controls)?;
                let summary = &mut self.summaries.values[index];
                self.occurrences.coerce(summary, candidate.oid, true)?;
            }
        }
        Ok(())
    }

    fn invalid_boolean_comparison_literals<'a>(
        &self,
        expressions: impl IntoIterator<Item = &'a ast::Expr>,
        frame: &Frame<'_>,
    ) -> Result<(), ParameterAdmissionError> {
        let summaries = &self.summaries.values[frame.start..];
        if !summaries.iter().any(|summary| summary.oid == 16)
            || summaries
                .iter()
                .any(|summary| !matches!(summary.oid, 16 | 705))
        {
            return Ok(());
        }
        for (expression, summary) in expressions.into_iter().zip(summaries) {
            if summary.oid == 705 {
                if let ast::Expr::StringLiteral(input) = expression {
                    self.occurrences
                        .invalid_boolean_literal(input, self.controls)?;
                }
            }
        }
        Ok(())
    }

    fn case(
        &mut self,
        operand: Option<&ast::Expr>,
        branches: &[(ast::Expr, ast::Expr)],
        else_expr: Option<&ast::Expr>,
        frame: &Frame<'_>,
    ) -> Result<Summary, ParameterAdmissionError> {
        let base = frame.start + usize::from(operand.is_some());
        let operand_oid = operand.and_then(|expr| {
            self.summaries
                .values
                .get(frame.start)
                .filter(|summary| summary.oid != 705)
                .map(|summary| summary.oid)
                .or_else(|| self.known_operand_oid(expr, frame.context))
                .map(compared_oid)
        });
        if let Some(operand_oid) = operand_oid {
            if operand_oid == 16 {
                for (when, _) in branches {
                    check_controls(self.controls)?;
                    if let ast::Expr::StringLiteral(input) = when {
                        self.occurrences
                            .invalid_boolean_literal(input, self.controls)?;
                    }
                }
            }
            for index in 0..branches.len() {
                check_controls(self.controls)?;
                self.occurrences.coerce(
                    &mut self.summaries.values[base + index * 2],
                    operand_oid,
                    false,
                )?;
            }
        }
        let mut result = Summary::literal();
        for index in 0..branches.len() {
            check_controls(self.controls)?;
            let next = self.summaries.values[base + index * 2 + 1];
            if let Some(oid) = common(result, next) {
                result = Summary::known(oid);
            }
        }
        if else_expr.is_some() {
            if let Some(oid) = common(result, *self.summaries.values.last().expect("ELSE summary"))
            {
                result = Summary::known(oid);
            }
        }
        if result.oid == 16 {
            for (_, value) in branches {
                check_controls(self.controls)?;
                if let ast::Expr::StringLiteral(input) = value {
                    self.occurrences
                        .invalid_boolean_literal(input, self.controls)?;
                }
            }
            if let Some(ast::Expr::StringLiteral(input)) = else_expr {
                self.occurrences
                    .invalid_boolean_literal(input, self.controls)?;
            }
        }
        if result.oid != 705 {
            for index in 0..branches.len() {
                check_controls(self.controls)?;
                self.occurrences.coerce(
                    &mut self.summaries.values[base + index * 2 + 1],
                    result.oid,
                    false,
                )?;
            }
            if else_expr.is_some() {
                self.occurrences.coerce(
                    self.summaries.values.last_mut().expect("ELSE summary"),
                    result.oid,
                    false,
                )?;
            }
        }
        result.qualified = false;
        Ok(result)
    }
}

pub(super) fn oid(data_type: &crate::types::DataType) -> i32 {
    i32::try_from(data_type.type_oid()).unwrap_or(i32::MAX)
}

pub(super) fn common(left: Summary, right: Summary) -> Option<i32> {
    // Equal and UNKNOWN identity need no owned DataType, including arrays.
    if left.oid == right.oid || right.oid == 705 {
        return Some(left.oid);
    }
    if left.oid == 705 {
        return Some(right.oid);
    }
    let data_type = |summary: Summary| {
        if summary.oid == 705 {
            Some(crate::types::DataType::Null)
        } else if super::super::occurrences::primitive_oid(summary.oid) {
            binder::parameter_data_type_for_oid(summary.oid)
        } else {
            None
        }
    };
    cassie_binder::conditional::common_case_type(data_type(left)?, data_type(right)?)
        .map(|data_type| oid(&data_type))
}

impl Fold<'_, '_> {
    fn like_inputs(&mut self, frame: &Frame<'_>) -> Result<Summary, ParameterAdmissionError> {
        let operands = &mut self.summaries.values[frame.start..];
        if operands[1..]
            .iter()
            .all(|summary| matches!(summary.oid, 0 | 705 | 25 | 1042 | 1043))
        {
            for summary in operands {
                if matches!(summary.oid, 0 | 705) {
                    self.occurrences.coerce(summary, 25, true)?;
                }
            }
        }
        Ok(Summary::known(16))
    }
}
