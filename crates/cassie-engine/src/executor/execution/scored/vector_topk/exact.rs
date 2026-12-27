use cassie_executor::retrieval::ranked_candidate::{compare_ranked_candidates, RankedCandidate};
use cassie_executor::retrieval::vector_page_rows::{direct_page_rows, exact_page_rows};
use cassie_storage::adapter::QueryStorageRequest;
use std::collections::HashMap;
use std::time::Instant;

use crate::app::{Cassie, CassieSession};
use crate::catalog::FunctionMeta;
use crate::executor::batch::{self, BatchRow};
use crate::sql::ast::Expr;
use crate::types::Value;
use cassie_runtime::controls::test_pause::scoring::QueryScoringTestBoundary;
use cassie_runtime::controls::QueryExecutionControls;

use super::super::found_rows::{ConditionRows, Evaluation};
use super::candidate::{candidate_sort_value, vector_rows_from_top, AccountedVectorTopK};
use super::{
    adaptive_candidate_decision, record_adaptive_candidate_decision, vector_from_json,
    VectorDistanceTopKSpec,
};
use super::{filter, scan, value_to_vector, vector_prefilter_supported, QueryError};

pub(super) struct ExactVectorRequest<'a> {
    pub(super) source: Option<(
        &'a super::super::super::source::SourceExecutionEnv<'a>,
        &'a super::QuerySource,
    )>,
    pub(super) session: Option<&'a CassieSession>,
    pub(super) stored_vector_field: &'a str,
    pub(super) user_functions: &'a HashMap<String, FunctionMeta>,
    pub(super) params: &'a [Value],
    pub(super) filter_expr: Option<&'a Expr>,
    pub(super) controls: &'a QueryExecutionControls,
}

impl<'a> ExactVectorRequest<'a> {
    fn evaluation(&self) -> Evaluation<'a> {
        Evaluation {
            session: self.session,
            user_functions: self.user_functions,
            params: self.params,
            controls: self.controls,
            source: self.source,
        }
    }
}

pub(super) fn execute_exact_vector_top_k(
    cassie: &Cassie,
    spec: &VectorDistanceTopKSpec,
    request: &ExactVectorRequest<'_>,
    started_at: Instant,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let rows = run_exact_vector_top_k(cassie, spec, request, started_at)?;
    if rows.is_some() {
        super::diagnostics::record_exact_fallback_duration(
            cassie,
            spec,
            request.stored_vector_field,
            started_at,
        )?;
    }
    Ok(rows)
}

fn run_exact_vector_top_k(
    cassie: &Cassie,
    spec: &VectorDistanceTopKSpec,
    request: &ExactVectorRequest<'_>,
    started_at: Instant,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let top_needed = spec.top_needed();
    let adaptive = adaptive_candidate_decision(cassie, &spec.collection, top_needed)?;
    if let StreamOutcome::Selected(top, top_memory, counts) =
        stream_exact_vector_candidates(cassie, spec, request, StreamMode::Sql)?
    {
        let final_candidate_count = counts.scored;
        let rows = vector_rows_from_top(top, spec);
        drop(top_memory);
        cassie.runtime.record_vector_execution(
            request.controls,
            started_at.elapsed(),
            final_candidate_count,
            rows.len(),
        );
        record_adaptive_candidate_decision(cassie, &adaptive, final_candidate_count, rows.len());
        return Ok(Some(rows));
    }

    let schema = cassie.catalog.get_schema(&spec.collection).ok_or_else(|| {
        QueryError::General(format!("collection '{}' not found", spec.collection))
    })?;
    let mut candidates = batch::flatten_batches(scan::scan(
        cassie,
        request.session,
        &spec.collection,
        request.controls,
    )?);
    if let Some(filter_expr) = request.filter_expr {
        if !vector_prefilter_supported(filter_expr, &schema) {
            return Ok(None);
        }
        let before = candidates.len();
        candidates = filter::filter_rows(
            candidates,
            filter_expr,
            request.params,
            None,
            request.user_functions,
            request.session,
        )?;
        cassie
            .runtime
            .record_vector_prefilter_usage(before, candidates.len(), None);
    }

    let mut final_candidate_count = 0usize;
    let mut top = AccountedVectorTopK::try_new(request.controls)?;
    for candidate in candidates {
        super::super::super::check_timeout(request.controls)?;
        let Some(value) = candidate
            .get(request.stored_vector_field)
            .filter(|value| !value.is_null())
        else {
            continue;
        };
        let vector = value_to_vector(value).unwrap_or_default();
        validate_exact_vector(spec, &vector)?;
        final_candidate_count = final_candidate_count.saturating_add(1);
        let score = spec.exact_distance(&vector);
        top.try_push(
            RankedCandidate {
                sort_value: candidate_sort_value(&spec.direction, score),
                score,
                id: candidate
                    .get(crate::types::row_identity::ROW_IDENTITY_COLUMN)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            },
            top_needed,
        )?;
        request
            .controls
            .scored_candidate(QueryScoringTestBoundary::ExactVector)?;
    }
    super::super::super::check_timeout(request.controls)?;
    let (top, top_memory) = top.into_parts();
    let rows = vector_rows_from_top(top, spec);
    drop(top_memory);
    cassie.runtime.record_vector_execution(
        request.controls,
        started_at.elapsed(),
        final_candidate_count,
        rows.len(),
    );
    record_adaptive_candidate_decision(cassie, &adaptive, final_candidate_count, rows.len());
    Ok(Some(rows))
}

