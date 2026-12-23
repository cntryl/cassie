//! The conditions of a filter, written so that an index can apply them.
//!
//! An index compares its keys with constants of the type of its column. A filter
//! may instead have an expression that is constant for the statement, a constant
//! of another type, a list, or a `LIKE` pattern. This rewrites those to plain
//! comparisons that every row the filter accepts also satisfies. The rewritten
//! filter only finds rows: the caller still applies the original one to them.

use std::borrow::Cow;

use cassie_core::types::extended::temporal::calendar::USECS_PER_DAY;
use cassie_runtime::controls::QueryMemoryReservation;

use super::exact_bounds::index_answers_exactly;
use super::{Cassie, DataType, Expr, QueryError, QueryExecutionControls, Value};
use crate::sql::ast::{BinaryOp, RowComparison, RowComparisonOp, TruthValue};
use crate::sql::ColumnIdentifierPath;
use crate::types::extended::ExtendedType;
use crate::types::TypedValue;

#[cfg(test)]
#[path = "constant_bounds_tests.rs"]
mod tests;

/// More than the difference between the clocks of any two time zones.
const ZONE_MARGIN: i64 = USECS_PER_DAY / 24 * 26;

/// Integers up to this size have a double of their own.
const LARGEST_EXACT_DOUBLE: f64 = 9_007_199_254_740_992.0;

pub(super) struct IndexableFilter<'a> {
    pub(super) filter: Cow<'a, Expr>,
    pub(super) params: Cow<'a, [Value]>,
    _memory: QueryMemoryReservation,
}

pub(super) fn indexable_filter<'a>(
    cassie: &Cassie,
    table: &str,
    filter: &'a Expr,
    params: &'a [Value],
    controls: &QueryExecutionControls,
) -> Result<IndexableFilter<'a>, QueryError> {
    let mut rewriter = Rewriter {
        cassie,
        table,
        params,
        constants: Vec::new(),
        controls,
        memory: controls.reserve_query_memory(0)?,
    };
    let filter = rewriter.rewrite(filter)?;
    let Rewriter {
        constants,
        mut memory,
        ..
    } = rewriter;
    let params = if constants.is_empty() {
        Cow::Borrowed(params)
    } else {
        for value in params {
            memory.try_grow(cassie_runtime::memory::retained::value_clone_bytes(value)?)?;
        }
        Cow::Owned(params.iter().cloned().chain(constants).collect())
    };
    Ok(IndexableFilter {
        filter,
        params,
        _memory: memory,
    })
}

/// A constant and its type, unless it is a literal that takes the type of what
/// it is compared with.
struct Constant {
    value: Value,
    data_type: Option<DataType>,
}

type Bounds = Vec<(BinaryOp, Value)>;

struct Rewriter<'a> {
    cassie: &'a Cassie,
    table: &'a str,
    params: &'a [Value],
    /// The constants that rewritten conditions add to `params`.
    constants: Vec<Value>,
    controls: &'a QueryExecutionControls,
    memory: QueryMemoryReservation,
}

