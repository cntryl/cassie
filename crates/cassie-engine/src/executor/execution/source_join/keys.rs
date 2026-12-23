//! The columns in which joined rows have equal values.

use super::{filter, BatchRow, Expr, QueryError, Value};
use crate::executor::semantic::SemanticKey;
use crate::planner::lateral_filter::conjuncts;
use crate::sql::numeric_comparison::{join_equality_columns, NumericComparisonDomain};
use crate::types::semantic::SemanticValue;

#[derive(Debug, Clone)]
pub(super) struct EquiJoinKeys {
    pub(super) left: String,
    pub(super) right: String,
    pub(super) domain: NumericComparisonDomain,
    pub(super) nulls_equal: bool,
}

pub(super) fn row_join_key(
    row: &BatchRow,
    key_column: &str,
    domain: NumericComparisonDomain,
) -> Result<Option<SemanticKey>, QueryError> {
    row_join_key_with_nulls(row, key_column, domain, false)
}

pub(super) fn row_join_key_with_nulls(
    row: &BatchRow,
    key_column: &str,
    domain: NumericComparisonDomain,
    nulls_equal: bool,
) -> Result<Option<SemanticKey>, QueryError> {
    row.get(key_column)
        .filter(|value| nulls_equal || !matches!(value, Value::Null))
        .map(|value| {
            let value = filter::comparison_key_value(value, domain)?;
            Ok(SemanticKey::single(value.as_ref()))
        })
        .transpose()
}

/// The key of a row of the left side, or `None` when no row can match it.
pub(super) fn left_key(
    row: &BatchRow,
    keys: &[EquiJoinKeys],
) -> Result<Option<SemanticKey>, QueryError> {
    joined_key(row, keys, |key| &key.left)
}

/// The key of a row of the right side, or `None` when no row can match it.
pub(super) fn right_key(
    row: &BatchRow,
    keys: &[EquiJoinKeys],
) -> Result<Option<SemanticKey>, QueryError> {
    joined_key(row, keys, |key| &key.right)
}

fn joined_key(
    row: &BatchRow,
    keys: &[EquiJoinKeys],
    column: impl Fn(&EquiJoinKeys) -> &str,
) -> Result<Option<SemanticKey>, QueryError> {
    if let [key] = keys {
        return row_join_key_with_nulls(row, column(key), key.domain, key.nulls_equal);
    }
    let mut values = Vec::with_capacity(keys.len());
    for key in keys {
        let value = row
            .get(column(key))
            .filter(|value| key.nulls_equal || !matches!(value, Value::Null));
        let Some(value) = value else {
            return Ok(None);
        };
        let value = filter::comparison_key_value(value, key.domain)?;
        values.push(SemanticValue::from_value(value.as_ref()));
    }
    Ok(Some(SemanticKey::from_semantic_values(values)))
}

/// The columns that `on` compares for equality between the two sides.
pub(super) struct EqualColumns {
    pub(super) keys: Vec<EquiJoinKeys>,
    /// Whether rows with equal keys can still fail `on`.
    pub(super) has_other_conditions: bool,
}

pub(super) fn equal_columns(
    on: &Expr,
    left_columns: &[String],
    right_columns: &[String],
) -> EqualColumns {
    let mut terms = Vec::new();
    conjuncts(on, &mut terms);
    let keys = terms
        .iter()
        .filter_map(|term| merge_join_keys(term, left_columns, right_columns))
        .collect::<Vec<_>>();
    EqualColumns {
        has_other_conditions: keys.len() < terms.len(),
        keys,
    }
}

pub(super) fn merge_join_keys(
    on: &Expr,
    left_columns: &[String],
    right_columns: &[String],
) -> Option<EquiJoinKeys> {
    let (left_name, right_name, domain, nulls_equal) = join_equality_columns(on)?;

    if column_belongs_to(left_name, left_columns, right_columns)
        && column_belongs_to(right_name, right_columns, left_columns)
    {
        return Some(EquiJoinKeys {
            left: left_name.to_owned(),
            right: right_name.to_owned(),
            domain,
            nulls_equal,
        });
    }

    if column_belongs_to(right_name, left_columns, right_columns)
        && column_belongs_to(left_name, right_columns, left_columns)
    {
        return Some(EquiJoinKeys {
            left: right_name.to_owned(),
            right: left_name.to_owned(),
            domain,
            nulls_equal,
        });
    }

    None
}

pub(super) fn column_belongs_to(
    name: &str,
    own_columns: &[String],
    other_columns: &[String],
) -> bool {
    let Ok(reference) = crate::sql::ColumnIdentifierPath::parse(name) else {
        return false;
    };
    let candidates = reference.row_lookup_candidates();
    let count = candidates
        .len()
        .saturating_sub(usize::from(reference.is_qualified()));
    let candidates = if reference.is_qualified() {
        &candidates[..count]
    } else {
        &candidates[..]
    };
    for candidate in candidates {
        let own = own_columns.iter().any(|column| column == candidate);
        let other = other_columns.iter().any(|column| column == candidate);
        if own || other {
            return own && (!other || reference.is_qualified());
        }
    }
    false
}