/// How the streamed exact scan treats rows it cannot score.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum StreamMode {
    /// The vector-top-k SQL shape: the result is the whole answer, so an invalid vector is an
    /// error and rows without a vector are dropped.
    Sql,
    /// Candidate selection for a general query shape. Anything the generic executor would answer
    /// differently (an invalid vector, or an under-filled answer that would include NULL-vector
    /// rows) declines so the generic path produces its own result or diagnostic.
    Candidates,
}

pub(super) enum StreamOutcome {
    /// The cursor or the transaction overlay does not allow streaming.
    Unavailable,
    /// Streaming ran but the generic executor must answer.
    Declined,
    Selected(
        std::collections::BinaryHeap<RankedCandidate>,
        cassie_runtime::controls::QueryMemoryReservation,
        ScanCounts,
    ),
}

/// Rows the streamed scan visited and the rows it scored.
#[derive(Clone, Copy)]
pub(super) struct ScanCounts {
    scanned: usize,
    scored: usize,
}

/// Ranked ids selected by a streamed exact scan, with the reservation that still covers them.
pub(crate) struct ExactCandidates {
    ranked: Vec<RankedCandidate>,
    memory: cassie_runtime::controls::QueryMemoryReservation,
    scanned: usize,
}

impl ExactCandidates {
    /// The candidates of an index search, whose rows hold an id and its distance.
    pub(super) fn from_ranked_rows(
        rows: Vec<BatchRow>,
        controls: &QueryExecutionControls,
    ) -> Result<Self, QueryError> {
        let mut memory = controls
            .reserve_query_memory(rows.len().saturating_mul(size_of::<RankedCandidate>()))?;
        let scanned = rows.len();
        let mut ranked = Vec::with_capacity(scanned);
        for row in rows {
            let (entries, _) = row.into_parts();
            let mut values = entries.into_iter().map(|(_, value)| value);
            if let (Some(Value::String(id)), Some(Value::Float64(score))) =
                (values.next(), values.next())
            {
                memory.try_grow(id.len())?;
                ranked.push(RankedCandidate {
                    sort_value: score,
                    score,
                    id,
                });
            }
        }
        Ok(Self {
            ranked,
            memory,
            scanned,
        })
    }

    /// Rows the scan visited before the filter, the figure the generic scan reports.
    pub(crate) const fn scanned_rows(&self) -> usize {
        self.scanned
    }

    /// Candidate ids in storage-key order, with the reservation covering them.
    pub(crate) fn into_sorted_ids(
        self,
    ) -> (
        Vec<String>,
        cassie_runtime::controls::QueryMemoryReservation,
    ) {
        let mut ids = self
            .ranked
            .into_iter()
            .map(|candidate| candidate.id)
            .collect::<Vec<_>>();
        ids.sort_unstable();
        (ids, self.memory)
    }
}

