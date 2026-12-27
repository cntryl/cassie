//! Typed values of two categories, such as `integer` and `text`, have no
//! comparison operator in PostgreSQL. Untyped literals can take the other
//! operand's type instead.
use super::{validate_expression, validate_nested_statement, ResultTypes};
use super::{BindingContext, Catalog, DataType, Expr, SelectItem};
use crate::sql::ast::{BinaryOp, QueryStatement, SubqueryExpr, SubqueryKind};
use crate::types::extended::ExtendedType;
use cassie_runtime::{CassieError, DiagnosticError};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Category {
    Boolean,
    Number,
    Text,
    Time,
    TimeTz,
    Timestamp,
    Interval,
    Uuid,
    Bytea,
    Json,
    Array,
}

/// `None` for a type whose comparisons are decided elsewhere.
fn category(data_type: &DataType) -> Option<Category> {
    match data_type {
        DataType::Boolean => Some(Category::Boolean),
        DataType::SmallInt
        | DataType::Int
        | DataType::BigInt
        | DataType::Float
        | DataType::Extended(ExtendedType::Numeric(_) | ExtendedType::Real) => {
            Some(Category::Number)
        }
        DataType::Text | DataType::Varchar { .. } | DataType::Char { .. } => Some(Category::Text),
        DataType::Date
        | DataType::Timestamp
        | DataType::Extended(
            ExtendedType::Date | ExtendedType::Timestamp { .. } | ExtendedType::TimestampTz { .. },
        ) => Some(Category::Timestamp),
        DataType::Time | DataType::Extended(ExtendedType::Time { .. }) => Some(Category::Time),
        DataType::Extended(ExtendedType::TimeTz { .. }) => Some(Category::TimeTz),
        DataType::Extended(ExtendedType::Interval { .. }) => Some(Category::Interval),
        DataType::Uuid => Some(Category::Uuid),
        DataType::Bytea => Some(Category::Bytea),
        DataType::Json | DataType::Jsonb => Some(Category::Json),
        DataType::Array(_) => Some(Category::Array),
        _ => None,
    }
}

const fn symbol(op: &BinaryOp) -> &'static str {
    match op {
        BinaryOp::NotEq => "<>",
        BinaryOp::Lt => "<",
        BinaryOp::Lte => "<=",
        BinaryOp::Gt => ">",
        BinaryOp::Gte => ">=",
        _ => "=",
    }
}

fn require_operator(
    symbol: &str,
    left: Option<&DataType>,
    right: Option<&DataType>,
) -> Result<(), CassieError> {
    let (Some(left), Some(right)) = (left, right) else {
        return Ok(());
    };
    let (Some(own), Some(other)) = (category(left), category(right)) else {
        return Ok(());
    };
    if own == other
        || matches!(
            (own, other),
            (Category::Time, Category::TimeTz | Category::Interval)
                | (Category::TimeTz | Category::Interval, Category::Time)
        )
    {
        return Ok(());
    }
    let name = super::super::values::pg_name;
    Err(DiagnosticError::new(
        "42883",
        format!(
            "operator does not exist: {} {symbol} {}",
            name(left),
            name(right)
        ),
    )
    .into())
}

fn operator_type(expr: &Expr, types: &ResultTypes) -> Option<DataType> {
    if matches!(expr, Expr::StringLiteral(_) | Expr::Null) || awaits_parameter(expr, types) {
        return None;
    }
    types
        .expression_type(expr)
        .filter(|data_type| !matches!(data_type, DataType::Null))
}

/// Whether `expr` calculates with, or chooses, a parameter whose type is not
/// known yet, so that its own type is not known either.
fn awaits_parameter(expr: &Expr, types: &ResultTypes) -> bool {
    let is_open = |operand: &Expr| {
        matches!(operand, Expr::Param(_))
            && matches!(types.expression_type(operand), None | Some(DataType::Null))
            || awaits_parameter(operand, types)
    };
    match expr {
        Expr::Binary { left, right, .. } => is_open(left) || is_open(right),
        Expr::Function(function)
            if function.name.eq_ignore_ascii_case("coalesce")
                || cassie_binder::conditional::is_conditional(&function.name) =>
        {
            function.args.iter().any(is_open)
        }
        _ => false,
    }
}