impl Rewriter<'_> {
    fn rewrite<'a>(&mut self, condition: &'a Expr) -> Result<Cow<'a, Expr>, QueryError> {
        Ok(match condition {
            Expr::Binary {
                left,
                op: op @ (BinaryOp::And | BinaryOp::Or),
                right,
            } => match (self.rewrite(left)?, self.rewrite(right)?) {
                (Cow::Borrowed(_), Cow::Borrowed(_)) => Cow::Borrowed(condition),
                (left, right) => Cow::Owned(joined(left.into_owned(), op, right.into_owned())),
            },
            Expr::Binary {
                left,
                op:
                    BinaryOp::Quantified {
                        comparison,
                        all: false,
                    },
                right,
            } if **comparison == BinaryOp::Eq => self.any_of(condition, left, right)?,
            Expr::Binary {
                left,
                op: BinaryOp::Like,
                right,
            } => self.like(condition, left, right, None)?,
            Expr::Like {
                expr,
                pattern,
                escape,
                case_insensitive: false,
            } => self.like(condition, expr, pattern, Some(escape))?,
            Expr::Binary { left, op, right } => self.comparison(condition, left, op, right)?,
            Expr::Between {
                expr,
                low,
                high,
                negated: false,
                symmetric: false,
            } => self.between(condition, expr, low, high)?,
            Expr::InList {
                expr,
                values,
                negated: false,
            } => self.in_list(condition, expr, values)?,
            Expr::RowCompare(comparison) => self.row_comparison(condition, comparison)?,
            Expr::Column(column) => self.boolean(condition, column, true),
            Expr::Not { expr } => match expr.as_ref() {
                Expr::Column(column) => self.boolean(condition, column, false),
                _ => Cow::Borrowed(condition),
            },
            Expr::TruthTest {
                expr,
                truth: truth @ (TruthValue::True | TruthValue::False),
                negated: false,
            } => match expr.as_ref() {
                Expr::Column(column) => self.boolean(condition, column, *truth == TruthValue::True),
                _ => Cow::Borrowed(condition),
            },
            _ => Cow::Borrowed(condition),
        })
    }

    fn comparison<'a>(
        &mut self,
        condition: &'a Expr,
        left: &Expr,
        op: &BinaryOp,
        right: &Expr,
    ) -> Result<Cow<'a, Expr>, QueryError> {
        if self.answers(condition) {
            return Ok(Cow::Borrowed(condition));
        }
        let sides = match (compared_column(left), compared_column(right)) {
            (Some(column), None) => Some((column, op.clone(), right)),
            (None, Some(column)) => reversed(op).map(|op| (column, op, left)),
            (Some(_), Some(_)) => None,
            (None, None) => return self.expression_comparison(condition, left, op, right),
        };
        let bounds = match sides {
            Some((column, op, constant)) => self
                .bounds(column, &op, constant)?
                .map(|bounds| (column, bounds)),
            None => None,
        };
        Ok(match bounds {
            Some((column, bounds)) => self.replacement(condition, column, bounds),
            None => without_misread_comparison(condition),
        })
    }

    /// Rows are equal when all of their fields are, and otherwise compare as
    /// their first fields that differ do.
    fn row_comparison<'a>(
        &mut self,
        condition: &'a Expr,
        comparison: &RowComparison,
    ) -> Result<Cow<'a, Expr>, QueryError> {
        let (op, fields) = match comparison.op {
            RowComparisonOp::Eq => (BinaryOp::Eq, comparison.left.len()),
            RowComparisonOp::Lt | RowComparisonOp::Lte => (BinaryOp::Lte, 1),
            RowComparisonOp::Gt | RowComparisonOp::Gte => (BinaryOp::Gte, 1),
            _ => return Ok(Cow::Borrowed(condition)),
        };
        let mut implied = condition.clone();
        for (left, right) in comparison.left.iter().zip(&comparison.right).take(fields) {
            let field = joined(left.clone(), &op, right.clone());
            let field = self.comparison(&field, left, &op, right)?.into_owned();
            implied = joined(implied, &BinaryOp::And, field);
        }
        Ok(Cow::Owned(implied))
    }

    /// Folds the constant that an indexed expression is compared with.
    fn expression_comparison<'a>(
        &mut self,
        condition: &'a Expr,
        left: &Expr,
        op: &BinaryOp,
        right: &Expr,
    ) -> Result<Cow<'a, Expr>, QueryError> {
        let is_text = |expr: &Expr| matches!(expr, Expr::StringLiteral(_));
        if is_text(left) || is_text(right) {
            return Ok(Cow::Borrowed(condition));
        }
        let folded = match (reads_a_row(left), reads_a_row(right)) {
            (true, false) => self.constant(right)?.map(|value| (value, false)),
            (false, true) => self.constant(left)?.map(|value| (value, true)),
            _ => None,
        };
        let Some((
            Constant {
                value: Value::String(text),
                ..
            },
            on_the_left,
        )) = folded
        else {
            return Ok(Cow::Borrowed(condition));
        };
        let text = Expr::StringLiteral(text);
        Ok(Cow::Owned(if on_the_left {
            joined(text, op, right.clone())
        } else {
            joined(left.clone(), op, text)
        }))
    }

    fn between<'a>(
        &mut self,
        condition: &'a Expr,
        value: &Expr,
        low: &Expr,
        high: &Expr,
    ) -> Result<Cow<'a, Expr>, QueryError> {
        if self.answers(condition) {
            return Ok(Cow::Borrowed(condition));
        }
        let Some(column) = compared_column(value) else {
            return Ok(Cow::Borrowed(condition));
        };
        let mut bounds = self
            .bounds(column, &BinaryOp::Gte, low)?
            .unwrap_or_default();
        bounds.extend(
            self.bounds(column, &BinaryOp::Lte, high)?
                .unwrap_or_default(),
        );
        Ok(if bounds.is_empty() {
            without_misread_comparison(condition)
        } else {
            self.replacement(condition, column, bounds)
        })
    }

    fn in_list<'a>(
        &mut self,
        condition: &'a Expr,
        value: &Expr,
        list: &[Expr],
    ) -> Result<Cow<'a, Expr>, QueryError> {
        let Some(column) = compared_column(value) else {
            return Ok(Cow::Borrowed(condition));
        };
        let Some(data_type) = self.column_type(column) else {
            return Ok(Cow::Borrowed(condition));
        };
        if matches!(value, Expr::Column(_))
            && list.iter().all(|value| self.is_of(&data_type, value))
        {
            return Ok(Cow::Borrowed(condition));
        }
        let mut constants = Vec::with_capacity(list.len());
        for value in list {
            let Some(constant) = self.constant(value)? else {
                return Ok(Cow::Borrowed(condition));
            };
            constants.push(constant);
        }
        Ok(self.one_of(condition, column, constants))
    }

    fn any_of<'a>(
        &mut self,
        condition: &'a Expr,
        value: &Expr,
        array: &Expr,
    ) -> Result<Cow<'a, Expr>, QueryError> {
        let Some(column) = compared_column(value) else {
            return Ok(Cow::Borrowed(condition));
        };
        let Some(data_type) = self.column_type(column) else {
            return Ok(Cow::Borrowed(condition));
        };
        let Some(Constant {
            value,
            data_type: array_type,
        }) = self.constant(array)?
        else {
            return Ok(Cow::Borrowed(condition));
        };
        let (value, element_type) = match (value, array_type) {
            (text @ Value::String(_), None) => {
                let array_type = DataType::Array(Box::new(data_type.flattened().clone()));
                match crate::executor::filter::cast_value(&text, &array_type) {
                    Ok(array) => (array, Some(data_type.flattened().clone())),
                    Err(_) => return Ok(Cow::Borrowed(condition)),
                }
            }
            (value, Some(DataType::Array(element))) => (value, Some(*element)),
            (value, _) => (value, None),
        };
        let Value::Array(array) = value else {
            return Ok(Cow::Borrowed(condition));
        };
        let constants = array
            .elements()
            .iter()
            .map(|value| Constant::new(value.clone(), element_type.clone()));
        let constants = constants.collect();
        Ok(self.one_of(condition, column, constants))
    }

    fn one_of<'a>(
        &mut self,
        condition: &'a Expr,
        column: &str,
        constants: Vec<Constant>,
    ) -> Cow<'a, Expr> {
        let mut values = Vec::with_capacity(constants.len());
        for constant in constants {
            if constant.value == Value::Null {
                continue;
            }
            let bounds = self.bounds_of(column, &BinaryOp::Eq, constant);
            match bounds.map(<[_; 1]>::try_from) {
                Some(Ok([(BinaryOp::Eq, Value::Null)])) => {}
                Some(Ok([(op @ BinaryOp::Eq, value)])) => match self.bound(column, &op, value) {
                    Some(Expr::Binary { right, .. }) => values.push(*right),
                    _ => return Cow::Borrowed(condition),
                },
                _ => return Cow::Borrowed(condition),
            }
        }
        Cow::Owned(Expr::InList {
            expr: Box::new(Expr::Column(column.to_owned())),
            values,
            negated: false,
        })
    }

    fn like<'a>(
        &mut self,
        condition: &'a Expr,
        value: &Expr,
        pattern: &Expr,
        escape: Option<&Expr>,
    ) -> Result<Cow<'a, Expr>, QueryError> {
        let Expr::Column(column) = value else {
            return Ok(Cow::Borrowed(condition));
        };
        let is_text = self.column_type(column).is_some_and(|data_type| {
            matches!(
                data_type.flattened(),
                DataType::Text | DataType::Varchar { .. } | DataType::Name
            )
        });
        if !is_text {
            return Ok(Cow::Borrowed(condition));
        }
        let mut text_of = |expr| {
            self.constant(expr)
                .map(|constant| match constant.map(|constant| constant.value) {
                    Some(Value::String(text)) => Some(text),
                    _ => None,
                })
        };
        let escape = match escape {
            Some(escape) => text_of(escape)?,
            None => Some("\\".to_owned()),
        };
        let (Some(pattern), Some(escape)) = (text_of(pattern)?, escape) else {
            return Ok(Cow::Borrowed(condition));
        };
        let bounds = match literal_start(&pattern, escape.chars().next()) {
            (text, true) => vec![(BinaryOp::Eq, Value::String(text))],
            (start, false) if start.is_empty() => return Ok(Cow::Borrowed(condition)),
            (start, false) => {
                let end = text_after(&start).map(|end| (BinaryOp::Lt, Value::String(end)));
                std::iter::once((BinaryOp::Gte, Value::String(start)))
                    .chain(end)
                    .collect()
            }
        };
        Ok(self.replacement(condition, column, bounds))
    }

    fn boolean<'a>(&mut self, condition: &'a Expr, column: &str, truth: bool) -> Cow<'a, Expr> {
        if self
            .column_type(column)
            .is_some_and(|data_type| *data_type.flattened() == DataType::Boolean)
        {
            self.replacement(condition, column, vec![(BinaryOp::Eq, Value::Bool(truth))])
        } else {
            Cow::Borrowed(condition)
        }
    }

    /// The comparisons of `column` that `bounds` stand for, next to `condition`
    /// where that itself is no comparison: a partial index may ask for it.
    fn replacement<'a>(
        &mut self,
        condition: &'a Expr,
        column: &str,
        bounds: Bounds,
    ) -> Cow<'a, Expr> {
        let mut replacement = match without_misread_comparison(condition) {
            Cow::Borrowed(condition) => Some(condition.clone()),
            Cow::Owned(_) => None,
        };
        for (op, value) in bounds {
            if let Some(bound) = self.bound(column, &op, value) {
                replacement = Some(match replacement {
                    Some(others) => joined(others, &BinaryOp::And, bound),
                    None => bound,
                });
            }
        }
        Cow::Owned(replacement.unwrap_or(Expr::BoolLiteral(true)))
    }

    /// Whether an index can apply `condition` as it is.
    fn answers(&self, condition: &Expr) -> bool {
        self.answers_given(condition, self.params)
    }

    fn answers_given(&self, condition: &Expr, params: &[Value]) -> bool {
        cassie_planner::physical::is_comparison(condition)
            && index_answers_exactly(self.cassie, self.table, condition, params)
    }

    /// `column op value`, if an index can apply that.
    fn bound(&mut self, column: &str, op: &BinaryOp, value: Value) -> Option<Expr> {
        let compared_with =
            |parameter| joined(Expr::Column(column.to_owned()), op, Expr::Param(parameter));
        self.answers_given(&compared_with(0), std::slice::from_ref(&value))
            .then(|| {
                self.constants.push(value);
                compared_with(self.params.len() + self.constants.len() - 1)
            })
    }

    /// Whether `value` is written as a constant that keys of `data_type` hold.
    fn is_of(&self, data_type: &DataType, value: &Expr) -> bool {
        let is_plain_text = |text: &str| !crate::types::temporal::is_canonical_timestamp_text(text);
        match data_type {
            DataType::SmallInt | DataType::Int | DataType::BigInt => match value {
                Expr::IntegerLiteral(_) => true,
                Expr::Param(index) => matches!(self.params.get(*index), Some(Value::Int64(_))),
                _ => false,
            },
            DataType::Text | DataType::Varchar { .. } => match value {
                Expr::StringLiteral(text) => is_plain_text(text),
                Expr::Param(index) => {
                    matches!(self.params.get(*index), Some(Value::String(text)) if is_plain_text(text))
                }
                _ => false,
            },
            _ => false,
        }
    }

    fn column_type(&self, column: &str) -> Option<DataType> {
        self.cassie.catalog.field_type(
            self.table,
            &ColumnIdentifierPath::reference_field_key(column),
        )
    }

    /// `None` when no comparison of `column` follows from the one given.
    fn bounds(
        &mut self,
        column: &str,
        op: &BinaryOp,
        constant: &Expr,
    ) -> Result<Option<Bounds>, QueryError> {
        let constant = self.constant(constant)?;
        Ok(constant.and_then(|constant| self.bounds_of(column, op, constant)))
    }

    fn bounds_of(&self, column: &str, op: &BinaryOp, constant: Constant) -> Option<Bounds> {
        let op = match op {
            BinaryOp::IsNotDistinctFrom if constant.value != Value::Null => BinaryOp::Eq,
            BinaryOp::Eq | BinaryOp::Lt | BinaryOp::Lte | BinaryOp::Gt | BinaryOp::Gte => {
                op.clone()
            }
            _ => return None,
        };
        let data_type = self.column_type(column)?;
        let session = crate::executor::filter::temporal::session_of(Some(self.controls));
        bounds_on(
            data_type.flattened(),
            op,
            constant.typed_for(data_type.flattened(), &session)?,
        )
    }

    fn constant(&mut self, expression: &Expr) -> Result<Option<Constant>, QueryError> {
        if reads_a_row(expression) {
            return Ok(None);
        }
        let folded = crate::executor::filter::statement_constants::statement_constant(
            expression,
            self.params,
            self.controls,
        );
        let (value, memory) = match folded {
            Ok(Some(folded)) => folded,
            Ok(None) => return Ok(None),
            Err(_) => {
                // The filter raises this error if it gets to evaluate a row.
                self.controls.check_interruption()?;
                return Ok(None);
            }
        };
        self.memory.absorb(memory);
        let data_type = match expression {
            Expr::StringLiteral(_) | Expr::Param(_) => None,
            _ => crate::sql::binder::infer_expr_type(
                expression,
                &crate::types::Schema { fields: Vec::new() },
                &std::collections::HashMap::new(),
                &[],
            ),
        };
        Ok(Some(Constant { value, data_type }))
    }
}

