use crate::midge::fulltext::FulltextRequestReads;
use crate::types::ColumnName;

use super::{
    vector_prefilter_supported, BatchRow, Cassie, CassieSession, CollectionSchema,
    FulltextIndexOptions, FunctionMeta, HybridTopKSpec, QueryError, Value,
};
use crate::executor::{filter, scan};
use crate::runtime::HybridRetrievalDiagnostics;
use crate::search::analyzer::AnalyzerConfig;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_storage::adapter::fulltext_retrieval::PersistedFulltextCandidateSet;
use std::collections::HashMap;

#[path = "hybrid/filtered.rs"]
mod filtered;
#[path = "hybrid/ranking.rs"]
mod ranking;
#[path = "hybrid/table_scan.rs"]
mod table_scan;

use ranking::{HybridRanking, RankedHybridRows};

pub(super) fn search_context_for_fields(
    cassie: &Cassie,
    collection: &str,
    fields: &[String],
) -> Result<super::FulltextIndexOptions, QueryError> {
    let requested_fields = fields
        .iter()
        .map(|field| crate::sql::ColumnIdentifierPath::reference_field_key(field))
        .collect::<std::collections::HashSet<_>>();
    super::load_fulltext_index_options(cassie, collection, &requested_fields)
}

pub(super) fn record_hybrid_diagnostics(
    cassie: &Cassie,
    posting_reads: usize,
    candidate_row_fetches: usize,
    exact_reranks: usize,
    generation_rejections: usize,
) {
    cassie
        .runtime
        .record_hybrid_retrieval_diagnostics(&HybridRetrievalDiagnostics {
            posting_reads,
            candidate_row_fetches,
            generation_rejections,
            exact_reranks,
            ..HybridRetrievalDiagnostics::default()
        });
}

pub(super) struct HybridSelection {
    pub(super) ranked: RankedHybridRows,
    pub(super) posting_reads: usize,
    pub(super) candidate_row_fetches: usize,
    pub(super) diagnostics: HybridSelectionDiagnostics,
}

pub(super) struct BoundedHybridContext<'a> {
    pub(super) user_functions: &'a HashMap<String, FunctionMeta>,
    pub(super) params: &'a [Value],
    pub(super) schema: &'a CollectionSchema,
    pub(super) analyzer: &'a AnalyzerConfig,
    pub(super) search_index_options: &'a FulltextIndexOptions,
}

#[derive(Clone, Copy, Default)]
pub(super) struct HybridSelectionDiagnostics {
    generation_rejections: usize,
    budget_rejection: bool,
    fallback_reason: Option<&'static str>,
    fallback_prefilter: Option<HybridPrefilterUsage>,
    selected_prefilter: Option<HybridPrefilterUsage>,
}

#[derive(Clone, Copy)]
struct HybridPrefilterUsage {
    input_candidates: usize,
    filtered_candidates: usize,
    fallback_reason: Option<&'static str>,
}

impl HybridSelectionDiagnostics {
    pub(super) const fn generation_rejections(self) -> usize {
        self.generation_rejections
    }

    pub(super) fn publish_path_decisions(self, cassie: &Cassie) {
        for usage in [self.fallback_prefilter, self.selected_prefilter]
            .into_iter()
            .flatten()
        {
            cassie.runtime.record_hybrid_prefilter_usage(
                usage.input_candidates,
                usage.filtered_candidates,
                usage.fallback_reason,
            );
        }
        if self.budget_rejection {
            cassie.runtime.record_hybrid_budget_rejection();
        }
        if let Some(reason) = self.fallback_reason {
            cassie.runtime.record_hybrid_row_scan_fallback(reason);
        }
    }

    pub(super) fn select_fallback(
        &mut self,
        reason: &'static str,
        prefilter_reason: Option<&'static str>,
    ) {
        self.fallback_reason = Some(reason);
        self.fallback_prefilter = prefilter_reason.map(|fallback_reason| HybridPrefilterUsage {
            input_candidates: 0,
            filtered_candidates: 0,
            fallback_reason: Some(fallback_reason),
        });
    }

    /// Selects the row scan because the text index cannot be read.
    fn reject_text_artifact(&mut self, error: &cassie_runtime::CassieError) {
        let error = error.to_string();
        self.generation_rejections =
            usize::from(error.contains("generation") || error.contains("stale"));
        self.select_fallback("invalid-text-artifact", Some("text-artifact"));
    }

