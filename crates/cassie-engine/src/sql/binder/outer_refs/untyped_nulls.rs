//! Values that are only a `NULL` that nothing gives a type (#2324).
//!
//! `PostgreSQL` makes such a column of a subquery `text`, which cannot be
//! assigned to a column of another type. A `NULL` that is written in the place
//! of the value takes the type of the column, unless the query of a write reads
//! it, or a quoted constant, as `text` (`text_constants`).

use super::super::array_assignment::destination;
use super::super::assignment_casts::character_type;
use super::super::coalesce_results::ResultTypes;
use super::super::{cte_bodies, values, Expr, HashSet};
use super::columns::Sources;
use crate::catalog::Catalog;
use crate::sql::ast::{
    CommonTableExpression, QuerySource, RowSubqueryAssignment, SelectItem, SelectStatement,
    UpdateTarget,
};
use crate::sql::ColumnIdentifierPath;
use crate::types::DataType;
use cassie_binder::BindingContext;
use cassie_catalog::CollectionSchema;
use cassie_runtime::{CassieError, DiagnosticError};

type Scope<'a> = (&'a Catalog, &'a BindingContext);

/// The names, after that of their relation and alone, of the columns of
/// `source` that are only an untyped `NULL`.
pub(in crate::sql::binder) fn source_columns(
    source: &QuerySource,
    ctes: &[CommonTableExpression],
    (catalog, context): Scope<'_>,
) -> HashSet<String> {
    let mut names = HashSet::new();
    if !reads_query(source, ctes) {
        return names;
    }
    let sources = Sources {
        catalog,
        context,
        ctes,
    };
    let mut relations = Vec::new();
    sources.sides(source, &mut relations);
    for relation in &relations {
        for column in relation.columns.iter().filter(|column| column.untyped) {
            let key = column.key();
            let mut same = relations
                .iter()
                .flat_map(|relation| &relation.columns)
                .filter(|other| other.is_named(&key));
            names.insert(format!("{}.{key}", relation.qualifier));
            if same.next().is_some() && same.next().is_none() {
                names.insert(key);
            }
        }
    }
    names
}

/// How `source_columns` spells the name of a reference.
pub(in crate::sql::binder) fn reference_key(name: &str) -> String {
    let Ok(path) = ColumnIdentifierPath::parse(name) else {
        return name.to_owned();
    };
    let field = path.field_lookup_key();
    match path.namespace_prefix_keys().pop() {
        Some(qualifier) => format!("{qualifier}.{field}"),
        None => field,
    }
}

/// Refuses a source column or a subquery that is only an untyped `NULL` for a
/// column that does not hold characters.
///
/// # Errors
///
/// Returns SQLSTATE `42804`.
pub(in crate::sql::binder) fn validate_assignment(
    expr: &Expr,
    types: &ResultTypes,
    expected: Option<&DataType>,
    (catalog, context): Scope<'_>,
) -> Result<(), CassieError> {
    let Some(expected) = expected.filter(|expected| !character_type(expected)) else {
        return Ok(());
    };
    let untyped = match expr {
        Expr::Column(name) => types.is_untyped_null(name),
        Expr::Subquery(subquery) => {
            let sources = Sources {
                catalog,
                context,
                ctes: &[],
            };
            cte_bodies::select_view(&subquery.query).is_some_and(|query| may_be_untyped(&query))
                && sources.is_untyped(expr, &[])
        }
        _ => false,
    };
    if untyped {
        return Err(mismatch(None, expected));
    }
    Ok(())
}

/// [`validate_assignment`] for `SET (a, b) = (SELECT ...)`.
///
/// # Errors
///
/// Returns SQLSTATE `42804`.
pub(in crate::sql::binder) fn validate_rows(
    assignments: &[RowSubqueryAssignment],
    schema: &CollectionSchema,
    scope: Scope<'_>,
) -> Result<(), CassieError> {
    for assignment in assignments {
        let Some(query) = cte_bodies::select_view(&assignment.query) else {
            continue;
        };
        let untyped = output(&query, true, scope);
        refuse(&untyped, &assignment.columns, &[], schema)?;
    }
    Ok(())
}

