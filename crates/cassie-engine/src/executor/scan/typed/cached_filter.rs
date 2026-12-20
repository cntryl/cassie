//! Literal integer predicates that complete aggregates may apply before cache transport.

use std::ops::RangeInclusive;

use crate::sql::ast::{BinaryOp, Expr};
use crate::types::DataType;
use cassie_storage::adapter::LanePage;

use super::TypedScanStream;

pub(super) struct CachedFilter {
    pub(super) column: usize,
    pub(super) bounds: RangeInclusive<i64>,
    examined_rows: usize,
    transported_rows: usize,
    last_packed_bound: Option<usize>,
    completed: bool,
}

impl TypedScanStream<'_> {
    /// Only complete aggregate inputs use this hint. The caller still applies WHERE.
    pub(crate) fn pack_cached_integer_where(
        &mut self,
        predicate: &Expr,
        matches_column: impl Fn(&str, &str) -> bool,
    ) {
        let Some((reference, bounds)) = integer_where(predicate) else {
            return;
        };
        if !self.schema.iter().all(|(_, kind)| integer_type(kind)) {
            return;
        }
        let mut candidates = self
            .schema
            .iter()
            .enumerate()
            .filter(|(_, (name, _))| matches_column(reference, name));
        if let (Some((column, _)), None) = (candidates.next(), candidates.next()) {
            self.cached_filter = Some(CachedFilter {
                column,
                bounds,
                examined_rows: 0,
                transported_rows: 0,
                last_packed_bound: None,
                completed: false,
            });
        }
    }

    pub(crate) fn packed_examined_rows(&self) -> Option<usize> {
        self.cached_filter
            .as_ref()
            .filter(|filter| filter.completed)
            .map(|filter| filter.examined_rows)
    }

    /// The transport bound of the most recently emitted packed batch.
    pub(crate) fn packed_batch_bound(&self) -> Option<usize> {
        self.cached_filter.as_ref()?.last_packed_bound
    }
}

impl CachedFilter {
    pub(super) fn record_page(&mut self, page: &LanePage, limit: usize) {
        self.last_packed_bound = (page.is_packed() && page.rows() > 0).then_some(limit);
        if !page.is_packed() || self.completed {
            return;
        }
        self.examined_rows += page.examined_rows();
        self.transported_rows += page.rows();
        if page.rows() == 0 {
            self.completed = true;
            tracing::trace!(target: "cassie::typed_profile",
                event = "typed_cached_lane_selection_complete",
                examined_rows = self.examined_rows,
                transported_rows = self.transported_rows,
            );
        }
    }
}

fn integer_where(predicate: &Expr) -> Option<(&str, RangeInclusive<i64>)> {
    match predicate {
        Expr::Binary {
            left,
            op: BinaryOp::Eq,
            right,
        } => {
            let (Expr::Column(column), Expr::IntegerLiteral(value)) =
                (left.as_ref(), right.as_ref())
            else {
                return None;
            };
            Some((column, *value..=*value))
        }
        Expr::Between {
            expr,
            low,
            high,
            negated: false,
            symmetric: false,
        } => {
            let (Expr::Column(column), Expr::IntegerLiteral(low), Expr::IntegerLiteral(high)) =
                (expr.as_ref(), low.as_ref(), high.as_ref())
            else {
                return None;
            };
            (low <= high).then_some((column, *low..=*high))
        }
        _ => None,
    }
}

const fn integer_type(kind: &DataType) -> bool {
    matches!(kind, DataType::SmallInt | DataType::Int | DataType::BigInt)
}