impl Constant {
    fn new(value: Value, data_type: Option<DataType>) -> Self {
        Self { value, data_type }
    }

    /// The value with the date or time type it has. Text without a type is read
    /// as `column` reads it.
    fn typed_for(
        self,
        column: &DataType,
        session: &crate::types::extended::temporal::TemporalSession,
    ) -> Option<Value> {
        let Value::String(text) = self.value else {
            return Some(self.value);
        };
        let kind = |data_type: &DataType| match data_type.flattened() {
            DataType::Date => Some(ExtendedType::Date),
            DataType::Time => Some(ExtendedType::Time { precision: None }),
            DataType::Timestamp => Some(ExtendedType::Timestamp { precision: None }),
            DataType::Extended(kind) => Some(*kind),
            _ => None,
        };
        match (kind(column), self.data_type) {
            (None, _) => Some(Value::String(text)),
            (Some(column), None) => column.parse_text_in(&text, session).ok().map(Value::Typed),
            (Some(_), Some(data_type)) => kind(&data_type)?
                .parse_text_in(&text, session)
                .ok()
                .map(Value::Typed),
        }
    }
}

/// Comparisons of a `column` with values of its own type, all of which hold
/// when `column op value` does.
fn bounds_on(column: &DataType, op: BinaryOp, value: Value) -> Option<Bounds> {
    if value == Value::Null {
        return Some(vec![(BinaryOp::Eq, Value::Null)]);
    }
    let is_exact = match (column, &value) {
        (
            DataType::SmallInt | DataType::Int | DataType::BigInt,
            Value::Int64(_) | Value::Typed(TypedValue::Real(_) | TypedValue::Numeric(_)),
        )
        | (
            DataType::Float | DataType::Extended(ExtendedType::Real),
            Value::Int64(_)
            | Value::Float64(_)
            | Value::Typed(TypedValue::Real(_) | TypedValue::Numeric(_)),
        )
        | (
            DataType::Extended(ExtendedType::Numeric(_)),
            Value::Int64(_) | Value::Typed(TypedValue::Numeric(_)),
        )
        | (DataType::Boolean, Value::Bool(_))
        | (DataType::Text | DataType::Varchar { .. } | DataType::Name, Value::String(_))
        | (DataType::Date, Value::Typed(TypedValue::Date(_)))
        | (DataType::Time, Value::Typed(TypedValue::Time(_)))
        | (DataType::Timestamp, Value::Typed(TypedValue::Date(_) | TypedValue::Timestamp(_)))
        | (
            DataType::Extended(ExtendedType::TimestampTz { .. }),
            Value::Typed(TypedValue::TimestampTz(_)),
        ) => true,
        (DataType::SmallInt | DataType::Int | DataType::BigInt, Value::Float64(value)) => {
            value.abs() < LARGEST_EXACT_DOUBLE
        }
        (DataType::Enum(_), Value::Typed(TypedValue::Enum(_))) => op == BinaryOp::Eq,
        _ => false,
    };
    if is_exact {
        return Some(vec![(op, value)]);
    }
    match (column, value) {
        (DataType::Uuid, Value::String(text)) => {
            let id = uuid::Uuid::parse_str(&text).ok()?;
            Some(vec![(op, Value::String(id.to_string()))])
        }
        (DataType::Bytea, Value::String(text)) => {
            let bytes = cassie_storage::row_blob::canonical_bytea_text(&text).ok()?;
            Some(vec![(op, Value::String(bytes))])
        }
        (DataType::Date, Value::Typed(TypedValue::Timestamp(at))) => days_at(&op, at),
        (DataType::Date, Value::Typed(TypedValue::TimestampTz(at))) => around(
            &op,
            day_of(shifted(at, -ZONE_MARGIN)).map(TypedValue::Date)?,
            day_of(shifted(at, ZONE_MARGIN)).map(TypedValue::Date)?,
        ),
        (DataType::Timestamp, Value::Typed(TypedValue::TimestampTz(at))) => around(
            &op,
            TypedValue::Timestamp(shifted(at, -ZONE_MARGIN)),
            TypedValue::Timestamp(shifted(at, ZONE_MARGIN)),
        ),
        (
            DataType::Extended(ExtendedType::TimestampTz { .. }),
            Value::Typed(at @ (TypedValue::Timestamp(_) | TypedValue::Date(_))),
        ) => {
            let at = match at {
                TypedValue::Date(i32::MIN) => i64::MIN,
                TypedValue::Date(i32::MAX) => i64::MAX,
                TypedValue::Date(day) => i64::from(day).checked_mul(USECS_PER_DAY)?,
                TypedValue::Timestamp(at) => at,
                _ => return None,
            };
            around(
                &op,
                TypedValue::TimestampTz(shifted(at, -ZONE_MARGIN)),
                TypedValue::TimestampTz(shifted(at, ZONE_MARGIN)),
            )
        }
        _ => None,
    }
}

