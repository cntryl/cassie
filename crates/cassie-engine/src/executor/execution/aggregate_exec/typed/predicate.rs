//! Finite native predicates feed admitted typed aggregate selections.
use super::{PreparedSpecs, QueryError};
use crate::app::CassieSession;
use crate::catalog::FunctionMeta;
use crate::executor::execution::ExecutionBreakdownDurations;
use crate::executor::operator::{Demand, Operator};
use crate::executor::scan::field_data_type;
use crate::executor::typed_batch::{capability, TypedBatch};
use crate::sql::ast::{BinaryOp, CastIdentity, Expr};
use crate::types::extended::ExtendedType;
use crate::types::{ColumnName, DataType, Value};
use cassie_catalog::CollectionSchema;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::memory::retained::{add, mul};
use std::mem::size_of;
use std::ops::ControlFlow;
use std::sync::Arc;

/// What a statement's filters evaluate under, as a plain SELECT's do: its
/// parameters, its session and the routines it can call.
#[derive(Clone, Copy)]
pub(super) struct Scope<'a> {
    pub(super) params: &'a [Value],
    pub(super) session: Option<&'a CassieSession>,
    pub(super) functions: &'a std::collections::HashMap<String, FunctionMeta>,
    /// The settings of the columns that the filters search.
    pub(super) search: Option<&'a crate::executor::filter::SearchContext>,
}

struct Folded {
    expression: Expr,
    parameters: Vec<Value>,
    _memory: cassie_runtime::controls::QueryMemoryReservation,
}

type FoldedPredicates = std::collections::HashMap<String, Arc<Folded>>;

pub(super) fn prepare(
    expression: Option<&Expr>,
    schema: &CollectionSchema,
    params: &[Value],
    prepared: &mut PreparedSpecs,
) -> Result<bool, QueryError> {
    let Some(expression) = expression else {
        return Ok(true);
    };
    if !collect(expression, schema, params, prepared)? {
        return Ok(false);
    }
    prepared.memory.try_grow(mul(
        prepared.fields.len(),
        size_of::<(ColumnName, DataType)>(),
    )?)?;
    let mut typed_schema = Vec::with_capacity(prepared.fields.len());
    for name in &prepared.fields {
        let Some(field) = schema.fields.iter().find(|field| {
            crate::sql::ColumnIdentifierPath::matches_stored_field(name, &field.name)
        }) else {
            return Ok(false);
        };
        prepared.memory.try_grow(name.len())?;
        typed_schema.push((name.into(), field.data_type.clone()));
    }
    Ok(capability::expression(expression, &typed_schema, params)
        != capability::Capability::ExistingUnsupported)
}
fn collect(
    expression: &Expr,
    schema: &CollectionSchema,
    params: &[Value],
    prepared: &mut PreparedSpecs,
) -> Result<bool, QueryError> {
    if contains_between(expression).is_break() {
        return collect_between_where_fields(
            expression,
            schema,
            params,
            &mut prepared.fields,
            &mut prepared.memory,
        );
    }
    collect_filter_fields(
        expression,
        schema,
        &mut prepared.fields,
        &mut prepared.memory,
    )
}

/// Field collection for the WHERE tree alone: integer arithmetic may sit
/// inside its comparisons, which aggregate arguments still decline.
fn collect_filter_fields(
    expression: &Expr,
    schema: &CollectionSchema,
    fields: &mut Vec<String>,
    memory: &mut cassie_runtime::controls::QueryMemoryReservation,
) -> Result<bool, QueryError> {
    match expression {
        Expr::Binary { left, op, right }
            if is_comparison(op)
                || matches!(
                    op,
                    BinaryOp::And
                        | BinaryOp::Or
                        | BinaryOp::Add
                        | BinaryOp::Sub
                        | BinaryOp::Mul
                        | BinaryOp::Div
                        | BinaryOp::Modulo
                        | BinaryOp::Integer { .. }
                ) =>
        {
            Ok(collect_filter_fields(left, schema, fields, memory)?
                && collect_filter_fields(right, schema, fields, memory)?)
        }
        _ => collect_fields(expression, schema, fields, memory),
    }
}

