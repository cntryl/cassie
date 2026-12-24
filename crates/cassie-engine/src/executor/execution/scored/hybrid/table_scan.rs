//! Ranks every row of the table, for a query whose matches the text index does
//! not name. It holds one row at a time and the best ids, so its memory grows
//! with the LIMIT and not with the matches.

use std::collections::BTreeMap;

use cassie_runtime::controls::QueryMemoryReservation;
use cassie_storage::adapter::fulltext_retrieval::PersistedFulltextCandidateSet;
use cassie_storage::adapter::{DocumentRef, RowDecode};

use super::super::{json_search_term_stats_value, vector_prefilter_supported};
use super::{
    filter, persisted_search_context, scan, HybridRequest, HybridSelectionDiagnostics, QueryError,
    RankedHybridRows, RowRanking, Value,
};
use crate::types::numeric::usize_to_f64;

/// `statistics` are those of the text index, if it has them for this query.
/// Declines a filter that has to run in the ordinary query path.
pub(super) fn rank_every_row(
    request: HybridRequest<'_>,
    statistics: Option<PersistedFulltextCandidateSet>,
    diagnostics: &mut HybridSelectionDiagnostics,
) -> Result<Option<RankedHybridRows>, QueryError> {
    let HybridRequest {
        spec,
        context,
        controls,
        ..
    } = request;
    if spec
        .filter
        .as_ref()
        .is_some_and(|filter_expr| !vector_prefilter_supported(filter_expr, context.schema))
    {
        return Ok(None);
    }
    let statistics = match statistics {
        Some(statistics) => Some(statistics),
        None => count_statistics(request)?,
    };
    let Some(statistics) = statistics else {
        return Ok(None);
    };
    let (search_context, _search_context_memory) =
        persisted_search_context(&statistics, context, spec, controls)?;
    let mut ranking = RowRanking::try_new(request, search_context)?;
    let fields = ranking.fields.clone();
    let read = read_rows(request, fields, |document, memory| {
        ranking.rank(document, memory)
    })?;
    Ok(read.then(|| ranking.finish(diagnostics)))
}

/// Counts in the rows what the text index would know about the query terms.
fn count_statistics(
    request: HybridRequest<'_>,
) -> Result<Option<PersistedFulltextCandidateSet>, QueryError> {
    let HybridRequest { spec, context, .. } = request;
    let searched = context
        .schema
        .fields
        .iter()
        .map(|field| &field.name)
        .filter(|name| {
            crate::sql::ColumnIdentifierPath::reference_matches_stored(&spec.text_field, name)
        })
        .cloned()
        .collect::<Vec<_>>();
    let template = scan::RowTemplate::projected(&searched, Some(context.schema));
    let mut document_frequency =
        filter::prepare_query_terms_with_analyzer(&spec.query, context.analyzer)
            .into_iter()
            .map(|term| (term, 0))
            .collect::<BTreeMap<_, _>>();
    let (mut documents, mut documents_with_text, mut length) = (0usize, 0usize, 0usize);
    let read = read_rows(request, searched, |document, memory| {
        let (_row_memory, row) = scan::own_document(document, &template, request.controls)?;
        documents += 1;
        let value = row.get(&spec.text_field);
        let Some(text) = value.and_then(Value::as_str) else {
            return Ok(());
        };
        memory.try_grow(super::super::tokenized_text_upper_bound(
            text,
            context.analyzer,
        ))?;
        let text = json_search_term_stats_value(value, context.analyzer);
        documents_with_text += 1;
        length = length.saturating_add(text.doc_length());
        for (term, frequency) in &mut document_frequency {
            *frequency += usize::from(text.term_counts().contains_key(term));
        }
        Ok(())
    })?;
    Ok(read.then(|| PersistedFulltextCandidateSet {
        total_documents: documents,
        average_document_length: usize_to_f64(length) / usize_to_f64(documents_with_text.max(1)),
        analyzer: context.analyzer.clone(),
        document_frequency,
        document_stats: BTreeMap::new(),
        posting_block_reads: 0,
    }))
}

/// Visits the rows that the session sees with the memory that holds each.
/// Returns whether the relation has rows to read.
fn read_rows(
    request: HybridRequest<'_>,
    fields: Vec<String>,
    mut visit: impl FnMut(&DocumentRef, &mut QueryMemoryReservation) -> Result<(), QueryError>,
) -> Result<bool, QueryError> {
    let Some(mut cursor) = request.cassie.open_session_row_cursor(
        request.session,
        &request.spec.collection,
        RowDecode::ProjectedHistorical(fields),
        request.controls,
    )?
    else {
        return Ok(false);
    };
    while let Some(document) =
        cursor.next_accounted_document(&request.cassie.midge, request.controls)?
    {
        let (document, memory) = document.into_parts();
        visit(&document, &mut QueryMemoryReservation::from_core(memory))?;
    }
    Ok(true)
}
