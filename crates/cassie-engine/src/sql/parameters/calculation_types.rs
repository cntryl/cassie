//! The type `PostgreSQL` gives a calculation beside an undeclared parameter, and the type an
//! unknown operand of date, time or interval arithmetic takes (#2268). A query applies both in
//! the occurrence fold and a write in the inference below.

use std::collections::HashMap;
use std::convert::Infallible;

use super::compared_types::{compared_oid, is_comparison};
use super::inference::infer_parameter_type_from_expected_expr;
use super::{ParameterInference, UNKNOWN_PARAMETER_TYPE_OID};
use crate::catalog::{Catalog, FunctionInputScope, FunctionMeta};
use crate::sql::ast::{self, BinaryOp, Expr};
use crate::sql::{binder, field_type_for_column, FieldTypeMap};
use crate::types::{DataType, FieldSchema, Schema};
use cassie_runtime::CassieError;

const FLOAT8: i32 = 701;
const NUMERIC: i32 = 1700;
const DATE: i32 = 1082;
const TIME: i32 = 1083;
const TIMESTAMP: i32 = 1114;
const TIMESTAMPTZ: i32 = 1184;
const INTERVAL: i32 = 1186;

/// `+`, `-`, `*`, `/` and `%`, whether or not the binder has given them an integer width.
pub(super) const fn is_arithmetic(op: &BinaryOp) -> bool {
    match op {
        BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Modulo => true,
        BinaryOp::Integer { operation, .. } => !operation.is_shift(),
        _ => false,
    }
}

pub(super) const fn is_number(oid: i32) -> bool {
    matches!(oid, 20 | 21 | 23 | 700 | FLOAT8 | NUMERIC)
}

/// The type of an unknown operand of `op` beside a date, time or interval operand of type
/// `other`. `date + unknown` is ambiguous to `PostgreSQL` and is not decided here.
pub(super) const fn beside_time(op: &BinaryOp, other_is_left: bool, other: i32) -> Option<i32> {
    match (other, op) {
        (TIME | TIMESTAMP | TIMESTAMPTZ, BinaryOp::Add)
        | (INTERVAL, BinaryOp::Add | BinaryOp::Sub) => Some(INTERVAL),
        (DATE | TIME | TIMESTAMP | TIMESTAMPTZ, BinaryOp::Sub) => Some(other),
        (TIME | INTERVAL, BinaryOp::Mul) => Some(FLOAT8),
        (TIME | INTERVAL, BinaryOp::Div) if other_is_left => Some(FLOAT8),
        _ => None,
    }
}

/// The type of a constant without one that `op` joins with a date, a time or an interval, by the
/// rule for an unknown parameter.
///
/// # Errors
/// Returns `42725` for `date + unknown`, which can be a number of days or a time.
pub(crate) fn constant_beside_time(
    op: &BinaryOp,
    other_is_left: bool,
    other: &DataType,
) -> Result<Option<DataType>, CassieError> {
    let Some(oid) = typed_oid(other) else {
        return Ok(None);
    };
    if oid == DATE && matches!(op, BinaryOp::Add) {
        let (left, right) = if other_is_left {
            ("date", "unknown")
        } else {
            ("unknown", "date")
        };
        return Err(cassie_runtime::DiagnosticError::new(
            "42725",
            format!("operator is not unique: {left} + {right}"),
        )
        .with_hint("Could not choose a best candidate operator. You might need to add explicit type casts.")
        .into());
    }
    Ok(beside_time(op, other_is_left, oid).and_then(binder::parameter_data_type_for_oid))
}

/// What a calculation is typed from: the columns in scope and the parameters typed so far.
pub(super) struct Calculation<'a> {
    pub(super) catalog: &'a Catalog,
    pub(super) scope: Option<&'a FunctionInputScope<'a>>,
    pub(super) parameter_types: &'a [i32],
    pub(super) column: &'a dyn Fn(&str) -> Option<DataType>,
}