/// Bounds for a comparison with a value somewhere from `first` to `last`.
fn around(op: &BinaryOp, first: TypedValue, last: TypedValue) -> Option<Bounds> {
    let first = (BinaryOp::Gte, Value::Typed(first));
    let last = (BinaryOp::Lte, Value::Typed(last));
    match op {
        BinaryOp::Eq => Some(vec![first, last]),
        BinaryOp::Gt | BinaryOp::Gte => Some(vec![first]),
        BinaryOp::Lt | BinaryOp::Lte => Some(vec![last]),
        _ => None,
    }
}

/// The days whose midnight compares with the timestamp `at` as `op` asks.
fn days_at(op: &BinaryOp, at: i64) -> Option<Bounds> {
    let is_midnight = matches!(at, i64::MIN | i64::MAX) || at.rem_euclid(USECS_PER_DAY) == 0;
    let day = Value::Typed(TypedValue::Date(day_of(at)?));
    let op = match op {
        BinaryOp::Eq if !is_midnight => return Some(vec![(BinaryOp::Eq, Value::Null)]),
        BinaryOp::Gte if !is_midnight => BinaryOp::Gt,
        BinaryOp::Lt if !is_midnight => BinaryOp::Lte,
        op => op.clone(),
    };
    Some(vec![(op, day)])
}