/// Selects the ranked exact top candidates for a general query shape without materializing rows.
pub(super) fn select_exact_candidates(
    cassie: &Cassie,
    spec: &VectorDistanceTopKSpec,
    request: &ExactVectorRequest<'_>,
) -> Result<Option<ExactCandidates>, QueryError> {
    let adaptive = adaptive_candidate_decision(cassie, &spec.collection, spec.top_needed())?;
    let StreamOutcome::Selected(top, memory, counts) =
        stream_exact_vector_candidates(cassie, spec, request, StreamMode::Candidates)?
    else {
        return Ok(None);
    };
    let mut ranked = top.into_vec();
    ranked.sort_by(compare_ranked_candidates);
    // The generic plan metrics record the vector execution once the projected rows exist.
    record_adaptive_candidate_decision(cassie, &adaptive, counts.scored, ranked.len());
    Ok(Some(ExactCandidates {
        ranked,
        memory,
        scanned: counts.scanned,
    }))
}

fn stream_decode(request: &ExactVectorRequest<'_>) -> cassie_storage::adapter::RowDecode {
    if request.filter_expr.is_some() {
        cassie_storage::adapter::RowDecode::Full
    } else {
        cassie_storage::adapter::RowDecode::ProjectedHistorical(vec![
            crate::sql::ColumnIdentifierPath::from_field_name(request.stored_vector_field)
                .canonical_sql(),
        ])
    }
}

fn stream_exact_vector_candidates(
    cassie: &Cassie,
    spec: &VectorDistanceTopKSpec,
    request: &ExactVectorRequest<'_>,
    mode: StreamMode,
) -> Result<StreamOutcome, QueryError> {
    if super::super::has_private_search_rows(cassie, request.session, &spec.collection) {
        return Ok(StreamOutcome::Unavailable);
    }
    let Some(mut cursor) = cassie
        .midge
        .open_row_cursor(&spec.collection, stream_decode(request))?
    else {
        return Ok(StreamOutcome::Unavailable);
    };
    let schema = cassie.catalog.get_schema(&spec.collection);
    let prefilter_supported = request.filter_expr.is_none_or(|filter_expr| {
        schema
            .as_ref()
            .is_some_and(|schema| vector_prefilter_supported(filter_expr, schema))
    });
    if mode == StreamMode::Candidates && !prefilter_supported {
        return Ok(StreamOutcome::Declined);
    }
    let condition = ConditionRows::new(request.filter_expr, schema.as_ref(), request.evaluation())?;
    let mut ranker = Ranker::try_new(spec, mode, request.controls)?;
    let mut scanned_count = 0usize;
    let direct = if prefilter_supported {
        cursor.vector_column(request.stored_vector_field)
    } else {
        None
    };
    if let Some(column) = direct {
        let page_rows = direct_page_rows(spec.query.len());
        let mut state = super::exact_direct::DirectScan {
            cursor: &mut cursor,
            column: &column,
            ranker: &mut ranker,
            scanned: &mut scanned_count,
        };
        if !super::exact_direct::rank_direct_pages(
            cassie,
            &mut state,
            (request, &condition),
            page_rows,
        )? {
            return Ok(StreamOutcome::Declined);
        }
    } else {
        let page_rows = exact_page_rows(spec.query.len());
        loop {
            let documents = cursor.next_documents(
                &cassie.midge,
                page_rows,
                &request.controls.storage_request(),
            )?;
            if documents.is_empty() {
                break;
            }
            for document in documents {
                super::super::super::check_timeout(request.controls)?;
                scanned_count = scanned_count.saturating_add(1);
                if !condition.holds(&document.id, &document.payload)? {
                    continue;
                }
                let value = document
                    .payload
                    .get(request.stored_vector_field)
                    .filter(|value| !value.is_null());
                if !ranker.rank_stored(request.controls, &document.id, value)? {
                    return Ok(StreamOutcome::Declined);
                }
            }
        }
    }
    finish_stream(cassie, request, ranker, scanned_count)
}

