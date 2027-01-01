//! Bounded traversal of one exact term. Each pass holds one native posting
//! block, and the final pass releases each decoded document after its visit.

use std::collections::BTreeMap;

use super::super::FulltextTermRecord;
use super::{
    codec, layout, load_controlled_document_stat, record_controlled_read,
    validate_controlled_source_row, CassieError, ControlledCandidateDocumentContext, Midge,
    PersistedFulltextCandidateSet, PersistedFulltextDocumentStats, Query, StorageRequestContext,
    TermBlockValidator, ValuesAhead,
};

/// Calls `visit` with each document and the documents that follow it in its block.
fn visit_postings<E: From<CassieError>>(
    context: &ControlledCandidateDocumentContext<'_>,
    term: &str,
    record: Option<&FulltextTermRecord>,
    mut visit: impl for<'i> FnMut(&'i str, &mut dyn Iterator<Item = &'i str>) -> Result<(), E>,
) -> Result<usize, E> {
    let prefix = Midge::fulltext_term_postings_prefix(context.relation_id, context.index_id, term);
    let scan = context
        .tx
        .scan(&Query::new().prefix(prefix.into()))
        .map_err(CassieError::from)?;
    let mut validator = TermBlockValidator::new(term, context.relation_id, context.index_id);
    let mut previous = context.controls.reserve(0)?;
    for entry in scan {
        context.controls.check_interruption()?;
        let (key, raw) = entry.map_err(CassieError::from)?;
        record_controlled_read(context.midge, context.controls)?;
        let _block_memory =
            context
                .controls
                .reserve(key.len().saturating_add(
                    raw.len().saturating_add(codec::posting_decode_bytes(&raw)?),
                ))?;
        let postings = codec::decode_postings(&raw)?;
        let next = context.controls.reserve(
            postings
                .last()
                .map_or(0, |posting| posting.document_id.len()),
        )?;
        validator.accept(&key, &postings)?;
        previous = next;
        let mut ids = postings.iter().map(|posting| posting.document_id.as_str());
        while let Some(id) = ids.next() {
            visit(id, &mut ids.clone())?;
        }
    }
    let count = validator.block_count();
    validator.finish(record)?;
    drop(previous);
    Ok(count)
}

impl Midge {
    /// Visits each validated document of one exact term in the same statement
    /// snapshot. Callers must keep visitor output private until this succeeds.
    /// Returns the number of candidate documents and physical posting block visits.
    ///
    /// # Errors
    ///
    /// Returns stale or incomplete index, interruption, memory or visitor errors.
    pub fn visit_fulltext_term_with_request<E: From<CassieError>>(
        &self,
        collection: &str,
        index_name: &str,
        term: &str,
        controls: &StorageRequestContext<'_>,
        mut visit: impl FnMut(
            &PersistedFulltextCandidateSet,
            &str,
            &PersistedFulltextDocumentStats,
        ) -> Result<(), E>,
    ) -> Result<(usize, usize), E> {
        controls.check_interruption()?;
        let collection = self.canonical_collection_name(collection);
        let index = self
            .get_index(&collection, index_name)?
            .ok_or_else(|| CassieError::Execution("fulltext fallback:missing-index".into()))?;
        let (relation_id, index_id) = Self::fulltext_storage_ids(&index)?;
        let tx = self.begin_data_readonly_tx_for(&collection)?;
        let mut memory = controls.reserve(0)?;
        let metadata = self.current_fulltext_metadata(
            &tx,
            &collection,
            (relation_id, index_id),
            controls,
            &mut memory,
        )?;
        let key = Self::fulltext_term_record_key(relation_id, index_id, term);
        let raw = tx.get(&key).map_err(CassieError::from)?;
        record_controlled_read(self, controls)?;
        let _term_memory = controls.reserve(
            key.len()
                .saturating_add(raw.as_ref().map_or(0, bytes::Bytes::len))
                .saturating_add(super::retained_string_bytes(term)),
        )?;
        let record = raw
            .as_ref()
            .map(|raw| codec::decode_term_record(raw))
            .transpose()?;
        let row_schema = self.row_schema(&collection)?;
        let context = ControlledCandidateDocumentContext {
            midge: self,
            tx: &tx,
            collection: &collection,
            row_schema: &row_schema,
            relation_id,
            index_id,
            column_store: self.collection_uses_column_store(&collection)?,
            controls,
        };
        let count = record.as_ref().map_or(0, |record| record.posting_count);
        let header = PersistedFulltextCandidateSet {
            total_documents: metadata.total_documents,
            average_document_length: layout::average_document_length(
                metadata.total_document_length,
                metadata.documents_with_text,
            ),
            analyzer: metadata.analyzer,
            document_frequency: [(term.to_owned(), count)].into(),
            document_stats: BTreeMap::new(),
            posting_block_reads: 0,
        };
        // Keep artifact and source membership validation ahead of stats loading.
        let inspect =
            visit_postings::<CassieError>(&context, term, record.as_ref(), |_, _| Ok(()))?;
        let mut rows = ValuesAhead::new();
        let validate = visit_postings(&context, term, record.as_ref(), |id, rest| {
            validate_controlled_source_row(&context, id, rest, &mut rows)
        })?;
        if metadata.built_generation != self.collection_generation(&collection)? {
            return Err(CassieError::Execution("fulltext fallback:stale-generation".into()).into());
        }
        // Read each statistics record once. A failed scorer stops private
        // ranking, but later artifacts still receive validation.
        let mut scoring_error = None;
        let mut values = ValuesAhead::new();
        let score = visit_postings::<E>(&context, term, record.as_ref(), |id, rest| {
            let mut memory = controls.reserve(0)?;
            let stats =
                load_controlled_document_stat(&context, id, rest, &mut values, &mut memory, true)?;
            // The visitor reserves memory of its own.
            values.give_back(&context);
            if scoring_error.is_none() {
                scoring_error = visit(&header, id, &stats).err();
            }
            Ok(())
        })?;
        if metadata.built_generation != self.collection_generation(&collection)? {
            return Err(CassieError::Execution("fulltext fallback:stale-generation".into()).into());
        }
        controls.check_interruption()?;
        if let Some(error) = scoring_error {
            return Err(error);
        }
        Ok((
            count,
            inspect.saturating_add(validate).saturating_add(score),
        ))
    }
}