fn day_of(at: i64) -> Option<i32> {
    match at {
        i64::MIN => Some(i32::MIN),
        i64::MAX => Some(i32::MAX),
        at => i32::try_from(at.div_euclid(USECS_PER_DAY)).ok(),
    }
}

/// `at` moved by `micros`. The infinities stay where they are, and no other
/// time becomes one.
fn shifted(at: i64, micros: i64) -> i64 {
    match at {
        i64::MIN | i64::MAX => at,
        at => at.saturating_add(micros).clamp(i64::MIN + 1, i64::MAX - 1),
    }
}

/// The text that every match of a `LIKE` pattern starts with, and whether the
/// pattern matches nothing else.
fn literal_start(pattern: &str, escape: Option<char>) -> (String, bool) {
    let mut start = String::new();
    let mut characters = pattern.chars();
    while let Some(character) = characters.next() {
        if Some(character) == escape {
            match characters.next() {
                Some(escaped) => start.push(escaped),
                None => return (start, false),
            }
        } else if matches!(character, '%' | '_') {
            return (start, false);
        } else {
            start.push(character);
        }
    }
    (start, true)
}

/// The least text that sorts after every text that starts with `start`.
fn text_after(start: &str) -> Option<String> {
    let mut characters = start.chars().collect::<Vec<_>>();
    while let Some(last) = characters.pop() {
        let next = (last..=char::MAX).nth(1);
        if let Some(next) = next {
            characters.push(next);
            return Some(characters.into_iter().collect());
        }
    }
    None
}

