//! The casts that convert the elements of date and time arrays.
//!
//! An element of a `timestamp` array does not say that it has no time zone, so
//! the cast that converts it needs the type of the expression. It is added here,
//! where `PostgreSQL` adds it: on assignment, and where an operator or a
//! function joins arrays and values of two of these types.

use super::coalesce_results::ResultTypes;
use crate::executor::filter::temporal::arrays;
use crate::sql::ast::{CastIdentity, Expr, FunctionCall, QuerySource, SelectItem};
use crate::types::{DataType, FieldSchema};

/// Casts a value assigned to a column of `target` when it is an array of another
/// date or time type.
pub(super) fn assignment(expression: &mut Expr, types: &ResultTypes, target: &DataType) {
    if arrays::element(target).and_then(arrays::kind).is_none() {
        return;
    }
    let Some(source) = types
        .expression_type(expression)
        .filter(|source| arrays::converts(source, target))
    else {
        return;
    };
    cast(expression, target.flattened().clone(), source);
}

/// [`assignment`] for a selected column or function, which is not an expression
/// yet.
pub(super) fn selected(item: &mut SelectItem, types: &ResultTypes, target: &DataType) {
    let (mut expression, alias) = match item {
        SelectItem::Column { name, alias } => (
            Expr::Column(name.clone()),
            alias.clone().unwrap_or_else(|| name.clone()),
        ),
        SelectItem::Function { function, alias } => (
            Expr::Function(Box::new(function.clone())),
            alias.clone().unwrap_or_else(|| function.name.clone()),
        ),
        _ => return,
    };
    assignment(&mut expression, types, target);
    if matches!(expression, Expr::Cast { .. }) {
        *item = SelectItem::Expr {
            expr: expression,
            alias: Some(alias),
        };
    }
}

/// Writes `*` out as its columns when one of them is an array that is converted,
/// so that the cast can be written around it. `targets` are the types that the
/// selected values are assigned to, in order. The columns of a join stay, since
/// their names alone may not tell them apart.
pub(super) fn wildcard(
    projection: &mut Vec<SelectItem>,
    source: &QuerySource,
    fields: &[FieldSchema],
    targets: &[Option<&DataType>],
) {
    if matches!(source, QuerySource::Join { .. }) {
        return;
    }
    let mut index = 0;
    let mut written = Vec::with_capacity(projection.len());
    for item in projection.drain(..) {
        if !matches!(item, SelectItem::Wildcard) {
            index += 1;
            written.push(item);
            continue;
        }
        let converted = fields
            .iter()
            .zip(targets.iter().skip(index))
            .any(|(field, target)| {
                target.is_some_and(|target| arrays::converts(&field.data_type, target))
            });
        index += fields.len();
        if converted {
            written.extend(fields.iter().map(|field| SelectItem::Column {
                name: field.name.clone(),
                alias: None,
            }));
        } else {
            written.push(item);
        }
    }
    *projection = written;
}

/// The array type that `||` or an array function joins `kinds` in. It is `array`
/// unless one of them has a type of date or time that wins over its own.
pub(super) fn joined<'a>(
    array: &DataType,
    kinds: impl IntoIterator<Item = &'a DataType>,
) -> DataType {
    let Some(own) = arrays::element(array).and_then(arrays::kind) else {
        return array.clone();
    };
    let common = kinds
        .into_iter()
        .filter_map(|kind| arrays::kind(arrays::element(kind).unwrap_or(kind)))
        .fold(own, |common, kind| {
            arrays::common(common, kind).unwrap_or(common)
        });
    if common == own {
        array.clone()
    } else {
        DataType::Array(Box::new(arrays::declared(common)))
    }
}

/// Casts an operand of type `kind` to go into `array` when it has another date
/// or time type than the elements. Returns whether it did.
pub(super) fn fit(expression: &mut Expr, kind: Option<&DataType>, array: &DataType) -> bool {
    let (Some(kind), Some(element)) = (kind, arrays::element(array)) else {
        return false;
    };
    let (own, target) = match arrays::element(kind) {
        Some(own) => (own, array),
        None => (kind, element),
    };
    let differs = arrays::kind(own)
        .zip(arrays::kind(element))
        .is_some_and(|(own, joined)| own != joined && arrays::common(own, joined).is_some());
    if differs {
        cast(expression, target.clone(), kind.clone());
    }
    differs
}

/// Converts the arguments of `array_append`, `array_prepend` and `array_cat`.
pub(super) fn function(function: &mut FunctionCall, types: &ResultTypes) {
    let name = function.name.rsplit('.').next().unwrap_or(&function.name);
    let joins = ["array_append", "array_prepend", "array_cat"]
        .iter()
        .any(|joining| name.eq_ignore_ascii_case(joining));
    if !joins {
        return;
    }
    let kinds = function
        .args
        .iter()
        .map(|argument| types.expression_type(argument))
        .collect::<Vec<_>>();
    let Some(array) = kinds
        .iter()
        .flatten()
        .find(|kind| arrays::element(kind).is_some())
    else {
        return;
    };
    let array = joined(array, kinds.iter().flatten());
    for (argument, kind) in function.args.iter_mut().zip(&kinds) {
        fit(argument, kind.as_ref(), &array);
    }
}

fn cast(expression: &mut Expr, data_type: DataType, source_type: DataType) {
    *expression = Expr::Cast {
        expr: Box::new(std::mem::replace(expression, Expr::Null)),
        data_type,
        source_type: Some(source_type),
        identity: CastIdentity::Scalar,
    };
}
