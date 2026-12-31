//! The timestamps a filter allows, and the index buckets that hold them.
//!
//! The filter stays the authority on the rows. A bound only has to be no
//! tighter than the filter, so a constant that is not certain to name one
//! instant leaves its end of the range open.

use super::{BinaryOp, DataType, Expr, Value};
use crate::types::extended::ExtendedType;
use crate::types::temporal::{is_canonical_timestamp_text, postgres_instant, timestamp_instant};
use crate::types::TypedValue;
use cassie_storage::adapter::time_series_indexes::TimeSeriesIndexScanHit;

/// Seconds and nanoseconds since the Unix epoch, as the index stores them.
type Instant = (i64, u32);

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct TimestampRange {
    lower: Option<Instant>,
    upper: Option<Instant>,
    upper_exclusive: bool,
}

/// The column a range is on.
pub(super) struct RangeColumn<'a> {
    pub(super) field: &'a str,
    pub(super) data_type: &'a DataType,
    pub(super) params: &'a [Value],
}

impl TimestampRange {
    /// The range that the conjunctions of `filter` leave for the column.
    pub(super) fn from_filter(filter: &Expr, column: &RangeColumn<'_>) -> Self {
        match filter {
            Expr::Binary {
                left,
                op: BinaryOp::And,
                right,
            } => Self::from_filter(left, column).intersect(Self::from_filter(right, column)),
            Expr::Binary { left, op, right } => {
                Self::from_comparison(left, op, right, column).unwrap_or_default()
            }
            Expr::Between {
                expr,
                low,
                high,
                negated: false,
                symmetric: false,
            } if column.is_named_by(expr) => Self {
                lower: column.instant(low),
                upper: column.instant(high),
                upper_exclusive: false,
            },
            _ => Self::default(),
        }
    }

    fn from_comparison(
        left: &Expr,
        op: &BinaryOp,
        right: &Expr,
        column: &RangeColumn<'_>,
    ) -> Option<Self> {
        let (op, constant) = if column.is_named_by(left) {
            (op.clone(), right)
        } else if column.is_named_by(right) {
            let mirrored = match op {
                BinaryOp::Gt => BinaryOp::Lt,
                BinaryOp::Gte => BinaryOp::Lte,
                BinaryOp::Lt => BinaryOp::Gt,
                BinaryOp::Lte => BinaryOp::Gte,
                other => other.clone(),
            };
            (mirrored, left)
        } else {
            return None;
        };
        let bound = column.instant(constant)?;
        match op {
            BinaryOp::Gt | BinaryOp::Gte => Some(Self {
                lower: Some(bound),
                ..Self::default()
            }),
            BinaryOp::Lt | BinaryOp::Lte => Some(Self {
                upper: Some(bound),
                upper_exclusive: matches!(op, BinaryOp::Lt),
                ..Self::default()
            }),
            BinaryOp::Eq => Some(Self {
                lower: Some(bound),
                upper: Some(bound),
                upper_exclusive: false,
            }),
            _ => None,
        }
    }

    fn intersect(self, other: Self) -> Self {
        let (upper, upper_exclusive) = match (self.upper, other.upper) {
            (Some(left), Some(right)) if left < right => (Some(left), self.upper_exclusive),
            (Some(left), Some(right)) if right < left => (Some(right), other.upper_exclusive),
            (Some(left), Some(_)) => (Some(left), self.upper_exclusive || other.upper_exclusive),
            (Some(left), None) => (Some(left), self.upper_exclusive),
            (None, right) => (right, other.upper_exclusive),
        };
        Self {
            // `None` orders before every instant.
            lower: self.lower.max(other.lower),
            upper,
            upper_exclusive,
        }
    }

    /// The hits within the range, counting both of its ends.
    pub(super) fn prune(&self, hits: Vec<TimeSeriesIndexScanHit>) -> Vec<TimeSeriesIndexScanHit> {
        hits.into_iter()
            .filter(|hit| {
                self.lower.is_none_or(|lower| hit.instant >= lower)
                    && self.upper.is_none_or(|upper| hit.instant <= upper)
            })
            .collect()
    }

    /// Whether every entry after one at `instant` is past the range.
    pub(super) fn ends_before(&self, instant: Instant) -> bool {
        self.upper.is_some_and(|upper| instant > upper)
    }

    /// The first bucket start to read and the first one to leave out, for
    /// buckets of `width` seconds. The infinities are buckets of their own at
    /// the ends.
    pub(super) fn bucket_bounds(&self, width: i64) -> (Option<i64>, Option<i64>) {
        let start = |seconds: i64| match seconds {
            i64::MIN | i64::MAX => seconds,
            _ => seconds.div_euclid(width).saturating_mul(width),
        };
        let lower = self.lower.map(|(seconds, _)| start(seconds));
        let upper = self.upper.and_then(|(seconds, nanos)| match seconds {
            i64::MAX => None,
            i64::MIN => Some(i64::MIN + 1),
            _ => {
                let bucket = start(seconds);
                // An exclusive bound at the start of a bucket ends there. Every
                // other one needs its own bucket, and pruning does the rest.
                if self.upper_exclusive && nanos == 0 && bucket == seconds {
                    Some(bucket)
                } else {
                    bucket.checked_add(width)
                }
            }
        });
        (lower, upper)
    }
}

impl RangeColumn<'_> {
    fn is_named_by(&self, expr: &Expr) -> bool {
        matches!(expr, Expr::Column(column) if crate::sql::ColumnIdentifierPath::matches_stored_field(column, self.field))
    }

    /// The instant `constant` names when the filter compares it with the column.
    fn instant(&self, constant: &Expr) -> Option<Instant> {
        match constant {
            Expr::StringLiteral(text) => self.instant_of_text(text),
            // The binder keeps the type on a constant it has rewritten.
            Expr::Cast {
                expr, data_type, ..
            } if self.takes_unrounded(data_type) => self.instant(expr),
            Expr::Param(index) => match self.params.get(*index)? {
                Value::String(text) => self.instant_of_text(text),
                Value::Typed(TypedValue::Timestamp(micros)) if !self.has_time_zone() => {
                    Some(postgres_instant(*micros))
                }
                Value::Typed(TypedValue::TimestampTz(micros)) if self.has_time_zone() => {
                    Some(postgres_instant(*micros))
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// Only text in a form that the column stores, which every session reads
    /// alike.
    fn instant_of_text(&self, text: &str) -> Option<Instant> {
        let stored = is_canonical_timestamp_text(text)
            || crate::types::stored_text::stored_text_in_every_session(
                text,
                &self.unrounded_type(),
            )
            .is_some_and(|stored| stored == text);
        stored.then(|| timestamp_instant(text)).flatten()
    }

    fn has_time_zone(&self) -> bool {
        matches!(
            self.data_type.flattened(),
            DataType::Extended(ExtendedType::TimestampTz { .. })
        )
    }

    /// The type of the column without its precision, which its constants take.
    fn unrounded_type(&self) -> DataType {
        match self.data_type.flattened() {
            DataType::Extended(ExtendedType::Timestamp { .. }) => {
                DataType::Extended(ExtendedType::Timestamp { precision: None })
            }
            DataType::Extended(ExtendedType::TimestampTz { .. }) => {
                DataType::Extended(ExtendedType::TimestampTz { precision: None })
            }
            other => other.clone(),
        }
    }

    /// Whether a cast to `target` leaves the value of a constant as it is.
    fn takes_unrounded(&self, target: &DataType) -> bool {
        let target = target.flattened();
        *target == self.unrounded_type()
            || (matches!(target, DataType::Timestamp) && !self.has_time_zone())
    }
}