impl Calculation<'_> {
    /// The type of an operator, a function, a `CASE` or a scalar subquery that calculates its
    /// column. `None` for anything else, and where the type cannot be told.
    pub(super) fn oid(&self, expr: &Expr) -> Option<i32> {
        match expr {
            Expr::Subquery(subquery) => return self.subquery_oid(subquery),
            Expr::Binary { .. }
            | Expr::UnaryNumeric { .. }
            | Expr::IntegerNegate { .. }
            | Expr::Function(_)
            | Expr::Case { .. } => {}
            _ => return None,
        }
        let schema = Schema {
            fields: self.fields(expr)?,
        };
        let functions = self.user_functions();
        let mut expr = expr.clone();
        if !functions.contains_key("abs") {
            without_absolute(&mut expr);
        }
        let infer = |expr: &Expr| {
            binder::infer_expr_type(expr, &schema, &functions, self.parameter_types)
                .and_then(|data_type| typed_oid(&data_type))
        };
        if let Expr::Binary { op, left, right } = &expr {
            if let (Some(left), Some(right)) = (infer(left), infer(right)) {
                if interval_result(op, left, right) {
                    return Some(INTERVAL);
                }
            }
        }
        infer(&expr)
    }

    /// The columns `expr` reads. `None` when its type cannot be told: it reads a column or a
    /// parameter of unknown type or a subquery, or it has a string literal in arithmetic, which
    /// takes the type of the other operand.
    fn fields(&self, expr: &Expr) -> Option<Vec<FieldSchema>> {
        let mut fields = Vec::new();
        let unreadable = expr.any_descendant_or_self(&mut |node| match node {
            Expr::Column(name) if name != "*" => {
                let Some(data_type) = (self.column)(name) else {
                    return true;
                };
                fields.push(FieldSchema {
                    name: name.clone(),
                    data_type,
                    nullable: true,
                });
                false
            }
            Expr::Param(slot) => self
                .parameter_types
                .get(*slot)
                .is_none_or(|oid| matches!(*oid, 0 | UNKNOWN_PARAMETER_TYPE_OID)),
            Expr::Binary { op, left, right } => {
                is_arithmetic(op)
                    && [left.as_ref(), right.as_ref()]
                        .iter()
                        .any(|operand| matches!(operand, Expr::StringLiteral(_)))
            }
            Expr::Subquery(_) => true,
            _ => false,
        });
        (!unreadable).then_some(fields)
    }

    fn user_functions(&self) -> HashMap<String, FunctionMeta> {
        self.scope.map_or_else(HashMap::new, |scope| {
            crate::catalog::function_resolution::functions_for_scope(
                &self.catalog.list_functions(),
                scope.database,
                scope.search_path,
                scope.enforce_database_scope,
            )
        })
    }

    /// The calculation a scalar subquery gives as its column, typed over the subquery's own
    /// source. One that reads a column of an outer query is not typed here.
    fn subquery_oid(&self, subquery: &ast::SubqueryExpr) -> Option<i32> {
        if !subquery.operands().is_empty() {
            return None;
        }
        let ast::QueryStatement::Select(select) = &subquery.query.statement else {
            return None;
        };
        let calculation = match select.projection.as_slice() {
            [ast::SelectItem::Expr { expr, .. }] => expr.clone(),
            [ast::SelectItem::Function { function, .. }] => {
                Expr::Function(Box::new(function.clone()))
            }
            _ => return None,
        };
        let fields = crate::sql::source_field_type_map_with_parameters(
            &select.source,
            &select.ctes,
            self.catalog,
            self.parameter_types,
        );
        let column = |name: &str| field_type_for_column(&fields, name).cloned();
        Calculation {
            catalog: self.catalog,
            scope: self.scope,
            parameter_types: self.parameter_types,
            column: &column,
        }
        .oid(&calculation)
    }
}

/// The interval results that the inferred result type of a calculation has as
/// `double precision`: the difference of a date and a timestamp or of two kinds of timestamp,
/// and a time multiplied or divided by a number.
const fn interval_result(op: &BinaryOp, left: i32, right: i32) -> bool {
    match op {
        BinaryOp::Sub => {
            matches!(left, DATE | TIMESTAMP | TIMESTAMPTZ)
                && matches!(right, DATE | TIMESTAMP | TIMESTAMPTZ)
                && !(left == DATE && right == DATE)
        }
        BinaryOp::Mul => left == TIME && is_number(right) || right == TIME && is_number(left),
        BinaryOp::Div => left == TIME && is_number(right),
        _ => false,
    }
}

fn typed_oid(data_type: &DataType) -> Option<i32> {
    if *data_type == DataType::Null {
        return None;
    }
    let oid = i32::try_from(data_type.type_oid()).ok()?;
    binder::parameter_data_type_for_oid(oid).map(|_| oid)
}

