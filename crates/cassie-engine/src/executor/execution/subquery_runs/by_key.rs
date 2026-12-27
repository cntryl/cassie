//! The rows of a subquery that ran once, by the values outer rows compare.

use std::mem::{discriminant, size_of, Discriminant};
use std::sync::Arc;

use super::super::subquery_eval::is_interruption;
use super::super::{filter, BatchRow, ExistsResolutionContext, Expr, QueryError, Value};
use super::keys::ByHash;
use super::shape::{value, Keyed, TEST_COLUMN};
use super::{run, run_rows};
use crate::executor::semantic::SemanticKey;
use crate::sql::ast::SubqueryRows;
use crate::types::semantic::SemanticValue;
use crate::types::typed::TypedValue;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, hash_table_bytes, value_clone_bytes};

pub(super) struct ByKey {
    keyed: Keyed,
    /// The kind of the values that each key has.
    kinds: Vec<Option<Kind>>,
    rows: ByHash<Found>,
    /// What the subquery returns for a key without rows.
    none: Option<Arc<SubqueryRows>>,
    _memory: QueryMemoryReservation,
}

enum Found {
    /// The same rows for every outer row with this key.
    Rows(Arc<SubqueryRows>),
    /// Rows with the columns that the other conditions read.
    Tested(Vec<(Vec<Value>, BatchRow)>),
}

/// Values of one kind are equal in SQL exactly when their keys are.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::executor::execution) enum Kind {
    Boolean,
    /// Integers and `NUMERIC`.
    Exact,
    /// `REAL` and `DOUBLE PRECISION`.
    Float,
    Text,
    Typed(Discriminant<TypedValue>),
}

impl Kind {
    fn of(value: &Value) -> Option<Self> {
        Some(match value {
            Value::Bool(_) => Self::Boolean,
            Value::Int64(_) | Value::Typed(TypedValue::Numeric(_)) => Self::Exact,
            Value::Float64(_) | Value::Typed(TypedValue::Real(_)) => Self::Float,
            Value::String(_) => Self::Text,
            Value::Typed(typed) => Self::Typed(discriminant(typed)),
            Value::Null | Value::Json(_) | Value::Vector(_) | Value::Array(_) => return None,
        })
    }
}

impl ByKey {
    /// Runs the subquery for all keys, or returns `None` when its rows do not
    /// tell which outer rows they belong to.
    pub(super) fn read(
        context: &ExistsResolutionContext<'_>,
        keyed: Keyed,
    ) -> Result<Option<Self>, QueryError> {
        let read = run_rows(context, &keyed.plan, context.params)?;
        let mut memory = context.controls.reserve_query_memory(0)?;
        let mut rows = ByHash::<Vec<(Vec<Value>, BatchRow)>>::new();
        let mut kinds = vec![None; keyed.keys.len()];
        let expected = keyed.width + keyed.keys.len() + keyed.test_columns;
        if let Some(plan) = &keyed.keys_with_rows {
            // A key whose rows fail `HAVING` has no row, unlike a key without
            // rows, for which `HAVING` is applied to no rows.
            for row in run_rows(context, plan, context.params)? {
                super::super::check_timeout(context.controls)?;
                let key: Vec<Value> = row
                    .into_entries()
                    .into_iter()
                    .map(|(_, value)| value)
                    .collect();
                if key.len() != kinds.len() || !of_known_kinds(&key, &mut kinds) {
                    return Ok(None);
                }
                let Some(key) = semantic_key(&key) else {
                    continue;
                };
                // Equal keys of different spelling would have been totalled apart.
                if rows.get(&key).is_some() {
                    return Ok(None);
                }
                memory.try_grow(hash_table_bytes::<(SemanticKey, Found)>(1)?)?;
                rows.get_or_insert(key, Vec::new);
            }
        }
        for row in read {
            super::super::check_timeout(context.controls)?;
            let mut values: Vec<Value> = row
                .into_entries()
                .into_iter()
                .map(|(_, value)| value)
                .collect();
            if values.len() != expected {
                return Ok(None);
            }
            let tested = values.split_off(keyed.width + keyed.keys.len());
            let key = values.split_off(keyed.width);
            if !of_known_kinds(&key, &mut kinds) {
                return Ok(None);
            }
            let Some(key) = semantic_key(&key) else {
                continue;
            };
            let mut bytes = hash_table_bytes::<(SemanticKey, Found)>(1)?;
            for value in values.iter().chain(&tested) {
                bytes = add(bytes, add(size_of::<Value>(), value_clone_bytes(value)?)?)?;
            }
            memory.try_grow(bytes)?;
            let tested = BatchRow::new(
                tested
                    .into_iter()
                    .enumerate()
                    .map(|(position, value)| (format!("{TEST_COLUMN}{position}").into(), value))
                    .collect(),
            );
            rows.get_or_insert(key, Vec::new).push((values, tested));
        }
        // Equal keys of different spelling would have been totalled apart.
        if keyed.without_rows.is_some() && rows.values().any(|rows| rows.len() > 1) {
            return Ok(None);
        }
        let rows = rows.map(|rows| {
            if keyed.test.is_some() {
                Found::Tested(rows)
            } else {
                Found::Rows(page(rows.into_iter().map(|(values, _)| values), &keyed))
            }
        });
        Ok(Some(Self {
            keyed,
            kinds,
            rows,
            none: None,
            _memory: memory,
        }))
    }

