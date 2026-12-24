use super::{FulltextIndexOptions, QueryError, TokenizedFulltextReadDocument};
use crate::search::analyzer::AnalyzerConfig;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;

pub(super) fn reserve_analyzed_text(
    controls: &QueryExecutionControls,
    text: &str,
    analyzer: &AnalyzerConfig,
) -> Result<QueryMemoryReservation, QueryError> {
    controls
        .reserve_query_memory(super::super::memory::tokenized_text_upper_bound(
            text, analyzer,
        ))
        .map_err(QueryError::from)
}

pub(super) fn reserve_search_context(
    controls: &QueryExecutionControls,
    documents: &[TokenizedFulltextReadDocument],
    options: &FulltextIndexOptions,
    field: &str,
) -> Result<QueryMemoryReservation, QueryError> {
    let term_bytes = documents.iter().fold(0usize, |total, document| {
        document
            .text_stats
            .term_counts()
            .keys()
            .fold(total, |bytes, term| {
                bytes.saturating_add(search_map_entry_bytes(term))
            })
    });
    controls
        .reserve_query_memory(
            term_bytes
                .saturating_add(search_option_bytes(options))
                .saturating_add(6 * search_map_entry_bytes(field)),
        )
        .map_err(QueryError::from)
}

pub(in crate::executor::execution::scored) fn persisted_search_context_bytes(
    candidates: &cassie_storage::adapter::fulltext_retrieval::PersistedFulltextCandidateSet,
    options: &FulltextIndexOptions,
    field: &str,
) -> usize {
    candidates
        .document_frequency
        .keys()
        .fold(0usize, |bytes, term| {
            bytes.saturating_add(search_map_entry_bytes(term))
        })
        .saturating_add(search_option_bytes(options))
        .saturating_add(6 * search_map_entry_bytes(field))
}

fn search_option_bytes(options: &FulltextIndexOptions) -> usize {
    string_key_map_bytes(&options.field_boost)
        .saturating_add(string_key_map_bytes(&options.field_k1))
        .saturating_add(string_key_map_bytes(&options.field_b))
        .saturating_add(options.field_analyzer.keys().fold(0usize, |bytes, field| {
            bytes.saturating_add(search_map_entry_bytes(field))
        }))
}

fn string_key_map_bytes<T>(values: &std::collections::HashMap<String, T>) -> usize {
    values.keys().fold(0usize, |bytes, key| {
        bytes.saturating_add(search_map_entry_bytes(key))
    })
}

fn search_map_entry_bytes(value: &str) -> usize {
    value
        .len()
        .saturating_add(std::mem::size_of::<String>())
        .saturating_add(3 * std::mem::size_of::<usize>())
}
