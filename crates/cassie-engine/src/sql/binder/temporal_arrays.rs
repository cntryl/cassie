//! The casts that read and convert the elements of date and time arrays.
//!
//! An element of a `timestamp` array does not say that it has no time zone, so
//! the cast that converts it needs the type of the expression. It is added here,
//! where `PostgreSQL` adds it: on assignment, and where an operator or a
//! function joins arrays and values of two of these types.

use super::assignment_casts;
use super::coalesce_results::ResultTypes;
use crate::executor::filter::temporal::arrays;
use crate::sql::ast::{ArraySubscript, CastIdentity, Expr, FunctionCall, QuerySource, SelectItem};
use crate::types::{DataType, FieldSchema};

/// Casts a value assigned to a column of `target` when it is an array of another
/// date or time type, or when it is stored as text and is held in another form.
pub(super) fn assignment(expression: &mut Expr, types: &ResultTypes, target: &DataType) {
    if let Some(written) = written_as(target) {
        write_as_text(expression, types, written);
        return;
    }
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

/// Whether `data_type` is an array of dates or times in their stored form.
fn stores_times(data_type: &DataType) -> bool {
    arrays::element(data_type)
        .and_then(arrays::stored_kind)
        .is_some()
}

/// The type that writes an array out for a column of `target`: the text of the
/// whole array for a character column, and of each element for a character
/// array.
fn written_as(target: &DataType) -> Option<DataType> {
    if assignment_casts::character_type(target) {
        return Some(DataType::Text);
    }
    arrays::element(target)
        .is_some_and(assignment_casts::character_type)
        .then(|| DataType::Array(Box::new(DataType::Text)))
}

/// Whether a value of `source` is held in another form than the text that a
/// column stores for it: an array of dates or times, and the number of an object
/// whose text is its name.
fn has_other_text(source: &DataType, written: &DataType) -> bool {
    stores_times(source)
        || (*written == DataType::Text
            && matches!(source.flattened(), DataType::ObjectId(kind) if kind.is_alias()))
}

/// A character column or array stores the text of each date or time and the name
/// of an object, not the form in which the source holds it.
fn write_as_text(expression: &mut Expr, types: &ResultTypes, written: DataType) {
    let Some(source) = types
        .expression_type(expression)
        .filter(|source| has_other_text(source, &written))
    else {
        return;
    };
    cast(expression, written, source);
}

/// [`assignment`] for a selected column or function, which is not an expression
/// yet.
pub(super) fn selected(item: &mut SelectItem, types: &ResultTypes, target: &DataType) {
    let mut expression = match item {
        SelectItem::Column { name, .. } => Expr::Column(name.clone()),
        SelectItem::Function { function, .. } => Expr::Function(Box::new(function.clone())),
        _ => return,
    };
    assignment(&mut expression, types, target);
    if matches!(expression, Expr::Cast { .. }) {
        let alias = Some(item.output_name());
        *item = SelectItem::Expr {
            expr: expression,
            alias,
        };
    }
}

/// Writes `*` out as its columns when one of them is a value that is converted,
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
                target.is_some_and(|target| {
                    arrays::converts(&field.data_type, target)
                        || written_as(target)
                            .is_some_and(|written| has_other_text(&field.data_type, &written))
                })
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

/// Converts the arguments of the functions that return an array of the common
/// type of their arguments.
pub(super) fn function(function: &mut FunctionCall, types: &ResultTypes) {
    let name = function.name.rsplit('.').next().unwrap_or(&function.name);
    let joins = [
        "array_append",
        "array_prepend",
        "array_cat",
        "array_remove",
        "array_replace",
    ]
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

/// The type of an element that a subscript reads out of an array of dates or
/// times without a time zone. The array holds it as the text that a column
/// stores, so a cast has to read it as a value of this type (#2189).
pub(super) fn element_read(expression: &Expr, types: &ResultTypes) -> Option<DataType> {
    let Expr::ArraySubscript { array, subscripts } = expression else {
        return None;
    };
    if subscripts
        .iter()
        .any(|subscript| matches!(subscript, ArraySubscript::Slice { .. }))
    {
        return None;
    }
    let array = types.expression_type(array)?;
    let element = arrays::element(&array)?;
    arrays::stored_kind(element).map(|_| element.clone())
}

/// Casts such a subscript to its type. The cast is the one that `::` writes, so
/// that an index over the subscript has the expression of a query.
pub(super) fn read_element(expression: &mut Expr, types: &ResultTypes) {
    if let Some(element) = element_read(expression, types) {
        *expression = Expr::Cast {
            expr: Box::new(std::mem::replace(expression, Expr::Null)),
            data_type: element,
            source_type: None,
            identity: CastIdentity::Scalar,
        };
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