    pub(super) fn select_candidate_budget_fallback(&mut self, candidates: usize) {
        self.budget_rejection = true;
        self.fallback_reason = Some("candidate-budget");
        self.fallback_prefilter = Some(HybridPrefilterUsage {
            input_candidates: candidates,
            filtered_candidates: candidates,
            fallback_reason: Some("candidate-budget"),
        });
    }

    fn select_prefilter(&mut self, input_candidates: usize, filtered_candidates: usize) {
        self.selected_prefilter = Some(HybridPrefilterUsage {
            input_candidates,
            filtered_candidates,
            fallback_reason: None,
        });
    }
}

/// One hybrid query and what reads its rows.
#[derive(Clone, Copy)]
struct HybridRequest<'a> {
    cassie: &'a Cassie,
    session: Option<&'a CassieSession>,
    spec: &'a HybridTopKSpec,
    context: &'a BoundedHybridContext<'a>,
    controls: &'a QueryExecutionControls,
}

/// The text index of a hybrid query and its statistics for the query terms.
struct HybridTextIndex {
    name: String,
    query_terms: Vec<String>,
    statistics: PersistedFulltextCandidateSet,
    _memory: QueryMemoryReservation,
}

impl HybridTextIndex {
    /// The fewest rows that match the text: those with the most frequent term.
    fn fewest_matches(&self) -> usize {
        let frequencies = self.statistics.document_frequency.values();
        frequencies.copied().max().unwrap_or(0)
    }
}

/// The text index that can name the matches of the query, or the reason why
/// the rows have to be scanned.
fn hybrid_text_index(
    request: HybridRequest<'_>,
    diagnostics: &mut HybridSelectionDiagnostics,
) -> Result<Option<HybridTextIndex>, QueryError> {
    let HybridRequest {
        cassie,
        session,
        spec,
        context,
        controls,
    } = request;
    if session.is_some_and(|session| session.has_collection_changes(&spec.collection)) {
        diagnostics.select_fallback("transaction-overlay", None);
        return Ok(None);
    }
    let Some(index) = cassie
        .catalog
        .list_indexes(&spec.collection)
        .into_iter()
        .find(|index| {
            index.kind == crate::catalog::IndexKind::FullText
                && crate::sql::ColumnIdentifierPath::reference_matches_stored(
                    &spec.text_field,
                    &index.field,
                )
        })
    else {
        diagnostics.select_fallback("missing-text-index", None);
        return Ok(None);
    };
    if spec
        .filter
        .as_ref()
        .is_some_and(|filter_expr| !vector_prefilter_supported(filter_expr, context.schema))
    {
        diagnostics.select_fallback("unsupported-filter", None);
        return Ok(None);
    }
    let query_terms = filter::prepare_query_terms_with_analyzer(&spec.query, context.analyzer);
    let statistics = cassie.midge.fulltext_statistics_controlled(
        &spec.collection,
        &index.name,
        &query_terms,
        controls,
    );
    match statistics {
        Ok(statistics) => {
            let (statistics, memory) = statistics.into_parts();
            Ok(Some(HybridTextIndex {
                name: index.name,
                query_terms,
                statistics,
                _memory: memory,
            }))
        }
        Err(error) if is_query_control_error(&error) => Err(QueryError::from(error)),
        Err(error) => {
            diagnostics.reject_text_artifact(&error);
            Ok(None)
        }
    }
}