/// Ranks scored vectors into the bounded top-k heap and counts the rows it cannot score.
pub(super) struct Ranker<'a> {
    spec: &'a VectorDistanceTopKSpec,
    mode: StreamMode,
    top: AccountedVectorTopK,
    candidate_count: usize,
    unscored_count: usize,
}

impl<'a> Ranker<'a> {
    pub(super) fn try_new(
        spec: &'a VectorDistanceTopKSpec,
        mode: StreamMode,
        controls: &QueryExecutionControls,
    ) -> Result<Self, QueryError> {
        Ok(Self {
            spec,
            mode,
            top: AccountedVectorTopK::try_new(controls)?,
            candidate_count: 0,
            unscored_count: 0,
        })
    }

    /// [`Self::rank`] for a vector as its document stores it.
    fn rank_stored(
        &mut self,
        controls: &QueryExecutionControls,
        id: &str,
        value: Option<&serde_json::Value>,
    ) -> Result<bool, QueryError> {
        let vector = value.map(vector_from_json);
        if vector.as_ref().is_some_and(Option::is_none) {
            if self.mode == StreamMode::Candidates {
                return Ok(false);
            }
            return Err(QueryError::General(
                "exact vector candidate is invalid".to_string(),
            ));
        }
        self.rank(controls, id, vector.flatten())
    }

    /// Ranks one row. `false` means the generic executor must answer instead.
    pub(super) fn rank(
        &mut self,
        controls: &QueryExecutionControls,
        id: &str,
        vector: Option<Vec<f32>>,
    ) -> Result<bool, QueryError> {
        let Some(vector) = vector else {
            self.unscored_count = self.unscored_count.saturating_add(1);
            return Ok(true);
        };
        if self.mode == StreamMode::Candidates && !exact_vector_is_valid(self.spec, &vector) {
            return Ok(false);
        }
        validate_exact_vector(self.spec, &vector)?;
        let score = self.spec.exact_distance(&vector);
        self.candidate_count = self.candidate_count.saturating_add(1);
        self.top.try_push(
            RankedCandidate {
                sort_value: candidate_sort_value(&self.spec.direction, score),
                score,
                id: id.to_string(),
            },
            self.spec.top_needed(),
        )?;
        controls.scored_candidate(QueryScoringTestBoundary::ExactVector)?;
        Ok(true)
    }
}

fn finish_stream(
    cassie: &Cassie,
    request: &ExactVectorRequest<'_>,
    ranker: Ranker<'_>,
    scanned_count: usize,
) -> Result<StreamOutcome, QueryError> {
    if request.filter_expr.is_some() {
        cassie
            .runtime
            .record_vector_prefilter_usage(scanned_count, ranker.candidate_count, None);
    }
    super::super::super::check_timeout(request.controls)?;
    if ranker.mode == StreamMode::Candidates
        && ranker.unscored_count > 0
        && (ranker.spec.nulls_first || ranker.candidate_count < ranker.spec.top_needed())
    {
        // NULL rows may take the first slots or fill the end of a short page.
        return Ok(StreamOutcome::Declined);
    }
    let candidate_count = ranker.candidate_count;
    let (top, memory) = ranker.top.into_parts();
    Ok(StreamOutcome::Selected(
        top,
        memory,
        ScanCounts {
            scanned: scanned_count,
            scored: candidate_count,
        },
    ))
}

fn exact_vector_is_valid(spec: &VectorDistanceTopKSpec, vector: &[f32]) -> bool {
    !vector.is_empty() && vector.len() == spec.query.len()
}

pub(super) fn validate_exact_vector(
    spec: &VectorDistanceTopKSpec,
    vector: &[f32],
) -> Result<(), QueryError> {
    if vector.len() != spec.query.len() || vector.is_empty() {
        return Err(QueryError::General(format!(
            "vector field '{}' on collection '{}' does not match query dimensions {}",
            spec.vector_field,
            spec.collection,
            spec.query.len()
        )));
    }
    Ok(())
}
