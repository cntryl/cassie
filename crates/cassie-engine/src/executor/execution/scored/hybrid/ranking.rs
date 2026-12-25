//! Ranks hybrid rows one at a time, so that only the best ids stay in memory.

use super::super::super::check_timeout;
use super::super::memory::{self, AccountedScoredCandidates};
use super::super::{json_search_term_stats_value, value_to_vector};
use super::{filter, AnalyzerConfig, BatchRow, HybridTopKSpec, QueryError, Value};
use cassie_runtime::controls::QueryExecutionControls;

/// The best rows of one hybrid query and the counts its metrics report.
pub(in super::super) struct RankedHybridRows {
    pub(in super::super) top: AccountedScoredCandidates,
    /// Rows that hold a term of the query.
    pub(in super::super) candidates: usize,
    /// Rows that got a score.
    pub(in super::super) text_candidates: usize,
}

pub(super) struct HybridRanking<'a> {
    spec: &'a HybridTopKSpec,
    analyzer: &'a AnalyzerConfig,
    controls: &'a QueryExecutionControls,
    search_context: filter::SearchContext,
    query_terms: Vec<String>,
    ranked: RankedHybridRows,
}

impl<'a> HybridRanking<'a> {
    pub(super) fn try_new(
        spec: &'a HybridTopKSpec,
        analyzer: &'a AnalyzerConfig,
        search_context: filter::SearchContext,
        controls: &'a QueryExecutionControls,
    ) -> Result<Self, QueryError> {
        Ok(Self {
            spec,
            analyzer,
            controls,
            search_context,
            query_terms: filter::prepare_query_terms_with_analyzer(&spec.query, analyzer),
            ranked: RankedHybridRows {
                top: AccountedScoredCandidates::try_new(controls, spec.top_needed())?,
                candidates: 0,
                text_candidates: 0,
            },
        })
    }

    /// Scores `row` and keeps its id while it is among the best.
    pub(super) fn rank(&mut self, row: &BatchRow) -> Result<(), QueryError> {
        check_timeout(self.controls)?;
        let _scratch =
            memory::reserve_hybrid_document(self.controls, row, self.spec, self.analyzer)?;
        let text = json_search_term_stats_value(row.get(&self.spec.text_field), self.analyzer);
        if !self
            .query_terms
            .iter()
            .any(|term| text.term_counts().contains_key(term))
        {
            return Ok(());
        }
        self.ranked.candidates += 1;
        let search_score = self.search_context.score_term_stats(
            Some(&self.spec.text_field),
            &text,
            &self.query_terms,
        );
        if search_score == 0.0 {
            return Ok(());
        }
        let vector_score = match row.get(&self.spec.vector_field) {
            None | Some(Value::Null) => 0.0,
            Some(value) => {
                let Some(vector) = value_to_vector(value) else {
                    return Ok(());
                };
                if vector.len() != self.spec.vector_query.len() {
                    return Err(QueryError::General(format!(
                        "vector_score vector length mismatch: {} != {}",
                        vector.len(),
                        self.spec.vector_query.len()
                    )));
                }
                1.0 / (1.0 + crate::vector::l2_distance(&vector, &self.spec.vector_query))
            }
        };
        self.ranked.text_candidates += 1;
        let score = crate::hybrid::hybrid_score(search_score, vector_score, None);
        let id = row
            .get(crate::types::row_identity::ROW_IDENTITY_COLUMN)
            .and_then(Value::as_str)
            .unwrap_or_default();
        self.ranked
            .top
            .try_push(self.spec.top_needed(), -score, score, id)
    }

    pub(super) fn finish(self) -> RankedHybridRows {
        self.ranked
    }
}