/// Ranks the rows the persisted postings name for the query terms. They are
/// the whole candidate set, because `hybrid_score` ranks only rows that match
/// the text: a vector index could not add a row, and reading only its nearest
/// vectors would drop matches. One row is held at a time. Declines when the
/// matches exceed the candidate cap or the memory of the query.
fn bounded_hybrid_rows(
    request: HybridRequest<'_>,
    index: &HybridTextIndex,
    diagnostics: &mut HybridSelectionDiagnostics,
) -> Result<Option<HybridSelection>, QueryError> {
    let HybridRequest {
        cassie,
        spec,
        context,
        controls,
        ..
    } = request;
    let candidate_max = cassie.runtime.limits().adaptive_candidate_max;
    let fewest_matches = index.fewest_matches();
    if fewest_matches > candidate_max {
        diagnostics.select_candidate_budget_fallback(fewest_matches);
        return Ok(None);
    }
    let text_candidates = match cassie.midge.fulltext_candidate_set_controlled(
        &spec.collection,
        &index.name,
        &index.query_terms,
        controls,
    ) {
        Ok(candidates) => candidates,
        Err(cassie_runtime::CassieError::ResourceLimit(_)) => {
            diagnostics.select_candidate_budget_fallback(fewest_matches);
            return Ok(None);
        }
        Err(error) if is_query_control_error(&error) => return Err(QueryError::from(error)),
        Err(error) => {
            diagnostics.reject_text_artifact(&error);
            return Ok(None);
        }
    };
    let (text_candidates, _text_memory) = text_candidates.into_parts();
    let stats = &text_candidates.document_stats;
    if stats.len() > candidate_max {
        diagnostics.select_candidate_budget_fallback(stats.len());
        return Ok(None);
    }
    let (search_context, _search_context_memory) =
        persisted_search_context(&text_candidates, context, spec, controls)?;
    rank_hybrid_candidate_rows(
        request,
        stats.keys(),
        text_candidates.posting_block_reads,
        search_context,
        diagnostics,
    )
}

/// Corpus-wide persisted BM25 statistics for one text field plus the memory that retains them.
pub(super) fn persisted_search_context(
    text_candidates: &PersistedFulltextCandidateSet,
    context: &BoundedHybridContext<'_>,
    spec: &HybridTopKSpec,
    controls: &QueryExecutionControls,
) -> Result<(filter::SearchContext, QueryMemoryReservation), QueryError> {
    let memory =
        controls.reserve_query_memory(super::fulltext_read::persisted_search_context_bytes(
            text_candidates,
            context.search_index_options,
            &spec.text_field,
        ))?;
    let search_context = filter::SearchContext::from_persisted_field_statistics(
        &spec.text_field,
        &filter::PersistedFieldStatistics {
            total_documents: text_candidates.total_documents,
            average_document_length: text_candidates.average_document_length,
            document_frequency: &text_candidates.document_frequency,
            field_boost: &context.search_index_options.field_boost,
            field_k1: &context.search_index_options.field_k1,
            field_b: &context.search_index_options.field_b,
            field_analyzer: &context.search_index_options.field_analyzer,
        },
    );
    Ok((search_context, memory))
}

pub(super) fn select_hybrid_top_k(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    spec: &HybridTopKSpec,
    context: &BoundedHybridContext<'_>,
    controls: &QueryExecutionControls,
) -> Result<Option<HybridSelection>, QueryError> {
    // `search(field, query)` holds for every row that gets a score, so the
    // paths below, indexed or not, filter only on the other conditions.
    let spec = &filtered::without_scored_search(spec, context.params);
    let mut diagnostics = HybridSelectionDiagnostics::default();
    if let Some(mut selection) =
        filtered::filtered_hybrid_rows(cassie, session, spec, context, controls, &mut diagnostics)?
    {
        selection.diagnostics = diagnostics;
        return Ok(Some(selection));
    }
    let request = HybridRequest {
        cassie,
        session,
        spec,
        context,
        controls,
    };
    let index = hybrid_text_index(request, &mut diagnostics)?;
    if let Some(index) = &index {
        if let Some(mut selection) = bounded_hybrid_rows(request, index, &mut diagnostics)? {
            selection.diagnostics = diagnostics;
            return Ok(Some(selection));
        }
    }
    if let Some(reason) = diagnostics.fallback_reason {
        controls.record_hybrid_fallback(reason);
    }
    // An index that named a missing row, or that cannot be read, may also hold
    // wrong statistics.
    let statistics = index
        .filter(|_| diagnostics.budget_rejection)
        .map(|index| index.statistics);
    let ranked = table_scan::rank_every_row(request, statistics, &mut diagnostics)?;
    Ok(ranked.map(|ranked| HybridSelection {
        ranked,
        posting_reads: 0,
        candidate_row_fetches: 0,
        diagnostics,
    }))
}

fn is_query_control_error(error: &cassie_runtime::CassieError) -> bool {
    matches!(
        error,
        cassie_runtime::CassieError::QueryCanceled
            | cassie_runtime::CassieError::DeadlineExceeded
            | cassie_runtime::CassieError::RestDeadlineExceeded
            | cassie_runtime::CassieError::ResourceLimit(_)
    )
}

