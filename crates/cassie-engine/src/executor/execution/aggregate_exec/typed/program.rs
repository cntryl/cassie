//! Scalar projection shared by typed heap and star aggregate execution.
use super::{predicate, Expr, QueryError, SourceExecutionEnv, State, Value};
use crate::executor::batch::BatchRow;
use crate::sql::ast::{BinaryOp, CastIdentity, FunctionCall, SelectItem};
use crate::types::{ColumnName, DataType, IntegerOperation, IntegerWidth};
use cassie_catalog::CollectionSchema;
use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};
use cassie_runtime::memory::retained::{add, mul, value_clone_bytes};
use std::borrow::Borrow;
use std::mem::size_of;
use std::sync::Arc;

pub(super) enum Output {
    Aggregate(usize),
    Expression { expr: Expr, name: ColumnName },
}

#[derive(Default)]
pub(super) struct Program {
    pub(super) outputs: Vec<Output>,
    pub(super) hidden: Vec<usize>,
    pub(super) inputs: Option<super::shared::Inputs>,
}

/// The only new post-aggregate form admitted by the table route.
pub(super) fn wrapped_sum(item: &SelectItem) -> Option<(&FunctionCall, &FunctionCall)> {
    let function = match item {
        SelectItem::Function { function, .. } => function,
        SelectItem::Expr {
            expr: Expr::Function(function),
            ..
        } => function,
        _ => return None,
    };
    if !function.name.eq_ignore_ascii_case("coalesce")
        || function.is_distinct()
        || function.filter.is_some()
        || !function.order_by.is_empty()
    {
        return None;
    }
    let [Expr::Function(sum), default] = function.args.as_slice() else {
        return None;
    };
    if !sum.name.eq_ignore_ascii_case("sum") {
        return None;
    }
    let zero = match default {
        Expr::IntegerLiteral(0) => true,
        Expr::Cast {
            expr,
            data_type,
            identity: CastIdentity::Scalar,
            ..
        } => {
            matches!(expr.as_ref(), Expr::IntegerLiteral(0))
                && matches!(
                    data_type,
                    DataType::Extended(crate::types::extended::ExtendedType::Numeric(None))
                )
        }
        _ => false,
    };
    zero.then_some((function, sum))
}

fn field_type<'a>(expr: &Expr, schema: &'a CollectionSchema) -> Option<&'a DataType> {
    let Expr::Column(name) = expr else {
        return None;
    };
    let reference = crate::sql::ColumnIdentifierPath::parse(name).ok()?;
    if reference.is_qualified() {
        return None;
    }
    schema
        .fields
        .iter()
        .find(|field| reference.matches_field_name(&field.name))
        .map(|field| &field.data_type)
}

fn integer(expr: &Expr, schema: &CollectionSchema) -> Option<IntegerWidth> {
    IntegerWidth::from_data_type(field_type(expr, schema)?)
}

fn difference<'a>(expr: &'a Expr, schema: &CollectionSchema) -> Option<[&'a Expr; 2]> {
    let Expr::Binary {
        op:
            BinaryOp::Integer {
                operation: IntegerOperation::Sub,
                width,
            },
        left,
        right,
    } = expr
    else {
        return None;
    };
    (integer(left, schema)?.max(integer(right, schema)?) == *width).then_some([left, right])
}

fn canonical_date(text: &str) -> bool {
    cassie_core::types::temporal::canonical_date(text).is_ok_and(|canonical| canonical == text)
}

const fn comparison(op: &BinaryOp) -> bool {
    matches!(
        op,
        BinaryOp::Eq
            | BinaryOp::NotEq
            | BinaryOp::Lt
            | BinaryOp::Lte
            | BinaryOp::Gt
            | BinaryOp::Gte
    )
}

fn guard(expr: &Expr, schema: &CollectionSchema) -> bool {
    match expr {
        Expr::Column(_) => field_type(expr, schema) == Some(&DataType::Boolean),
        Expr::Not { expr } => guard(expr, schema),
        Expr::Binary {
            left,
            op: BinaryOp::And | BinaryOp::Or,
            right,
        } => guard(left, schema) && guard(right, schema),
        Expr::InList { expr, values, .. } => {
            field_type(expr, schema) == Some(&DataType::Text)
                && !values.is_empty()
                && values
                    .iter()
                    .all(|value| matches!(value, Expr::StringLiteral(_)))
        }
        Expr::Binary { left, op, right } => {
            let (column, literal) = if matches!(left.as_ref(), Expr::Column(_)) {
                (left, right)
            } else {
                (right, left)
            };
            match literal.as_ref() {
                Expr::IntegerLiteral(_) => integer(column, schema).is_some() && comparison(op),
                Expr::Cast {
                    expr,
                    data_type: DataType::Date,
                    identity: CastIdentity::Scalar,
                    ..
                } if field_type(column, schema) == Some(&DataType::Date) => {
                    comparison(op)
                        && matches!(expr.as_ref(), Expr::StringLiteral(text) if canonical_date(text))
                }
                Expr::StringLiteral(text)
                    if field_type(column, schema) == Some(&DataType::Date) =>
                {
                    comparison(op) && canonical_date(text)
                }
                Expr::StringLiteral(_) => {
                    field_type(column, schema) == Some(&DataType::Text)
                        && matches!(op, BinaryOp::Eq | BinaryOp::NotEq)
                }
                _ => false,
            }
        }
        _ => false,
    }
}

