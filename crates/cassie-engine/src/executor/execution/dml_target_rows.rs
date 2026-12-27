//! Reads only the target rows that a joined write can change, when its
//! condition and the rows of its source tell which ones indexes should name.
//! The write still evaluates the whole condition for each pair of rows.

use super::dml_joined::{target_rows, ExecutionScope, JoinedTarget, SourceRows};
use super::dml_keyed_rows::{candidate_rows, DmlRowRequest};
use super::{batch, settle_batches, BatchRow, Expr, QueryError, Value};
use crate::executor::execution::entrypoints::{enter_statement_read, statement_read_controls};
use crate::executor::execution::subquery_runs::ByHash;
use crate::executor::semantic::SemanticKey;
use crate::planner::lateral_filter::{conjuncts, simple_columns};
use crate::sql::ast::BinaryOp;
use crate::sql::ColumnIdentifierPath;
use crate::types::semantic::SemanticValue;
use crate::types::DataType;

/// With more keys than this a scan is as good.
const MOST_KEYS: usize = 4096;

/// The target rows that `condition` can hold for with one of the `source` rows,
/// and possibly others.
pub(super) fn matching_target_rows(
    scope: &ExecutionScope<'_>,
    target: &JoinedTarget<'_>,
    source: &SourceRows,
    condition: Option<&Expr>,
) -> Result<Vec<BatchRow>, QueryError> {
    let mut terms = Vec::new();
    if let Some(condition) = condition {
        conjuncts(condition, &mut terms);
    }
    let mut params = scope.params.to_vec();
    let mut known = Vec::new();
    for term in terms {
        if let Some(term) = constant_term(target, source, term) {
            known.push(term);
        } else if let Some((column, values)) = key_values(target, source, term) {
            // No target row has a source row that it can be joined to.
            if values.is_empty() {
                return Ok(Vec::new());
            }
            let first = params.len();
            params.extend(values.into_iter().cloned());
            known.push(Expr::InList {
                expr: Box::new(Expr::Column(column)),
                values: (first..params.len()).map(Expr::Param).collect(),
                negated: false,
            });
        }
    }
    let filter = known.into_iter().reduce(|left, right| Expr::Binary {
        left: Box::new(left),
        op: BinaryOp::And,
        right: Box::new(right),
    });
    let Some(filter) = filter else {
        return target_rows(scope, target.table);
    };
    let statement_controls = statement_read_controls(scope.cassie, scope.session, scope.controls)?;
    let controls = statement_controls.for_uncapped_input();
    let (_read_scope, _overlay_scope) = enter_statement_read(&controls);
    let request = DmlRowRequest {
        cassie: scope.cassie,
        session: scope.session,
        table: target.table,
        filter: Some(&filter),
        params: &params,
    };
    let mut batches = vec![candidate_rows(&request, &controls)?];
    settle_batches(&controls, &mut batches)?;
    Ok(batch::flatten_batches(batches))
}

/// `term` on the columns of the target alone, when it compares them with
/// constants.
fn constant_term(target: &JoinedTarget<'_>, source: &SourceRows, term: &Expr) -> Option<Expr> {
    let mut names = Vec::new();
    if !simple_columns(term, &mut names) || names.is_empty() {
        return None;
    }
    names
        .iter()
        .all(|name| target_column(target, source, name).is_some())
        .then(|| bare(target, source, term))
}

/// `term` with the columns of the target by their bare names.
fn bare(target: &JoinedTarget<'_>, source: &SourceRows, term: &Expr) -> Expr {
    if let Expr::Column(name) = term {
        return target_column(target, source, name)
            .map_or_else(|| term.clone(), |(column, _)| Expr::Column(column));
    }
    term.map_children(|child| bare(target, source, child))
}

/// The values of the source for an equality of a target and a source column.
fn key_values<'s>(
    target: &JoinedTarget<'_>,
    source: &'s SourceRows,
    term: &Expr,
) -> Option<(String, Vec<&'s Value>)> {
    let Expr::Binary {
        left,
        op: BinaryOp::Eq,
        right,
    } = term
    else {
        return None;
    };
    let (Expr::Column(left), Expr::Column(right)) = (left.as_ref(), right.as_ref()) else {
        return None;
    };
    let ((column, data_type), position) = target_column(target, source, left)
        .zip(source_column(source, right))
        .or_else(|| target_column(target, source, right).zip(source_column(source, left)))?;
    if !same_values(data_type, &source.fields[position].data_type) {
        return None;
    }
    let mut seen = ByHash::new();
    let mut values = Vec::new();
    for row in &source.rows {
        let value = &row[position];
        if value.is_null() {
            continue;
        }
        let key = SemanticKey::from_semantic_values(vec![SemanticValue::from_value(value)]);
        if seen.get(&key).is_none() {
            if values.len() == MOST_KEYS {
                return None;
            }
            values.push(value);
            seen.get_or_insert(key, || ());
        }
    }
    Some((column, values))
}

/// Whether equal values of both types are stored alike.
fn same_values(left: &DataType, right: &DataType) -> bool {
    let is_integer = |data_type: &DataType| {
        matches!(
            data_type,
            DataType::SmallInt | DataType::Int | DataType::BigInt
        )
    };
    left == right || is_integer(left) && is_integer(right)
}

/// The column of the target that `name` means, as SQL and with its type.
fn target_column<'t>(
    target: &JoinedTarget<'t>,
    source: &SourceRows,
    name: &str,
) -> Option<(String, &'t DataType)> {
    let path = ColumnIdentifierPath::parse(name).ok()?;
    let column = path.field_lookup_key();
    match path.namespace_prefix_keys().first() {
        Some(qualifier) => {
            if !is_spelled(target.qualifier, qualifier) {
                return None;
            }
        }
        None => {
            if source
                .fields
                .iter()
                .any(|field| is_named(&field.column, &column))
            {
                return None;
            }
        }
    }
    let field = target
        .schema
        .fields
        .iter()
        .find(|field| is_named(&field.name, &column))?;
    let name = ColumnIdentifierPath::from_field_name(&field.name).canonical_sql();
    Some((name, &field.data_type))
}

fn source_column(source: &SourceRows, name: &str) -> Option<usize> {
    let path = ColumnIdentifierPath::parse(name).ok()?;
    let column = path.field_lookup_key();
    let qualifiers = path.namespace_prefix_keys();
    let qualifier = qualifiers.first()?;
    let mut found = source.fields.iter().enumerate().filter(|(_, field)| {
        is_spelled(&field.qualifier, qualifier) && is_named(&field.column, &column)
    });
    let (position, _) = found.next()?;
    found.next().is_none().then_some(position)
}

/// Whether both qualifiers are spelled alike, quoted or not.
fn is_spelled(left: &str, right: &str) -> bool {
    left.trim_matches('"') == right.trim_matches('"')
}

fn is_named(stored: &str, key: &str) -> bool {
    ColumnIdentifierPath::stored_field_key(stored) == key
}