/// Which columns of the query of an `INSERT` are only an untyped `NULL` that a
/// subquery gives, or a constant that the query reads as `text`. Another
/// constant that the query lists itself is not one.
pub(in crate::sql::binder) fn inserted(select: &SelectStatement, scope: Scope<'_>) -> Vec<bool> {
    output(select, false, scope)
}

/// Refuses the `untyped` values for columns that do not hold characters:
/// those called `columns`, or else the first ones of the table. `targets` tells
/// where a value is an element of an array. Another number of values than of
/// columns is an error of its own.
///
/// # Errors
///
/// Returns SQLSTATE `42804`.
pub(in crate::sql::binder) fn refuse(
    untyped: &[bool],
    columns: &[String],
    targets: &[UpdateTarget],
    schema: &CollectionSchema,
) -> Result<(), CassieError> {
    let fits = if columns.is_empty() {
        untyped.len() <= schema.fields.len()
    } else {
        untyped.len() == columns.len()
    };
    if !fits {
        return Ok(());
    }
    for (index, _) in untyped.iter().enumerate().filter(|(_, untyped)| **untyped) {
        let field = if columns.is_empty() {
            schema.fields.get(index)
        } else {
            let column = columns.get(index);
            column.and_then(|name| schema.fields.iter().find(|field| field.name == *name))
        };
        let Some(field) = field else {
            continue;
        };
        let expected = destination(&field.data_type, targets, index);
        if !character_type(expected) {
            return Err(mismatch(Some(&field.name), expected));
        }
    }
    Ok(())
}

/// Whether each output of `select` is only an untyped `NULL`, or a constant that
/// `select` reads as `text`. A constant that it lists itself counts if `listed`.
fn output(select: &SelectStatement, listed: bool, (catalog, context): Scope<'_>) -> Vec<bool> {
    let sources = Sources {
        catalog,
        context,
        ctes: &[],
    };
    let constants = sources.text_constants(select, listed);
    if !may_be_untyped(select) {
        return constants;
    }
    let (columns, _) = sources.output(select, listed);
    let mut untyped: Vec<_> = columns.into_iter().map(|column| column.untyped).collect();
    for (untyped, constant) in untyped.iter_mut().zip(constants) {
        *untyped |= constant;
    }
    untyped
}

/// Whether an output of `select` could be an untyped `NULL`. Most queries need
/// no look at their tables to tell that none is.
fn may_be_untyped(select: &SelectStatement) -> bool {
    let reads = reads_query(&select.source, &select.ctes);
    select.projection.iter().any(|item| match item {
        SelectItem::Wildcard | SelectItem::Column { .. } => reads,
        SelectItem::Expr { expr, .. } => match expr {
            Expr::Null | Expr::Subquery(_) => true,
            Expr::Column(_) => reads,
            _ => false,
        },
        SelectItem::Function { .. } | SelectItem::WindowFunction { .. } => false,
    })
}

/// Whether `source` reads more than tables and functions.
fn reads_query(source: &QuerySource, ctes: &[CommonTableExpression]) -> bool {
    match source {
        QuerySource::Subquery { .. } | QuerySource::Values { .. } | QuerySource::Cte(_) => true,
        QuerySource::Collection(_) => !ctes.is_empty(),
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            reads_query(source, ctes)
        }
        QuerySource::Join { left, right, .. } => {
            reads_query(left, ctes) || reads_query(right, ctes)
        }
        QuerySource::TableFunction { .. } | QuerySource::SingleRow => false,
    }
}

fn mismatch(column: Option<&str>, expected: &DataType) -> CassieError {
    let column = column.map_or_else(
        || "column".to_owned(),
        |column| format!("column \"{column}\""),
    );
    DiagnosticError::new(
        "42804",
        format!(
            "{column} is of type {} but expression is of type text",
            values::pg_name(expected)
        ),
    )
    .with_hint("You will need to rewrite or cast the expression.")
    .into()
}