/// Checks the comparison `op` when both operands have known SQL types.
///
/// # Errors
/// Returns `42883` when PostgreSQL has no such operator.
pub(super) fn validate_columns(
    left: &Expr,
    op: &BinaryOp,
    right: &Expr,
    types: &ResultTypes,
) -> Result<(), CassieError> {
    require_operator(
        symbol(op),
        operator_type(left, types).as_ref(),
        operator_type(right, types).as_ref(),
    )
}

/// A text array cannot supply values of another type to an ANY or ALL comparison.
/// During initial binding an unresolved parameter can also look like text in
/// an array constructor, so wait for the concrete parameter types in that case.
pub(super) fn validate_quantified(
    left: &Expr,
    op: &BinaryOp,
    right: &Expr,
    types: &ResultTypes,
) -> Result<(), CassieError> {
    let BinaryOp::Quantified { comparison, .. } = op else {
        return Ok(());
    };
    let Some(value) = operator_type(left, types) else {
        return Ok(());
    };
    if matches!(category(value.flattened()), None | Some(Category::Text)) {
        return Ok(());
    }
    let Some(DataType::Array(element)) = types.expression_type(right) else {
        return Ok(());
    };
    if category(element.flattened()) != Some(Category::Text) {
        return Ok(());
    }
    if let Expr::Function(function) = right {
        if function.args.iter().any(|argument| {
            matches!(argument, Expr::Param(_))
                && matches!(types.expression_type(argument), None | Some(DataType::Null))
        }) {
            return Ok(());
        }
    }
    require_operator(
        symbol(comparison),
        Some(value.flattened()),
        Some(element.flattened()),
    )
}

/// The types of the columns that `item` of a bound select list returns, `None`
/// for a `*`.
fn output_type(item: &SelectItem, types: &ResultTypes) -> Option<DataType> {
    match item {
        SelectItem::Column { name, .. } => types.expression_type(&Expr::Column(name.clone())),
        SelectItem::Expr { expr, .. } if !matches!(expr, Expr::Param(_) | Expr::Null) => {
            types.expression_type(expr)
        }
        _ => None,
    }
}

pub(super) fn validate_sublink(
    subquery: &mut SubqueryExpr,
    types: &ResultTypes,
    catalog: &Catalog,
    context: &BindingContext,
) -> Result<(), CassieError> {
    for operand in subquery.operands_mut() {
        validate_expression(operand, types, catalog, context)?;
    }
    let Some(inner) =
        validate_nested_statement(&mut subquery.query, types, true, catalog, context)?
    else {
        return Ok(());
    };
    let (left, symbol) = match &subquery.kind {
        SubqueryKind::Quantified { left, op, .. } => (left, symbol(op)),
        SubqueryKind::Row { left, op } => (left, op.symbol()),
        SubqueryKind::Scalar | SubqueryKind::Array => return Ok(()),
    };
    let QueryStatement::Select(select) = &subquery.query.statement else {
        return Ok(());
    };
    let is_star = |item: &SelectItem| match item {
        SelectItem::Wildcard => true,
        SelectItem::Column { name, .. } => {
            crate::sql::ColumnIdentifierPath::is_qualified_wildcard(name)
        }
        _ => false,
    };
    if select.set.is_some() || select.projection.iter().any(is_star) {
        return Ok(());
    }
    for (operand, item) in left.iter().zip(&select.projection) {
        require_operator(
            symbol,
            operator_type(operand, types).as_ref(),
            output_type(item, &inner).as_ref(),
        )?;
    }
    Ok(())
}
