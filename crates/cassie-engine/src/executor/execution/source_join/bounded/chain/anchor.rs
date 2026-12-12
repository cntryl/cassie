//! Choose exact integer index bounds for the first relation in a join chain.

use cassie_core::request::accounted::{AccountedVec, AccountingError};

use crate::app::CassieError;
use crate::catalog::{IndexKind, IndexMeta};
use crate::executor::execution::index_read::index_trailing_keys_not_null;
use crate::midge::adapter::{ScalarIndexBound, ScalarIndexScanRequest};
use crate::sql::ColumnIdentifierPath;

use super::{
    integer_predicate, Expr, QueryError, Relation, SourceExecutionEnv, INTEGER_PROBE_BYTES,
};

pub(super) struct Anchor {
    pub(super) index: IndexMeta,
    pub(super) seek: Seek,
}

#[derive(Clone, Copy)]
pub(super) enum Seek {
    Equality(i64),
    Prefix(i64),
    Range { prefix: i64, low: i64, high: i64 },
}

impl Seek {
    pub(super) fn request(self) -> ScalarIndexScanRequest {
        match self {
            Self::Equality(key) | Self::Prefix(key) => ScalarIndexScanRequest {
                equality_prefix: vec![key.into()],
                ..Default::default()
            },
            Self::Range { prefix, low, high } => ScalarIndexScanRequest {
                equality_prefix: vec![prefix.into()],
                lower_bound: Some(inclusive_bound(low)),
                upper_bound: Some(inclusive_bound(high)),
                ..Default::default()
            },
        }
    }

    pub(super) const fn scratch_bytes(self) -> usize {
        match self {
            Self::Equality(_) | Self::Prefix(_) => INTEGER_PROBE_BYTES,
            // Both bound scalars own JSON numbers and their encoding scratch.
            Self::Range { .. } => INTEGER_PROBE_BYTES * 3,
        }
    }

    pub(super) fn record(
        self,
        env: &SourceExecutionEnv<'_>,
        relation: &Relation<'_>,
        index: &IndexMeta,
        entries: usize,
    ) {
        let runtime = &env.cassie.runtime;
        match self {
            Self::Equality(_) => {
                runtime.record_read_path_index_seek(relation.collection, entries, &index.name);
            }
            Self::Prefix(_) => {
                runtime.record_read_path_prefix_scan(relation.collection, entries, &index.name);
            }
            Self::Range { .. } => {
                runtime.record_read_path_range_scan(relation.collection, entries, &index.name);
            }
        }
    }

    fn score(self) -> u8 {
        match self {
            Self::Equality(_) => 2,
            Self::Range { .. } => 1,
            Self::Prefix(_) => 0,
        }
    }
}

impl Anchor {
    pub(super) fn select(env: &SourceExecutionEnv<'_>, relation: &Relation<'_>) -> Option<Self> {
        if !relation
            .predicates
            .iter()
            .any(|(term, _)| integer_predicate(term).is_some_and(|(_, key)| key.is_some()))
        {
            return None;
        }
        env.cassie
            .catalog
            .list_query_indexes(relation.collection)
            .into_iter()
            .filter_map(|index| {
                let seek = match_index(env, relation, &index)?;
                Some(Self { index, seek })
            })
            .max_by_key(|anchor| anchor.seek.score())
    }

    pub(super) fn row_ids(
        &self,
        env: &SourceExecutionEnv<'_>,
    ) -> Result<Option<AccountedVec<String>>, QueryError> {
        let memory = env.controls.request_memory();
        let Ok(_probe_memory) = memory.reserve(self.seek.scratch_bytes()) else {
            return Ok(None);
        };
        let mut ids = AccountedVec::<String>::try_new(memory).map_err(CassieError::from)?;
        let mut admitted = true;
        let scan = env.cassie.midge.visit_scalar_index_documents(
            &self.index,
            &self.seek.request(),
            &env.controls.storage_request(),
            |hit| match ids.try_push_with(hit.id.capacity(), || hit.id) {
                Ok(()) => Ok::<_, QueryError>(true),
                Err(AccountingError::Budget(_)) => {
                    admitted = false;
                    Ok(false)
                }
                Err(error) => Err(CassieError::from(error).into()),
            },
        );
        // An incomplete candidate directory cannot drive the join. Budget
        // refusal can also happen in storage before it calls the visitor.
        match scan {
            Ok(()) => Ok(admitted.then_some(ids)),
            Err(error) if super::super::is_temp_budget_error(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

fn match_index(
    env: &SourceExecutionEnv<'_>,
    relation: &Relation<'_>,
    index: &IndexMeta,
) -> Option<Seek> {
    if index.kind != IndexKind::Scalar
        || index.predicate.is_some()
        || !index.normalized_expressions().is_empty()
        || !relation.can_use_integer_index(env, index)
        || !index_trailing_keys_not_null(env.cassie, relation.collection, index)
    {
        return None;
    }
    let fields = index.normalized_fields();
    let first = fields.first()?;
    let key = relation
        .predicates
        .iter()
        .filter(|(_, reference)| ColumnIdentifierPath::matches_stored_field(reference, first))
        .find_map(|(term, _)| integer_predicate(term)?.1)?;
    if index.unique && fields.len() == 1 {
        return Some(Seek::Equality(key));
    }
    if !index.access_method().eq_ignore_ascii_case("btree") || !ascending_key(index, 0) {
        return None;
    }
    let range = fields
        .get(1)
        .filter(|_| ascending_key(index, 1))
        .and_then(|field| {
            relation
                .predicates
                .iter()
                .filter(|(_, reference)| {
                    ColumnIdentifierPath::matches_stored_field(reference, field)
                })
                .find_map(|(term, _)| inclusive_integer_range(term))
        });
    Some(match range {
        Some((low, high)) => Seek::Range {
            prefix: key,
            low,
            high,
        },
        None => Seek::Prefix(key),
    })
}

fn ascending_key(index: &IndexMeta, position: usize) -> bool {
    index
        .key_option(position, "order")
        .is_none_or(|order| order.eq_ignore_ascii_case("asc"))
}

fn inclusive_integer_range(term: &Expr) -> Option<(i64, i64)> {
    let Expr::Between {
        low,
        high,
        negated: false,
        symmetric: false,
        ..
    } = term
    else {
        return None;
    };
    let (Expr::IntegerLiteral(low), Expr::IntegerLiteral(high)) = (low.as_ref(), high.as_ref())
    else {
        return None;
    };
    // A reversed BETWEEN stays as a residual above a valid equality prefix.
    (low <= high).then_some((*low, *high))
}

fn inclusive_bound(value: i64) -> ScalarIndexBound {
    ScalarIndexBound {
        value: value.into(),
        inclusive: true,
    }
}
