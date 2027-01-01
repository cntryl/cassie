//! The columns in which joined rows have equal values.

use std::borrow::Cow;
use std::sync::Arc;

use super::{filter, BatchRow, Expr, QueryError, Value};
use crate::executor::semantic::SemanticKey;
use crate::planner::lateral_filter::conjuncts;
use crate::sql::numeric_comparison::{join_equality_columns, NumericComparisonDomain};
use crate::types::extended::temporal::{default_session, TemporalSession};
use crate::types::extended::ExtendedType;
use crate::types::semantic::SemanticValue;
use crate::types::typed::TypedValue;
use cassie_runtime::controls::QueryExecutionControls;

#[derive(Debug, Clone)]
pub(super) struct EquiJoinKeys {
    pub(super) left: String,
    pub(super) right: String,
    pub(super) domain: NumericComparisonDomain,
    pub(super) nulls_equal: bool,
    /// Set when the columns hold date and timestamp values of different types.
    pub(super) temporal: Option<TemporalKey>,
}

/// The type that both values of a key are converted to before they are
/// compared, in the time zone of the session.
#[derive(Debug, Clone)]
pub(super) struct TemporalKey {
    target: ExtendedType,
    session: Option<Arc<TemporalSession>>,
}

impl TemporalKey {
    fn convert(&self, value: &Value) -> Result<Value, QueryError> {
        let session = self.session.as_deref().unwrap_or_else(|| default_session());
        self.target
            .cast_from_in(value, session)
            .map(Value::Typed)
            .map_err(|error| cassie_runtime::CassieError::TypeInput(error).into())
    }
}

/// The date and timestamp types, each of which `PostgreSQL` converts to a
/// later one to compare the two.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Instant {
    Date,
    Timestamp,
    TimestampTz,
}

/// Converts the keys of columns that hold date and timestamp values of
/// different types, whose values never match as they are stored.
pub(super) fn convert_mixed_temporal(
    keys: &mut [EquiJoinKeys],
    left_rows: &[BatchRow],
    right_rows: &[BatchRow],
    controls: &QueryExecutionControls,
) {
    for key in keys {
        let left = instant_type(left_rows, &key.left);
        let right = instant_type(right_rows, &key.right);
        let (Some(left), Some(right)) = (left, right) else {
            continue;
        };
        if left != right {
            let target = if left.max(right) == Instant::TimestampTz {
                ExtendedType::TimestampTz { precision: None }
            } else {
                ExtendedType::Timestamp { precision: None }
            };
            key.temporal = Some(TemporalKey {
                target,
                session: controls.temporal_session(),
            });
        }
    }
}

/// The date or timestamp type of the values of `column`.
fn instant_type(rows: &[BatchRow], column: &str) -> Option<Instant> {
    let value = rows
        .iter()
        .filter_map(|row| row.get(column))
        .find(|value| !matches!(value, Value::Null))?;
    match value {
        Value::Typed(TypedValue::Date(_)) => Some(Instant::Date),
        Value::Typed(TypedValue::Timestamp(_)) => Some(Instant::Timestamp),
        Value::Typed(TypedValue::TimestampTz(_)) => Some(Instant::TimestampTz),
        _ => None,
    }
}

/// The value of a key as it is compared with that of the other side.
fn key_value<'a>(
    value: &'a Value,
    domain: NumericComparisonDomain,
    temporal: Option<&TemporalKey>,
) -> Result<Cow<'a, Value>, QueryError> {
    match temporal {
        Some(temporal) if !matches!(value, Value::Null) => temporal.convert(value).map(Cow::Owned),
        _ => filter::comparison_key_value(value, domain),
    }
}

pub(super) fn row_join_key(
    row: &BatchRow,
    key_column: &str,
    domain: NumericComparisonDomain,
) -> Result<Option<SemanticKey>, QueryError> {
    row_join_key_with_nulls(row, key_column, domain, false, None)
}