fn contains_between(expression: &Expr) -> ControlFlow<()> {
    if matches!(expression, Expr::Between { .. }) {
        return ControlFlow::Break(());
    }
    expression.try_for_each_child(contains_between)
}

// Only the aggregate WHERE path opts into BETWEEN. Every branch of a newly
// eligible tree must stay within the simple predicate domain, including
// siblings of BETWEEN.
fn collect_between_where_fields(
    expression: &Expr,
    schema: &CollectionSchema,
    params: &[Value],
    fields: &mut Vec<String>,
    memory: &mut cassie_runtime::controls::QueryMemoryReservation,
) -> Result<bool, QueryError> {
    let kind = |expr: &Expr| simple_operand(expr, schema, params);
    match expression {
        Expr::Between {
            expr, low, high, ..
        } => {
            let Some(value) = kind(expr) else {
                return Ok(false);
            };
            if ![low, high]
                .into_iter()
                .all(|bound| kind(bound).is_some_and(|bound| value.comparable(bound)))
            {
                return Ok(false);
            }
            Ok(collect_fields(expr, schema, fields, memory)?
                && collect_fields(low, schema, fields, memory)?
                && collect_fields(high, schema, fields, memory)?)
        }
        Expr::Binary {
            left,
            op: BinaryOp::And | BinaryOp::Or,
            right,
        } => Ok(
            collect_between_where_fields(left, schema, params, fields, memory)?
                && collect_between_where_fields(right, schema, params, fields, memory)?,
        ),
        Expr::IsNull { expr, .. } | Expr::TruthTest { expr, .. } | Expr::Not { expr } => {
            collect_between_where_fields(expr, schema, params, fields, memory)
        }
        Expr::InList { expr, values, .. } => {
            if !list_members_are_literals(values) || kind(expr) != Some(SimpleOperand::Scalar) {
                return Ok(false);
            }
            collect_fields(expression, schema, fields, memory)
        }
        Expr::Binary { left, op, right } => {
            let comparison = is_comparison(op);
            let operand = |expr: &Expr| {
                if comparison {
                    simple_comparison_operand(expr, schema, params)
                } else {
                    kind(expr)
                }
            };
            if operand(left)
                .zip(operand(right))
                .is_some_and(|(left, right)| left.comparable(right))
            {
                collect_fields(expression, schema, fields, memory)
            } else {
                Ok(false)
            }
        }
        _ if kind(expression).is_some() => collect_fields(expression, schema, fields, memory),
        _ => Ok(false),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SimpleOperand {
    Date,
    Time,
    Timestamp,
    TimestampTz,
    Scalar,
    Null,
}

impl SimpleOperand {
    fn temporal(data_type: &DataType) -> Option<Self> {
        match data_type {
            DataType::Time | DataType::Extended(ExtendedType::Time { .. }) => Some(Self::Time),
            DataType::Timestamp | DataType::Extended(ExtendedType::Timestamp { .. }) => {
                Some(Self::Timestamp)
            }
            DataType::Extended(ExtendedType::TimestampTz { .. }) => Some(Self::TimestampTz),
            _ => None,
        }
    }

    fn comparable(self, other: Self) -> bool {
        // A mixed temporal range can need session-dependent promotion.
        self == other || self == Self::Null || other == Self::Null
    }
}

fn simple_operand(
    expression: &Expr,
    schema: &CollectionSchema,
    params: &[Value],
) -> Option<SimpleOperand> {
    use SimpleOperand::{Date, Null, Scalar};
    match expression {
        Expr::Column(name) => match field_data_type(Some(schema), name)? {
            DataType::Date | DataType::Extended(ExtendedType::Date) => Some(Date),
            DataType::Null => Some(Null),
            DataType::SmallInt
            | DataType::Int
            | DataType::BigInt
            | DataType::Float
            | DataType::Boolean
            | DataType::Name
            | DataType::Text
            | DataType::Char { .. }
            | DataType::Varchar { .. }
            | DataType::Uuid
            | DataType::Extended(ExtendedType::Real | ExtendedType::Numeric(_)) => Some(Scalar),
            other => SimpleOperand::temporal(other),
        },
        Expr::Param(index) => match params.get(*index) {
            Some(Value::Typed(value)) => match value.kind() {
                Some(ExtendedType::Date) => Some(Date),
                Some(ExtendedType::Real | ExtendedType::Numeric(_)) => Some(Scalar),
                Some(other) => SimpleOperand::temporal(&DataType::Extended(other)),
                None => None,
            },
            Some(Value::Int64(_) | Value::Float64(_) | Value::String(_) | Value::Bool(_)) => {
                Some(Scalar)
            }
            Some(Value::Null) | None => Some(Null),
            _ => None,
        },
        Expr::IntegerLiteral(_)
        | Expr::NumberLiteral(_)
        | Expr::StringLiteral(_)
        | Expr::BoolLiteral(_) => Some(Scalar),
        Expr::Null => Some(Null),
        // Keep the cast in the predicate. The scalar evaluator parses the
        // original literal with its session and preserves short-circuiting.
        Expr::Cast {
            expr,
            data_type,
            source_type: None,
            identity: CastIdentity::Scalar,
        } => {
            let Expr::StringLiteral(text) = expr.as_ref() else {
                return None;
            };
            if *data_type == DataType::Date
                && text.len() == 10
                && crate::types::temporal::canonical_date(text)
                    .is_ok_and(|canonical| canonical == *text)
            {
                return Some(Date);
            }
            SimpleOperand::temporal(data_type)
        }
        _ => None,
    }
}

fn simple_comparison_operand(
    expression: &Expr,
    schema: &CollectionSchema,
    params: &[Value],
) -> Option<SimpleOperand> {
    // This exception is for a comparison beside BETWEEN. Its bounds and
    // subject still use the same simple operands as before.
    match expression {
        Expr::Cast {
            expr,
            data_type: DataType::Uuid,
            source_type: None,
            identity: CastIdentity::Scalar,
        } if matches!(expr.as_ref(), Expr::StringLiteral(text)
            if crate::types::uuid_text::parse(text).is_some()) =>
        {
            Some(SimpleOperand::Scalar)
        }
        _ => simple_operand(expression, schema, params),
    }
}

/// The members of an IN list that the typed kernels can probe: integer and
/// text literals, which compare without a cast.
fn list_members_are_literals(values: &[Expr]) -> bool {
    values
        .iter()
        .all(|value| matches!(value, Expr::IntegerLiteral(_) | Expr::StringLiteral(_)))
}

const fn is_comparison(op: &BinaryOp) -> bool {
    matches!(
        op,
        BinaryOp::Eq
            | BinaryOp::NotEq
            | BinaryOp::IsDistinctFrom
            | BinaryOp::IsNotDistinctFrom
            | BinaryOp::Lt
            | BinaryOp::Lte
            | BinaryOp::Gt
            | BinaryOp::Gte
    )
}

pub(super) fn collect_fields(
    expression: &Expr,
    schema: &CollectionSchema,
    fields: &mut Vec<String>,
    memory: &mut cassie_runtime::controls::QueryMemoryReservation,
) -> Result<bool, QueryError> {
    match expression {
        Expr::Column(name) => {
            let Ok(reference) = crate::sql::ColumnIdentifierPath::parse(name) else {
                return Ok(false);
            };
            if reference.is_qualified() {
                return Ok(false);
            }
            if !schema
                .fields
                .iter()
                .any(|field| reference.matches_field_name(&field.name))
            {
                return Ok(false);
            }
            if !fields.contains(name) {
                memory.try_grow(add(size_of::<String>(), name.len())?)?;
                fields.reserve_exact(1);
                fields.push(name.clone());
            }
            Ok(true)
        }
        Expr::IntegerLiteral(_)
        | Expr::NumberLiteral(_)
        | Expr::StringLiteral(_)
        | Expr::BoolLiteral(_)
        | Expr::Param(_)
        | Expr::Null => Ok(true),
        Expr::Function(call) => {
            for argument in &call.args {
                if !collect_fields(argument, schema, fields, memory)? {
                    return Ok(false);
                }
            }
            if let Some(filter) = call.filter.as_deref() {
                if !collect_fields(filter, schema, fields, memory)? {
                    return Ok(false);
                }
            }
            for order in &call.order_by {
                if !collect_fields(&order.expr, schema, fields, memory)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        Expr::Cast { expr, .. }
        | Expr::Collate { expr, .. }
        | Expr::UnaryNumeric { expr, .. }
        | Expr::IntegerNegate { expr, .. } => collect_fields(expr, schema, fields, memory),
        Expr::Case {
            operand,
            branches,
            else_expr,
        } => {
            if let Some(operand) = operand.as_deref() {
                if !collect_fields(operand, schema, fields, memory)? {
                    return Ok(false);
                }
            }
            for (condition, result) in branches {
                if !collect_fields(condition, schema, fields, memory)?
                    || !collect_fields(result, schema, fields, memory)?
                {
                    return Ok(false);
                }
            }
            if let Some(otherwise) = else_expr.as_deref() {
                return collect_fields(otherwise, schema, fields, memory);
            }
            Ok(true)
        }
        Expr::IsNull { expr, .. } | Expr::TruthTest { expr, .. } | Expr::Not { expr } => {
            collect_fields(expr, schema, fields, memory)
        }
        Expr::Binary { left, op, right }
            if is_comparison(op) || matches!(op, BinaryOp::And | BinaryOp::Or) =>
        {
            Ok(collect_fields(left, schema, fields, memory)?
                && collect_fields(right, schema, fields, memory)?)
        }
        Expr::InList { expr, values, .. } => {
            Ok(list_members_are_literals(values) && collect_fields(expr, schema, fields, memory)?)
        }
        _ => Ok(false),
    }
}
/// The aggregate's WHERE filter as an operator over its input, with the
/// predicate's parameters folded once per query.
pub(super) struct WhereFilter<'a, I> {
    input: I,
    expression: Option<&'a Expr>,
    scope: Scope<'a>,
    controls: &'a QueryExecutionControls,
}

impl<'a, I: Operator> WhereFilter<'a, I> {
    pub(super) fn new(
        input: I,
        expression: Option<&'a Expr>,
        scope: Scope<'a>,
        controls: &'a QueryExecutionControls,
    ) -> Self {
        Self {
            input,
            expression,
            scope,
            controls,
        }
    }
}

impl<I: Operator> Operator for WhereFilter<'_, I> {
    fn next_batch(&mut self, demand: Demand) -> Result<Option<TypedBatch>, QueryError> {
        self.input
            .next_batch(demand)?
            .map(|batch| apply(batch, self.expression, self.scope, self.controls))
            .transpose()
    }

    fn add_breakdown(&self, breakdown: &mut ExecutionBreakdownDurations) {
        self.input.add_breakdown(breakdown);
    }

    fn source_rows(&self) -> usize {
        self.input.source_rows()
    }
}

pub(super) fn apply(
    batch: TypedBatch,
    expression: Option<&Expr>,
    scope: Scope<'_>,
    controls: &QueryExecutionControls,
) -> Result<TypedBatch, QueryError> {
    let input = batch.len();
    let selected = match expression {
        Some(expression) => filter_batch(&batch, expression, scope, controls)?,
        None => batch,
    };
    controls
        .statement_work()
        .record_typed_filter(input, selected.len());
    Ok(selected)
}

pub(super) fn filter_batch(
    batch: &TypedBatch,
    expression: &Expr,
    scope: Scope<'_>,
    controls: &QueryExecutionControls,
) -> Result<TypedBatch, QueryError> {
    let folded = folded(expression, scope.params, controls)?;
    batch.filter_searching(
        controls,
        &folded.expression,
        &folded.parameters,
        scope.functions,
        scope.session,
        scope.search,
    )
}

fn folded(
    expression: &Expr,
    params: &[Value],
    controls: &QueryExecutionControls,
) -> Result<Arc<Folded>, QueryError> {
    let key = serde_json::to_string(&(expression, params))
        .map_err(|error| QueryError::General(format!("predicate cache key: {error}")))?;
    if let Some(found) = controls.with_typed_predicate_state(|slot| {
        slot.as_ref()
            .and_then(|state| state.downcast_ref::<FoldedPredicates>())
            .and_then(|cache| cache.get(&key))
            .cloned()
    }) {
        return Ok(found);
    }
    let mut folded_expression = expression.clone();
    let mut parameters = params.to_vec();
    let mut memory = controls.reserve_query_memory(0)?;
    fold_expression(
        &mut folded_expression,
        &mut parameters,
        controls,
        &mut memory,
    )?;
    let folded = Arc::new(Folded {
        expression: folded_expression,
        parameters,
        _memory: memory,
    });
    controls.with_typed_predicate_state(|slot| {
        if slot.is_none() {
            *slot = Some(Box::<FoldedPredicates>::default());
        }
        slot.as_mut()
            .and_then(|state| state.downcast_mut::<FoldedPredicates>())
            .expect("typed predicate cache")
            .insert(key, Arc::clone(&folded));
    });
    Ok(folded)
}

fn fold_expression(
    expression: &mut Expr,
    parameters: &mut Vec<Value>,
    controls: &QueryExecutionControls,
    memory: &mut cassie_runtime::controls::QueryMemoryReservation,
) -> Result<bool, QueryError> {
    if matches!(expression, Expr::Between { .. }) {
        // Preserve operand evaluation order in the bounded scalar evaluator.
        return Ok(true);
    }
    let mut contains_between = false;
    expression.try_visit_children_mut(|child| {
        contains_between |= fold_expression(child, parameters, controls, memory)?;
        Ok::<_, QueryError>(())
    })?;
    if contains_between {
        return Ok(true);
    }
    let (constant, reservation) =
        crate::executor::filter::constant_scalar_with_parameters(expression, parameters, controls)?;
    memory.absorb(reservation);
    let constant = if constant.is_some() {
        constant
    } else {
        hash_constant(expression, parameters)?
    };
    if let Some(constant) = constant {
        let index = parameters.len();
        parameters.push(constant.into_value());
        *expression = Expr::Param(index);
    }
    Ok(false)
}

fn hash_constant(
    expression: &Expr,
    parameters: &[Value],
) -> Result<Option<crate::executor::filter::ScalarValue>, QueryError> {
    let Expr::Function(function) = expression else {
        return Ok(None);
    };
    let name = function
        .name
        .strip_prefix("pg_catalog.")
        .unwrap_or(&function.name)
        .to_ascii_lowercase();
    if !matches!(
        name.as_str(),
        "md5"
            | "crc32"
            | "crc32c"
            | "hashtext"
            | "hashtextextended"
            | "uuid_extract_version"
            | "uuid_extract_timestamp"
    ) {
        return Ok(None);
    }
    let constant_argument = |argument: &Expr| {
        matches!(
            argument,
            Expr::Param(_)
                | Expr::IntegerLiteral(_)
                | Expr::NumberLiteral(_)
                | Expr::NumericLiteral(_)
                | Expr::StringLiteral(_)
                | Expr::BoolLiteral(_)
                | Expr::Null
        )
    };
    if !function.args.iter().all(constant_argument) {
        return Ok(None);
    }
    let value = crate::executor::filter::evaluate_expr_value(
        &crate::executor::batch::BatchRow::new(Vec::new()),
        expression,
        parameters,
        None,
        &std::collections::HashMap::new(),
        None,
        None,
    )?;
    Ok(Some(crate::executor::filter::scalar_from_value(&value)))
}

#[cfg(test)]
#[path = "where_filter_tests.rs"]
mod where_filter_tests;
