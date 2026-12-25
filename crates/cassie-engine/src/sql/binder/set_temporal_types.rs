//! `UNION`, `INTERSECT` and `EXCEPT` compare the rows of their inputs. A column
//! that is a date in one input and a `timestamp` or `timestamptz` in another
//! becomes the later of these types in every input, in the time zone of the
//! session, as in `PostgreSQL`.

use crate::sql::ast::{CastIdentity, Expr, SelectItem, SelectStatement};
use crate::types::extended::ExtendedType;
use crate::types::{DataType, FieldSchema};
use cassie_runtime::CassieError;

use super::super::{BindingContext, Catalog, CteScope};
use super::operand_fields;

/// The date and timestamp types, each of which `PostgreSQL` converts to a
/// later one.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Instant {
    Date,
    Timestamp,
    TimestampTz,
}

/// What the columns of an input are read with.
#[derive(Clone, Copy)]
struct Inputs<'a, 'scope> {
    catalog: &'a Catalog,
    context: &'a BindingContext,
    scope: &'a CteScope<'scope>,
}

/// Casts the columns of the inputs of `select` that need a later type.
///
/// # Errors
///
/// Returns the error of a `*` that cannot be spelled out.
pub(in crate::sql::binder) fn convert(
    select: &mut SelectStatement,
    catalog: &Catalog,
    context: &BindingContext,
    scope: &CteScope<'_>,
) -> Result<(), CassieError> {
    let Some(set) = &select.set else {
        return Ok(());
    };
    let inputs = Inputs {
        catalog,
        context,
        scope,
    };
    let mut first = select.clone();
    first.set = None;
    let (Ok(left), Ok(right)) = (
        operand_fields(&first, catalog, context, scope),
        operand_fields(&set.right, catalog, context, scope),
    ) else {
        return Ok(());
    };
    let targets = left
        .iter()
        .zip(&right)
        .enumerate()
        .filter_map(|(column, (left, right))| {
            match (instant(&left.data_type), instant(&right.data_type)) {
                (Some(left), Some(right)) if left != right => Some((column, left.max(right))),
                (Some(kind), None) if right.data_type == DataType::Null => Some((column, kind)),
                (None, Some(kind)) if left.data_type == DataType::Null => Some((column, kind)),
                _ => None,
            }
        })
        .collect::<Vec<_>>();
    if targets.is_empty() {
        return Ok(());
    }
    convert_chain(select, &targets, inputs)
}

/// Converts the named columns of `operand` and of every input after it.
fn convert_chain(
    operand: &mut SelectStatement,
    targets: &[(usize, Instant)],
    inputs: Inputs<'_, '_>,
) -> Result<(), CassieError> {
    let rest = operand.set.take();
    let converted = convert_operand(operand, targets, inputs);
    operand.set = rest;
    converted?;
    match &mut operand.set {
        Some(set) => convert_chain(&mut set.right, targets, inputs),
        None => Ok(()),
    }
}

fn convert_operand(
    operand: &mut SelectStatement,
    targets: &[(usize, Instant)],
    inputs: Inputs<'_, '_>,
) -> Result<(), CassieError> {
    let Ok(fields) = operand_fields(operand, inputs.catalog, inputs.context, inputs.scope) else {
        return Ok(());
    };
    let earlier = targets
        .iter()
        .filter(|(column, target)| {
            fields.get(*column).is_some_and(|field| {
                field.data_type == DataType::Null
                    || instant(&field.data_type).is_some_and(|own| own < *target)
            })
        })
        .collect::<Vec<_>>();
    if earlier.is_empty() {
        return Ok(());
    }
    super::super::aliases::expand_star(operand, inputs.catalog, inputs.scope)?;
    if operand.projection.len() != fields.len() {
        return Ok(());
    }
    for (column, target) in earlier {
        cast_item(&mut operand.projection[*column], &fields[*column], *target);
    }
    Ok(())
}

fn cast_item(item: &mut SelectItem, field: &FieldSchema, target: Instant) {
    let expression = match std::mem::replace(item, SelectItem::Wildcard) {
        SelectItem::Column { name, .. } => Expr::Column(name),
        SelectItem::Expr { expr, .. } => expr,
        SelectItem::Function { function, .. } => Expr::Function(Box::new(function)),
        other => {
            *item = other;
            return;
        }
    };
    let data_type = match target {
        Instant::Date => DataType::Date,
        Instant::Timestamp => DataType::Timestamp,
        Instant::TimestampTz => DataType::Extended(ExtendedType::TimestampTz { precision: None }),
    };
    *item = SelectItem::Expr {
        expr: Expr::Cast {
            expr: Box::new(expression),
            data_type,
            source_type: Some(field.data_type.clone()),
            identity: CastIdentity::Scalar,
        },
        alias: Some(field.name.clone()),
    };
}

fn instant(data_type: &DataType) -> Option<Instant> {
    match data_type.flattened() {
        DataType::Date | DataType::Extended(ExtendedType::Date) => Some(Instant::Date),
        DataType::Timestamp | DataType::Extended(ExtendedType::Timestamp { .. }) => {
            Some(Instant::Timestamp)
        }
        DataType::Extended(ExtendedType::TimestampTz { .. }) => Some(Instant::TimestampTz),
        _ => None,
    }
}