/// The column that a side of a comparison reads, also where the binder made
/// both sides doubles.
fn compared_column(side: &Expr) -> Option<&str> {
    match cassie_sql::definition_guard::original_operand(side).unwrap_or(side) {
        Expr::Column(column) => Some(column),
        _ => None,
    }
}

/// `condition`, unless the planner takes it for a comparison that an index can
/// apply. Here it cannot, and leaving it out only finds more rows.
fn without_misread_comparison(condition: &Expr) -> Cow<'_, Expr> {
    if cassie_planner::physical::is_comparison(condition) {
        Cow::Owned(Expr::BoolLiteral(true))
    } else {
        Cow::Borrowed(condition)
    }
}

fn reads_a_row(expression: &Expr) -> bool {
    matches!(
        expression,
        Expr::Column(_) | Expr::Exists(_) | Expr::Subquery(_)
    ) || expression.any_child(reads_a_row)
}

fn reversed(op: &BinaryOp) -> Option<BinaryOp> {
    Some(match op {
        BinaryOp::Eq | BinaryOp::IsNotDistinctFrom => op.clone(),
        BinaryOp::Lt => BinaryOp::Gt,
        BinaryOp::Lte => BinaryOp::Gte,
        BinaryOp::Gt => BinaryOp::Lt,
        BinaryOp::Gte => BinaryOp::Lte,
        _ => return None,
    })
}

fn joined(left: Expr, op: &BinaryOp, right: Expr) -> Expr {
    Expr::Binary {
        left: Box::new(left),
        op: op.clone(),
        right: Box::new(right),
    }
}
