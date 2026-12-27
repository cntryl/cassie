use cassie_storage::adapter::QueryStorageRequest;
use std::time::Instant;

use crate::app::{Cassie, CassieSession};
use crate::executor::batch::BatchRow;
use cassie_executor::retrieval::ranked_candidate::{compare_ranked_candidates, RankedCandidate};
use cassie_runtime::accounted::AccountedVec;
use cassie_runtime::controls::QueryExecutionControls;

use super::candidate::{candidate_sort_value, vector_rows_from_ranked};
use super::diagnostics::{
    record_hnsw_concurrent_source_change, source_generation_matches, wait_at_ann_rerank_boundary,
};
use super::{
    adaptive_candidate_decision, record_adaptive_candidate_decision, vector_from_json, QueryError,
    SortDirection, VectorDistanceTopKSpec,
};

pub(super) fn execute_hnsw_vector_top_k(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    spec: &VectorDistanceTopKSpec,
    stored_vector_field: &str,
    controls: &QueryExecutionControls,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let Some(index) = hnsw_index(cassie, spec, stored_vector_field)? else {
        return Ok(None);
    };
    if !matches!(spec.direction, SortDirection::Asc) {
        cassie.runtime.record_hnsw_fallback("unsupported-sort");
        return Ok(None);
    }
    if index.metadata.metric != spec.metric {
        cassie.runtime.record_hnsw_fallback("incompatible-metric");
        return Ok(None);
    }
    if spec.is_degenerate_ann_query() {
        cassie.runtime.record_hnsw_fallback("zero-query-exact");
        return Ok(None);
    }
    let Some(options) = index.metadata.hnsw.as_ref() else {
        cassie.runtime.record_hnsw_fallback("missing-options");
        return Ok(None);
    };
    let top_needed = spec.top_needed();
    let adaptive = adaptive_candidate_decision(cassie, &spec.collection, top_needed)?;
    let width = search_width(session, options, top_needed);
    let candidate_limit = width.min(
        cassie
            .runtime
            .limits()
            .adaptive_candidate_max
            .max(top_needed),
    );
    let started_at = Instant::now();
    let batch = match cassie.midge.search_hnsw_graph_point_read_controlled(
        &spec.collection,
        stored_vector_field,
        &spec.query,
        &index.metadata,
        candidate_limit,
        &controls.storage_request(),
    ) {
        Ok(Some(batch)) => batch,
        Ok(None) => {
            cassie.runtime.record_hnsw_fallback("missing-graph");
            return Ok(None);
        }
        Err(error) => return handle_hnsw_storage_error(cassie, error.into()),
    };
    let source_row_count = batch.source_row_count();
    let (built_generation, mut candidates, candidate_count, ann_reads, candidate_memory) =
        batch.into_parts();
    crate::vector::hnsw::retain_possible_nearest(&mut candidates, top_needed);

    wait_at_ann_rerank_boundary(cassie);
    if !source_generation_matches(cassie, spec, built_generation)? {
        record_hnsw_concurrent_source_change(cassie);
        return Ok(None);
    }
    let Some((mut reranked, rerank_memory)) = rerank_hnsw_candidates(
        cassie,
        session,
        spec,
        controls,
        built_generation,
        stored_vector_field,
        candidates,
    )?
    else {
        return Ok(None);
    };
    if !source_generation_matches(cassie, spec, built_generation)? {
        record_hnsw_concurrent_source_change(cassie);
        return Ok(None);
    }
    if reranked.len() < top_needed.min(source_row_count) {
        cassie.runtime.record_hnsw_fallback("candidate-exhausted");
        return Ok(None);
    }
    reranked.sort_by(compare_ranked_candidates);
    let exact_reranks = reranked.len();
    let rows = vector_rows_from_ranked(reranked, spec);
    drop(rerank_memory);
    drop(candidate_memory);

    cassie.runtime.record_vector_execution(
        controls,
        started_at.elapsed(),
        candidate_count,
        rows.len(),
    );
    cassie
        .runtime
        .record_vector_retrieval_diagnostics(ann_reads, exact_reranks, exact_reranks);
    cassie.runtime.record_hnsw_execution(exact_reranks);
    cassie
        .runtime
        .record_ann_observed_generation(built_generation);
    record_adaptive_candidate_decision(cassie, &adaptive, candidate_count, rows.len());
    Ok(Some(rows))
}

fn hnsw_index(
    cassie: &Cassie,
    spec: &VectorDistanceTopKSpec,
    stored_vector_field: &str,
) -> Result<Option<crate::embeddings::VectorIndexRecord>, QueryError> {
    let index = cassie
        .midge
        .get_vector_index_definition(&spec.collection, stored_vector_field)?;
    let Some(index) = index else {
        return Ok(None);
    };
    if index.metadata.index_type == crate::embeddings::VectorIndexType::Hnsw {
        Ok(Some(index))
    } else {
        Ok(None)
    }
}

fn rerank_hnsw_candidates(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    spec: &VectorDistanceTopKSpec,
    controls: &QueryExecutionControls,
    generation: u64,
    stored_vector_field: &str,
    candidates: Vec<crate::vector::hnsw::HnswCandidate>,
) -> Result<
    Option<(
        Vec<RankedCandidate>,
        cassie_runtime::controls::QueryMemoryReservation,
    )>,
    QueryError,
> {
    let mut reranked = AccountedVec::try_new(controls)?;
    for candidate in candidates {
        super::super::super::check_timeout(controls)?;
        if !source_generation_matches(cassie, spec, generation)? {
            record_hnsw_concurrent_source_change(cassie);
            return Ok(None);
        }
        let document = cassie.get_document_for_session(session, &spec.collection, &candidate.id)?;
        let Some(document) = document else {
            record_hnsw_concurrent_source_change(cassie);
            return Ok(None);
        };
        let Some(vector) = vector_from_json(&document.payload[stored_vector_field]) else {
            record_hnsw_concurrent_source_change(cassie);
            return Ok(None);
        };
        if vector.len() != spec.query.len() || vector.is_empty() {
            record_hnsw_concurrent_source_change(cassie);
            return Ok(None);
        }
        if !source_generation_matches(cassie, spec, generation)? {
            record_hnsw_concurrent_source_change(cassie);
            return Ok(None);
        }
        let score = spec.exact_distance(&vector);
        reranked.try_push_with(candidate.id.len(), || RankedCandidate {
            sort_value: candidate_sort_value(&spec.direction, score),
            score,
            id: candidate.id,
        })?;
    }
    let (reranked, memory) = reranked.into_parts();
    Ok(Some((reranked, memory)))
}

fn handle_hnsw_storage_error(
    cassie: &Cassie,
    error: cassie_runtime::CassieError,
) -> Result<Option<Vec<BatchRow>>, QueryError> {
    let message = error.to_string();
    if let Some(reason) = message
        .split_once("hnsw fallback:")
        .map(|(_, reason)| reason)
    {
        cassie.runtime.record_hnsw_fallback(reason);
        return Ok(None);
    }
    Err(QueryError::from(error))
}

/// How many candidates to keep: what the session chose, or else the index.
fn search_width(
    session: Option<&CassieSession>,
    options: &crate::embeddings::HnswIndexOptions,
    top_needed: usize,
) -> usize {
    let ef_search = session
        .and_then(CassieSession::chosen_ef_search)
        .unwrap_or(options.ef_search);
    let width = ef_search.max(top_needed.saturating_mul(64));
    // With m = 2, a connected layer is a chain or ring. The same search
    // width covers less of the neighborhood than in a branching graph.
    if options.m == 2 {
        width.saturating_mul(2)
    } else {
        width
    }
}