    /// The rows for one outer row, or `None` when the subquery has to run for
    /// it: because its values are of another kind, or because they cannot be
    /// computed, which is only an error if a row is there to be compared.
    pub(super) fn rows(
        &mut self,
        context: &ExistsResolutionContext<'_>,
        params: &[Value],
    ) -> Result<Option<Arc<SubqueryRows>>, QueryError> {
        let mut key = Vec::with_capacity(self.keyed.keys.len());
        for expression in &self.keyed.keys {
            key.push(match expression {
                Expr::Param(position) => params.get(*position).cloned().unwrap_or(Value::Null),
                _ => match value(context, expression, params) {
                    Ok(value) => value,
                    Err(error) if is_interruption(&error) => return Err(error),
                    Err(_) => return Ok(None),
                },
            });
        }
        let comparable = key
            .iter()
            .zip(&self.kinds)
            .all(|(value, kind)| value.is_null() || kind.is_none() || Kind::of(value) == *kind);
        if !comparable {
            return Ok(None);
        }
        let found = semantic_key(&key).and_then(|key| self.rows.get(&key));
        match (found, &self.keyed.test) {
            (Some(Found::Rows(rows)), _) => Ok(Some(Arc::clone(rows))),
            (Some(Found::Tested(rows)), Some(test)) => {
                let mut kept = Vec::new();
                for (values, tested) in rows {
                    super::super::check_timeout(context.controls)?;
                    let passes = filter::evaluate_expr_value(
                        tested,
                        test,
                        params,
                        self.keyed.search.as_ref(),
                        context.user_functions,
                        context.session,
                        None,
                    )?;
                    if passes == Value::Bool(true) {
                        kept.push(values.clone());
                        if kept.len() >= self.keyed.offset.saturating_add(self.keyed.limit) {
                            break;
                        }
                    }
                }
                Ok(Some(page(kept.into_iter(), &self.keyed)))
            }
            _ => self.no_rows(context).map(Some),
        }
    }

    fn no_rows(
        &mut self,
        context: &ExistsResolutionContext<'_>,
    ) -> Result<Arc<SubqueryRows>, QueryError> {
        if let Some(none) = &self.none {
            return Ok(Arc::clone(none));
        }
        let none = Arc::new(match &self.keyed.without_rows {
            Some(plan) => run(context, plan, context.params)?,
            None => SubqueryRows::new(Vec::new(), None),
        });
        self.none = Some(Arc::clone(&none));
        Ok(none)
    }
}

/// Notes the kind of each value of a key, and tells whether it is the kind
/// that the earlier keys have.
pub(in crate::executor::execution) fn of_known_kinds(
    key: &[Value],
    kinds: &mut [Option<Kind>],
) -> bool {
    key.iter().zip(kinds).all(|(value, known)| {
        let kind = Kind::of(value);
        if !value.is_null() && (kind.is_none() || known.is_some() && *known != kind) {
            return false;
        }
        *known = kind.or(*known);
        true
    })
}

fn page(rows: impl Iterator<Item = Vec<Value>>, keyed: &Keyed) -> Arc<SubqueryRows> {
    let rows = rows.skip(keyed.offset).take(keyed.limit).collect();
    Arc::new(SubqueryRows::new(rows, None))
}

/// The key of `values`, or `None` when one is NULL and so equals nothing.
pub(in crate::executor::execution) fn semantic_key(values: &[Value]) -> Option<SemanticKey> {
    if values.iter().any(Value::is_null) {
        return None;
    }
    Some(SemanticKey::from_semantic_values(
        values.iter().map(SemanticValue::from_value).collect(),
    ))
}