/// Ranks the rows that the filter keeps, one at a time as they are read.
struct RowRanking<'a> {
    request: HybridRequest<'a>,
    fields: Vec<String>,
    template: scan::RowTemplate,
    ranking: HybridRanking<'a>,
    read_rows: usize,
    kept_rows: usize,
}

impl<'a> RowRanking<'a> {
    fn try_new(
        request: HybridRequest<'a>,
        search_context: filter::SearchContext,
    ) -> Result<Self, QueryError> {
        let schema = request.context.schema;
        let fields = schema
            .fields
            .iter()
            .map(|field| field.name.clone())
            .collect::<Vec<_>>();
        Ok(Self {
            template: scan::RowTemplate::projected(&fields, Some(schema)),
            fields,
            ranking: HybridRanking::try_new(
                request.spec,
                request.context.analyzer,
                search_context,
                request.controls,
            )?,
            request,
            read_rows: 0,
            kept_rows: 0,
        })
    }

    /// `memory` holds the bytes of `document`, and those of its row until the
    /// caller drops it.
    fn rank(
        &mut self,
        document: &cassie_storage::adapter::DocumentRef,
        memory: &mut QueryMemoryReservation,
    ) -> Result<(), QueryError> {
        let request = self.request;
        memory.try_grow(projected_hybrid_row_bytes(document, &self.fields))?;
        let row = self.template.document_row(document);
        let mut rows = vec![scan::hydrate_character_arrays(row, request.controls)?];
        if let Some(filter_expr) = &request.spec.filter {
            rows = filter::filter_rows(
                rows,
                filter_expr,
                request.context.params,
                None,
                request.context.user_functions,
                request.session,
            )?;
        }
        self.read_rows += 1;
        self.kept_rows += rows.len();
        for row in &rows {
            self.ranking.rank(row)?;
        }
        Ok(())
    }

    fn finish(self, diagnostics: &mut HybridSelectionDiagnostics) -> RankedHybridRows {
        if self.request.spec.filter.is_some() {
            diagnostics.select_prefilter(self.read_rows, self.kept_rows);
        }
        self.ranking.finish()
    }
}

/// Reads the candidate rows one at a time and ranks those the filter keeps.
fn rank_hybrid_candidate_rows<'a>(
    request: HybridRequest<'_>,
    text_ids: impl Iterator<Item = &'a String>,
    posting_reads: usize,
    search_context: filter::SearchContext,
    diagnostics: &mut HybridSelectionDiagnostics,
) -> Result<Option<HybridSelection>, QueryError> {
    let mut ranking = RowRanking::try_new(request, search_context)?;
    for id in text_ids {
        let Some(document) = request.cassie.midge.get_retrieval_document_controlled(
            &request.spec.collection,
            id,
            request.controls,
        )?
        else {
            diagnostics.select_fallback("missing-candidate-row", None);
            return Ok(None);
        };
        let (document, mut document_memory) = document.into_parts();
        ranking.rank(&document, &mut document_memory)?;
    }
    let candidate_row_fetches = ranking.read_rows;
    Ok(Some(HybridSelection {
        ranked: ranking.finish(diagnostics),
        posting_reads,
        candidate_row_fetches,
        diagnostics: HybridSelectionDiagnostics::default(),
    }))
}

fn projected_hybrid_row_bytes(
    document: &cassie_storage::adapter::DocumentRef,
    fields: &[String],
) -> usize {
    let entries = fields.len().saturating_add(1);
    std::mem::size_of::<BatchRow>()
        .saturating_add(std::mem::size_of::<QueryMemoryReservation>())
        .saturating_add(entries.saturating_mul(std::mem::size_of::<(ColumnName, Value)>()))
        .saturating_add(document.id.len())
        .saturating_add(fields.iter().map(String::len).sum::<usize>())
        .saturating_add(json_retained_bytes(&document.payload))
}

fn json_retained_bytes(value: &serde_json::Value) -> usize {
    let inline = std::mem::size_of::<serde_json::Value>();
    match value {
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {
            inline
        }
        serde_json::Value::String(value) => inline.saturating_add(value.len()),
        serde_json::Value::Array(values) => values.iter().fold(inline, |bytes, value| {
            bytes.saturating_add(json_retained_bytes(value))
        }),
        serde_json::Value::Object(values) => values.iter().fold(inline, |bytes, (key, value)| {
            bytes
                .saturating_add(key.len())
                .saturating_add(json_retained_bytes(value))
        }),
    }
}