/// `abs` gives the type of its argument, where the result type of a call is inferred as
/// `double precision` for a `numeric` and a `real`.
fn without_absolute(expr: &mut Expr) {
    while let Expr::Function(function) = expr {
        if function.args.len() != 1 || !function.name.eq_ignore_ascii_case("abs") {
            break;
        }
        let Some(argument) = function.args.pop() else {
            break;
        };
        *expr = argument;
    }
    let _ = expr.try_visit_children_mut(|child| {
        without_absolute(child);
        Ok::<(), Infallible>(())
    });
}

/// The calculation type of `expr` in a write.
fn written_oid(
    expr: &Expr,
    field_types: &FieldTypeMap,
    catalog: &Catalog,
    oids: &ParameterInference,
) -> Option<i32> {
    let column = |name: &str| field_type_for_column(field_types, name).cloned();
    Calculation {
        catalog,
        scope: oids.scope,
        parameter_types: &oids.oids,
        column: &column,
    }
    .oid(expr)
}

/// The type of the first calculation among the operands of a write's `IN` or `BETWEEN`.
pub(super) fn calculated_type<'e>(
    operands: impl IntoIterator<Item = &'e Expr>,
    field_types: &FieldTypeMap,
    catalog: &Catalog,
    oids: &ParameterInference,
) -> Option<DataType> {
    operands
        .into_iter()
        .find_map(|operand| written_oid(operand, field_types, catalog, oids))
        .and_then(binder::parameter_data_type_for_oid)
}

fn is_open(expr: &Expr, oids: &ParameterInference) -> bool {
    matches!(expr, Expr::Param(slot) if oids
        .oids
        .get(*slot)
        .is_some_and(|oid| matches!(*oid, 0 | UNKNOWN_PARAMETER_TYPE_OID)))
}

fn type_parameter(parameter: &Expr, oid: i32, oids: &mut ParameterInference) {
    if let Some(data_type) = binder::parameter_data_type_for_oid(oid) {
        infer_parameter_type_from_expected_expr(parameter, &data_type, oids);
    }
}

/// The parameter operands of a write that do not take the other operand's own type: those of
/// date, time and interval arithmetic and of `^`, and one compared with a scalar subquery that
/// calculates its column. Runs before the operands' own types are applied.
pub(super) fn infer_operator_operands(
    left: &Expr,
    op: &BinaryOp,
    right: &Expr,
    field_types: &FieldTypeMap,
    catalog: &Catalog,
    oids: &mut ParameterInference,
) {
    for (parameter, other, other_is_left) in [(left, right, false), (right, left, true)] {
        if !is_open(parameter, oids) {
            continue;
        }
        let calculated = || written_oid(other, field_types, catalog, oids);
        let target = if is_comparison(op) {
            matches!(other, Expr::Subquery(_))
                .then(calculated)
                .flatten()
                .map(compared_oid)
        } else {
            binder::known_expr_type(other, field_types)
                .and_then(|data_type| typed_oid(&data_type))
                .or_else(calculated)
                .and_then(|other| match op {
                    BinaryOp::Power if other == NUMERIC => Some(NUMERIC),
                    BinaryOp::Power if is_number(other) => Some(FLOAT8),
                    _ => beside_time(op, other_is_left, other),
                })
        };
        if let Some(target) = target {
            type_parameter(parameter, target, oids);
        }
    }
}

/// A parameter operand of a write beside a calculation. Runs after the operands' own parameters
/// are typed.
pub(super) fn infer_beside_calculation(
    left: &Expr,
    op: &BinaryOp,
    right: &Expr,
    field_types: &FieldTypeMap,
    catalog: &Catalog,
    oids: &mut ParameterInference,
) {
    if !is_comparison(op) && !is_arithmetic(op) {
        return;
    }
    for (parameter, other) in [(left, right), (right, left)] {
        if !is_open(parameter, oids) {
            continue;
        }
        let Some(oid) = written_oid(other, field_types, catalog, oids) else {
            continue;
        };
        if is_comparison(op) {
            type_parameter(parameter, compared_oid(oid), oids);
        } else if is_number(oid) {
            type_parameter(parameter, oid, oids);
        }
    }
}