pub(super) fn row_join_key_with_nulls(
    row: &BatchRow,
    key_column: &str,
    domain: NumericComparisonDomain,
    nulls_equal: bool,
    temporal: Option<&TemporalKey>,
) -> Result<Option<SemanticKey>, QueryError> {
    row.get(key_column)
        .filter(|value| nulls_equal || !matches!(value, Value::Null))
        .map(|value| {
            let value = key_value(value, domain, temporal)?;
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
        let temporal = key.temporal.as_ref();
        return row_join_key_with_nulls(row, column(key), key.domain, key.nulls_equal, temporal);
    }
    let mut values = Vec::with_capacity(keys.len());
    for key in keys {
        let value = row
            .get(column(key))
            .filter(|value| key.nulls_equal || !matches!(value, Value::Null));
        let Some(value) = value else {
            return Ok(None);
        };
        let value = key_value(value, key.domain, key.temporal.as_ref())?;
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

impl EqualColumns {
    /// Whether rows with equal keys always pass the whole condition. Keys that
    /// were converted to one type for the comparison do not decide it.
    pub(super) fn decide_condition(&self) -> bool {
        !self.has_other_conditions
            && self
                .keys
                .iter()
                .all(|key| key.domain == NumericComparisonDomain::Exact && key.temporal.is_none())
    }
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
            temporal: None,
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
            temporal: None,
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

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    use super::super::evaluate_scoped_join_on;
    use super::{equal_columns, BatchRow, TemporalKey, Value};
    use crate::app::Cassie;
    use crate::config::CassieRuntimeConfig;
    use crate::executor::execution::source::source_execution_env;
    use crate::sql::ast::Expr;
    use crate::types::extended::ExtendedType;

    fn condition(sql: &str) -> Expr {
        crate::sql::parser::parse_expression(sql).expect("condition")
    }

    /// Refs #2780.
    #[test]
    fn should_let_plain_equal_keys_alone_decide_a_join_condition() {
        // Arrange
        let left = ["l.a", "l.b"].map(str::to_owned);
        let right = ["r.a", "r.b"].map(str::to_owned);
        let conditions = [
            "l.a = r.a",
            "l.a = r.a AND r.b = l.b",
            "l.a = r.a AND l.b > 1",
            "l.a = r.a OR l.b = r.b",
        ];

        // Act
        let decided = conditions
            .map(|sql| equal_columns(&condition(sql), &left, &right))
            .map(|equal| !equal.keys.is_empty() && equal.decide_condition());

        // Assert
        assert_eq!(decided, [true, true, false, false]);
    }

    /// Refs #2780.
    #[test]
    fn should_check_the_condition_of_keys_converted_to_one_type() {
        // Arrange
        let left = ["l.a".to_owned()];
        let right = ["r.a".to_owned()];
        let mut equal = equal_columns(&condition("l.a = r.a"), &left, &right);
        equal.keys[0].temporal = Some(TemporalKey {
            target: ExtendedType::Timestamp { precision: None },
            session: None,
        });

        // Act
        let decided = equal.decide_condition();

        // Assert
        assert!(!decided);
    }

    /// Refs #2780.
    #[test]
    fn should_read_the_deadline_before_each_evaluated_join_condition() {
        // Arrange
        let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap();
        let started = Instant::now();
        let hour = Duration::from_secs(3600);
        let live = cassie.runtime.query_controls(started);
        let expired = cassie
            .runtime
            .query_controls(started.checked_sub(hour).expect("earlier instant"));
        let functions = HashMap::new();
        let on = condition("l.a = 1");
        let mut row = BatchRow::new(vec![("l.a".into(), Value::Int64(1))]);

        // Act
        let [in_time, late] = [live, expired].map(|controls| {
            let env = source_execution_env(&cassie, None, &functions, &[], &controls);
            evaluate_scoped_join_on(&env, None, &mut row, &on)
        });

        // Assert
        assert!(in_time.expect("condition in time"));
        assert!(late.is_err());
    }
}
