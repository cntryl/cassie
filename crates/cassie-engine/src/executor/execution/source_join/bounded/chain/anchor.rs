//! Choose exact integer index bounds for the first relation in a join chain.

use crate::catalog::CatalogQueryIndexes;
use cassie_core::request::accounted::AccountedVec;
use cassie_storage::adapter::QueryStorageRequest;

use crate::catalog::{IndexKind, IndexMeta};
use crate::executor::execution::index_read::index_trailing_keys_not_null;
use crate::sql::ColumnIdentifierPath;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_storage::adapter::{ScalarIndexBound, ScalarIndexScanRequest};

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
    Pair(i64, i64),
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
            Self::Pair(first, second) => ScalarIndexScanRequest {
                equality_prefix: vec![first.into(), second.into()],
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
            Self::Pair(..) => INTEGER_PROBE_BYTES * 2,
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
            Self::Equality(_) | Self::Pair(..) => {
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
            Self::Equality(_) | Self::Pair(..) => 2,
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
            .iter()
            .filter_map(|index| {
                let seek = match_index(env, relation, index)?;
                Some(Self {
                    index: index.clone(),
                    seek,
                })
            })
            .max_by_key(|anchor| anchor.seek.score())
    }

    pub(super) fn row_ids(
        &self,
        env: &SourceExecutionEnv<'_>,
    ) -> Result<AccountedVec<String>, QueryError> {
        let memory = env.controls.request_memory();
        let _probe_memory = env
            .controls
            .reserve_query_memory(self.seek.scratch_bytes())?;
        let mut ids = AccountedVec::<String>::try_new(memory).map_err(CassieError::from)?;
        env.cassie.midge.visit_scalar_index_ids(
            &self.index,
            &self.seek.request(),
            &env.controls.storage_request(),
            |id| {
                #[cfg(test)]
                let _pressure = super::control_tests::at(
                    env.controls,
                    super::control_tests::Step::Collect(ids.len()),
                )?;
                ids.try_push_with(id.capacity(), || id)
                    .map_err(CassieError::from)?;
                Ok::<_, QueryError>(true)
            },
        )?;
        Ok(ids)
    }
}

impl Anchor {
    /// Whether the seek visits fewer than `limit` index entries. The visit
    /// stops at `limit`, so the answer costs at most that many entries.
    pub(super) fn visits_fewer_than(
        &self,
        env: &SourceExecutionEnv<'_>,
        limit: u64,
    ) -> Result<bool, QueryError> {
        Ok(env.cassie.midge.scalar_index_entries_below(
            &self.index,
            &self.seek.request(),
            &env.controls.storage_request(),
            limit,
        )?)
    }
}

/// The most candidate IDs sorted in one uninterruptible call. Past it the
/// sort could outlast a deadline, so the heap sort below checks as it goes.
pub(super) const DIRECT_SORT_LIMIT: usize = 16_384;

/// In-place sorts need no second directory. Small sets sort in one call after
/// a single interruption check; large sets use a heap sort that can stop
/// mid-sift.
pub(super) fn restore_order(
    ids: &mut [String],
    controls: &QueryExecutionControls,
) -> Result<(), QueryError> {
    if ids.len() <= DIRECT_SORT_LIMIT {
        #[cfg(test)]
        let _pressure = super::control_tests::at(controls, super::control_tests::Step::Order)?;
        controls.check_interruption()?;
        ids.sort_unstable();
        return Ok(());
    }
    for root in (0..ids.len() / 2).rev() {
        sift(ids, root, controls)?;
    }
    for end in (1..ids.len()).rev() {
        ids.swap(0, end);
        #[cfg(test)]
        let _pressure = super::control_tests::at(controls, super::control_tests::Step::Order)?;
        controls.check_interruption_at(ids.len() - end)?;
        sift(&mut ids[..end], 0, controls)?;
    }
    Ok(())
}

fn sift(
    ids: &mut [String],
    mut root: usize,
    controls: &QueryExecutionControls,
) -> Result<(), QueryError> {
    while root < ids.len() / 2 {
        controls.check_canceled()?;
        let mut child = 2 * root + 1;
        if child + 1 < ids.len() && ids[child] < ids[child + 1] {
            child += 1;
        }
        if ids[root] >= ids[child] {
            break;
        }
        ids.swap(root, child);
        root = child;
    }
    Ok(())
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