fn conditional<'a>(expr: &'a Expr, schema: &CollectionSchema) -> Option<(&'a Expr, &'a Expr)> {
    let Expr::Case {
        operand: None,
        branches,
        else_expr,
    } = expr
    else {
        return None;
    };
    let [(when, then)] = branches.as_slice() else {
        return None;
    };
    (guard(when, schema)
        && matches!(
            else_expr.as_deref(),
            None | Some(Expr::Null | Expr::IntegerLiteral(0))
        ))
    .then_some((when, then))
}

/// Proof for a zero-default sum and for a newly admitted difference.
pub(super) fn integer_sum(expr: &Expr, schema: &CollectionSchema) -> bool {
    if integer(expr, schema).is_some() || difference(expr, schema).is_some() {
        return true;
    }
    conditional(expr, schema).is_some_and(|(_, then)| {
        integer(then, schema).is_some() || difference(then, schema).is_some()
    })
}

/// Collect the proven operands only. Neither WHERE nor FILTER uses this rule.
pub(super) fn collect_difference(
    expr: &Expr,
    schema: &CollectionSchema,
    fields: &mut Vec<String>,
    memory: &mut QueryMemoryReservation,
) -> Result<bool, QueryError> {
    let (when, value) =
        conditional(expr, schema).map_or((None, expr), |(when, value)| (Some(when), value));
    let Some([left, right]) = difference(value, schema) else {
        return Ok(false);
    };
    if let Some(when) = when {
        if !predicate::collect_fields(when, schema, fields, memory)? {
            return Ok(false);
        }
    }
    Ok(predicate::collect_fields(left, schema, fields, memory)?
        && predicate::collect_fields(right, schema, fields, memory)?)
}

impl Program {
    pub(super) fn prepare_inputs<E: Borrow<Expr>>(
        &mut self,
        specs: &[super::Spec<E>],
        controls: &QueryExecutionControls,
    ) {
        self.inputs = Some(super::shared::Inputs::prepare(specs, controls));
    }

    /// Preserve user-visible names independently from the hidden aggregate keys.
    /// Both paths evaluate the original bound final expression, including casts.
    pub(super) fn bind_wrapper(
        &mut self,
        function: &FunctionCall,
        sum: &FunctionCall,
        item: &SelectItem,
        slot: usize,
        memory: &mut QueryMemoryReservation,
        controls: &QueryExecutionControls,
    ) -> Result<String, QueryError> {
        let mut scratch = add(size_of::<FunctionCall>(), function.name.len())?;
        for arg in &function.args {
            scratch = add(
                scratch,
                crate::sql::parse_analysis::expression_clone_bytes(arg, 0, controls)?,
            )?;
        }
        // The clone and rewritten expression overlap while the aggregate key
        // is built. Reserve both and its name before taking ownership.
        let label = match item {
            SelectItem::Expr { alias, .. } | SelectItem::Function { alias, .. } => {
                alias.as_deref().unwrap_or(function.name.as_str())
            }
            _ => unreachable!("wrapper is a function"),
        };
        memory.try_grow(add(mul(scratch, 3)?, ColumnName::text_bytes(label.len()))?)?;
        let expr = Expr::Function(Box::new(function.clone()));
        let name = crate::executor::execution::aggregate_signature(sum);
        self.hidden.push(slot);
        self.outputs.push(Output::Expression {
            expr: super::super::rewrite_aggregate_expr(&expr, &[]),
            name: label.into(),
        });
        Ok(name)
    }

    pub(super) fn finish(
        &self,
        env: &SourceExecutionEnv<'_>,
        states: impl ExactSizeIterator<Item = (ColumnName, State)>,
    ) -> Result<BatchRow, QueryError> {
        let mut names = Vec::with_capacity(states.len());
        let mut values = Vec::with_capacity(states.len());
        for (name, state) in states {
            names.push(name);
            values.push(state.finish()?);
        }
        let hidden = BatchRow::from_projected_values(
            self.hidden
                .iter()
                .map(|index| (names[*index].clone(), values[*index].clone()))
                .collect(),
        );
        let mut entries = Vec::with_capacity(self.outputs.len());
        for output in &self.outputs {
            entries.push(match output {
                Output::Aggregate(index) => (names[*index].clone(), values[*index].clone()),
                Output::Expression { expr, name } => {
                    let value = crate::executor::filter::evaluate_expr_value(
                        &hidden,
                        expr,
                        env.params,
                        None,
                        env.user_functions,
                        env.session,
                        None,
                    )?;
                    (name.clone(), value)
                }
            });
        }
        let bytes = entries.iter().try_fold(
            add(
                size_of::<BatchRow>(),
                mul(entries.len(), size_of::<(ColumnName, Value)>())?,
            )?,
            |bytes, (name, value)| {
                add(
                    bytes,
                    add(
                        ColumnName::text_bytes(name.len()),
                        value_clone_bytes(value)?,
                    )?,
                )
            },
        )?;
        let memory = Arc::new(env.controls.reserve_query_memory(bytes)?);
        Ok(BatchRow::from_projected_values(entries).with_query_memory(Some(memory)))
    }
}
