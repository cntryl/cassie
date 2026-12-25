use std::sync::Arc;

use cassie_runtime::controls::QueryMemoryReservation;

use super::{AnalyzerConfig, Deserialize, HashMap, HashSet, Serialize, Value};
use crate::executor::batch::RowAccess;
use crate::types::numeric::usize_to_f64;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct SearchContext {
    pub(super) total_documents: usize,
    pub(super) doc_frequency: HashMap<String, HashMap<String, usize>>,
    pub(super) avg_doc_length: HashMap<String, f64>,
    doc_boost: HashMap<String, f64>,
    field_k1: HashMap<String, f64>,
    field_b: HashMap<String, f64>,
    field_analyzer: HashMap<String, AnalyzerConfig>,
    /// Resolved `'query'`-syntax searches, keyed by field and query text. Shared by
    /// clones so a statement resolves each query once; never serialized.
    #[serde(skip)]
    pub(super) prepared_queries: super::search_prepared::PreparedQueryCache,
    /// Joined columns that search their own relation, keyed by the column as written.
    /// The columns of one relation share its context. Never serialized: only the
    /// statistics of a single table are cached.
    #[serde(skip)]
    relations: HashMap<String, Arc<SearchContext>>,
    /// The reserved bytes of the counted words, kept as long as the words are.
    #[serde(skip)]
    memory: Option<Arc<QueryMemoryReservation>>,
}

/// The bytes that a term of the vocabulary takes besides its text.
const TERM_SLOT_BYTES: usize = 2 * std::mem::size_of::<(String, usize)>();

/// The statistics of the searched columns, counted one row at a time.
pub(crate) struct SearchStatistics {
    context: SearchContext,
    text_fields: HashSet<String>,
    term_occurrence: HashMap<String, usize>,
    text_length: HashMap<String, usize>,
}

impl SearchStatistics {
    pub(crate) fn new(
        text_fields: &[String],
        field_boost: &HashMap<String, f64>,
        field_k1: &HashMap<String, f64>,
        field_b: &HashMap<String, f64>,
        field_analyzer: &HashMap<String, AnalyzerConfig>,
    ) -> Self {
        Self {
            context: SearchContext {
                doc_boost: field_boost.clone(),
                field_k1: field_k1.clone(),
                field_b: field_b.clone(),
                field_analyzer: field_analyzer.clone(),
                ..Default::default()
            },
            text_fields: text_fields
                .iter()
                .map(|field| crate::sql::ColumnIdentifierPath::stored_row_field_key(field))
                .collect(),
            term_occurrence: HashMap::new(),
            text_length: HashMap::new(),
        }
    }

    /// Counts the searched columns of `row`, and returns the bytes that its new
    /// terms add to the vocabulary.
    pub(crate) fn add<R: RowAccess>(&mut self, row: &R) -> usize {
        let mut added = 0;
        self.context.total_documents += 1;
        for (name, value) in row.entries() {
            let field = crate::sql::ColumnIdentifierPath::stored_row_lookup_key(name);
            let field_name = crate::sql::ColumnIdentifierPath::stored_row_field_key(name);
            if !self.text_fields.is_empty() && !self.text_fields.contains(&field_name) {
                continue;
            }

            let Value::String(text) = value else {
                continue;
            };
            added += self.add_text(&field, text);
        }
        added
    }

    fn add_text(&mut self, field: &str, text: &str) -> usize {
        let mut added = 0;
        let analyzer = self.context.analyzer_for_field(field);
        let term_stats = SearchTermStats::from_text_with_analyzer(Some(text), &analyzer);
        *self.text_length.entry(field.to_owned()).or_default() += term_stats.doc_length;
        *self.term_occurrence.entry(field.to_owned()).or_default() += 1;
        let frequencies = self
            .context
            .doc_frequency
            .entry(field.to_owned())
            .or_default();
        for term in term_stats.term_counts.keys() {
            if let Some(count) = frequencies.get_mut(term) {
                *count += 1;
            } else {
                added += term.len() + TERM_SLOT_BYTES;
                frequencies.insert(term.clone(), 1);
            }
        }
        added
    }

    pub(crate) fn finish(mut self) -> SearchContext {
        for (name, length_sum) in self.text_length {
            let docs_with_field = usize_to_f64(*self.term_occurrence.get(&name).unwrap_or(&1));
            if docs_with_field > 0.0 {
                self.context
                    .avg_doc_length
                    .insert(name, usize_to_f64(length_sum) / docs_with_field);
            }
        }
        self.context
    }
}

pub(crate) struct PersistedFieldStatistics<'a> {
    pub(crate) total_documents: usize,
    pub(crate) average_document_length: f64,
    pub(crate) document_frequency: &'a std::collections::BTreeMap<String, usize>,
    pub(crate) field_boost: &'a HashMap<String, f64>,
    pub(crate) field_k1: &'a HashMap<String, f64>,
    pub(crate) field_b: &'a HashMap<String, f64>,
    pub(crate) field_analyzer: &'a HashMap<String, AnalyzerConfig>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SearchTermStats {
    has_text: bool,
    doc_length: usize,
    term_counts: HashMap<String, usize>,
    /// Token positions per term; present only when built for the `'query'` syntax.
    #[serde(default)]
    positions: Option<HashMap<String, Vec<u32>>>,
}

#[cfg(test)]
#[derive(Debug, Clone, Default)]
pub(crate) struct SingleFieldSearchContext {
    pub(super) total_documents: usize,
    doc_frequency: HashMap<String, usize>,
    avg_doc_length: f64,
    boost: f64,
    k1: f64,
    b: f64,
}

impl SearchTermStats {
    /// Whether the document holds at least one of the analyzed `terms`.
    pub(crate) fn contains_any_term(&self, terms: &[String]) -> bool {
        self.has_text
            && self.doc_length > 0
            && terms
                .iter()
                .any(|term| self.term_counts.get(term).is_some_and(|count| *count > 0))
    }

    #[cfg(test)]
    pub(crate) fn from_text(source: Option<&str>) -> Self {
        Self::from_text_with_analyzer(source, &AnalyzerConfig::default())
    }

    pub(crate) fn from_text_with_analyzer(source: Option<&str>, analyzer: &AnalyzerConfig) -> Self {
        let Some(source) = source else {
            return Self::default();
        };
        let tokens = analyzer.analyze(source);
        Self {
            has_text: true,
            doc_length: tokens.len(),
            term_counts: token_counts(tokens.as_slice()),
            positions: None,
        }
    }

    /// Like [`Self::from_text_with_analyzer`], also keeping every term's token
    /// positions (gaps for removed stop words preserved) for phrase matching.
    pub(crate) fn from_text_with_positions(
        source: Option<&str>,
        analyzer: &AnalyzerConfig,
    ) -> Self {
        let Some(source) = source else {
            return Self::default();
        };
        let mut positions = HashMap::<String, Vec<u32>>::new();
        let mut doc_length = 0usize;
        for (position, term) in analyzer.analyze_positioned(source) {
            doc_length += 1;
            positions.entry(term).or_default().push(position);
        }
        Self {
            has_text: true,
            doc_length,
            term_counts: positions
                .iter()
                .map(|(term, positions)| (term.clone(), positions.len()))
                .collect(),
            positions: Some(positions),
        }
    }

    /// Statistics for `source` carrying positions only when `needs_positions`.
    pub(crate) fn for_search(
        source: Option<&str>,
        analyzer: &AnalyzerConfig,
        needs_positions: bool,
    ) -> Self {
        if needs_positions {
            Self::from_text_with_positions(source, analyzer)
        } else {
            Self::from_text_with_analyzer(source, analyzer)
        }
    }

    pub(crate) fn term_counts(&self) -> &HashMap<String, usize> {
        &self.term_counts
    }

    pub(crate) fn doc_length(&self) -> usize {
        self.doc_length
    }

    pub(crate) fn from_persisted(
        doc_length: usize,
        term_counts: &std::collections::BTreeMap<String, usize>,
    ) -> Self {
        Self {
            has_text: true,
            doc_length,
            term_counts: term_counts
                .iter()
                .map(|(term, count)| (term.clone(), *count))
                .collect(),
            positions: None,
        }
    }

    /// Persisted statistics including the stored token positions.
    pub(crate) fn from_persisted_with_positions(
        stats: &cassie_storage::adapter::fulltext_retrieval::PersistedFulltextDocumentStats,
    ) -> Self {
        Self {
            positions: Some(
                stats
                    .term_positions
                    .iter()
                    .map(|(term, positions)| (term.clone(), positions.clone()))
                    .collect(),
            ),
            ..Self::from_persisted(stats.doc_length, &stats.term_counts)
        }
    }
}

impl cassie_search::query::DocumentPositions for SearchTermStats {
    fn positions(&self, term: &str) -> Option<&[u32]> {
        self.positions.as_ref()?.get(term).map(Vec::as_slice)
    }
}

#[cfg(test)]
impl SingleFieldSearchContext {
    pub(crate) fn from_term_stats<'a, I>(
        field: &str,
        documents: I,
        field_boost: &HashMap<String, f64>,
        field_k1: &HashMap<String, f64>,
        field_b: &HashMap<String, f64>,
    ) -> Self
    where
        I: IntoIterator<Item = &'a SearchTermStats>,
    {
        let field = crate::sql::ColumnIdentifierPath::reference_field_key(field);
        let mut context = Self {
            boost: field_boost.get(&field).copied().unwrap_or(1.0),
            k1: field_k1
                .get(&field)
                .copied()
                .unwrap_or(crate::search::bm25::DEFAULT_BM25_K1),
            b: field_b
                .get(&field)
                .copied()
                .unwrap_or(crate::search::bm25::DEFAULT_BM25_B),
            ..Default::default()
        };
        let mut docs_with_field = 0usize;
        let mut length_sum = 0usize;

        for stats in documents {
            context.total_documents += 1;
            if !stats.has_text {
                continue;
            }

            docs_with_field += 1;
            length_sum += stats.doc_length;
            for term in stats.term_counts.keys() {
                context
                    .doc_frequency
                    .entry(term.clone())
                    .and_modify(|count| *count += 1)
                    .or_insert(1);
            }
        }

        if docs_with_field > 0 {
            context.avg_doc_length = usize_to_f64(length_sum) / usize_to_f64(docs_with_field);
        }

        context
    }

    pub(crate) fn score_term_stats(
        &self,
        source_stats: &SearchTermStats,
        query_terms: &[String],
    ) -> f64 {
        if query_terms.is_empty() || !source_stats.has_text || source_stats.doc_length == 0 {
            return 0.0;
        }

        let dl = usize_to_f64(source_stats.doc_length);
        let docs = usize_to_f64(self.total_documents.max(1));
        let avg_dl = if self.avg_doc_length > 0.0 {
            self.avg_doc_length
        } else {
            dl
        };

        let mut score = 0.0;
        for term in query_terms {
            let tf = usize_to_f64(source_stats.term_counts.get(term).copied().unwrap_or(0));
            if tf == 0.0 {
                continue;
            }

            let df = usize_to_f64(self.doc_frequency.get(term).copied().unwrap_or(0));
            score += crate::search::bm25_score(tf, df, docs, self.k1, self.b, dl, avg_dl);
        }

        score * self.boost
    }
}

impl SearchContext {
    pub(crate) fn with_analyzers(field_analyzer: HashMap<String, AnalyzerConfig>) -> Self {
        Self {
            field_analyzer,
            ..Default::default()
        }
    }

    pub(crate) fn add_snippet_terms(
        &mut self,
        field: &str,
        terms: Vec<String>,
        memory: &mut cassie_runtime::controls::QueryMemoryReservation,
    ) -> Result<(), cassie_runtime::CassieError> {
        let vocabulary = self.doc_frequency.entry(field.to_owned()).or_default();
        for term in terms {
            if vocabulary.contains_key(term.as_str()) {
                continue;
            }
            let bytes = cassie_runtime::memory::retained::hash_table_bytes::<(String, usize)>(1)?;
            memory.try_grow(bytes.saturating_add(term.capacity()))?;
            vocabulary.insert(term, 1);
        }
        Ok(())
    }

    pub(crate) fn from_persisted_field_statistics(
        field: &str,
        statistics: &PersistedFieldStatistics<'_>,
    ) -> Self {
        let field = crate::sql::ColumnIdentifierPath::reference_field_key(field);
        Self {
            total_documents: statistics.total_documents,
            doc_frequency: HashMap::from([(
                field.clone(),
                statistics
                    .document_frequency
                    .iter()
                    .map(|(term, count)| (term.clone(), *count))
                    .collect(),
            )]),
            avg_doc_length: HashMap::from([(field, statistics.average_document_length)]),
            doc_boost: statistics.field_boost.clone(),
            field_k1: statistics.field_k1.clone(),
            field_b: statistics.field_b.clone(),
            field_analyzer: statistics.field_analyzer.clone(),
            prepared_queries: super::search_prepared::PreparedQueryCache::default(),
            relations: HashMap::new(),
            memory: None,
        }
    }

    /// `self`, with the columns of `relations` searching their own context.
    pub(crate) fn with_relations(mut self, relations: HashMap<String, Arc<SearchContext>>) -> Self {
        self.relations = relations;
        self
    }

    /// Keeps `memory`, which was reserved for the counted words, with them.
    pub(crate) fn with_memory(mut self, memory: QueryMemoryReservation) -> Self {
        self.memory = Some(Arc::new(memory));
        self
    }

    /// The context that `field` searches with.
    pub(crate) fn of_field(&self, field: &str) -> &Self {
        self.relations.get(field).map_or(self, Arc::as_ref)
    }

    pub(crate) fn from_rows<'a, I, R>(
        rows: I,
        text_fields: &[String],
        field_boost: &HashMap<String, f64>,
        field_k1: &HashMap<String, f64>,
        field_b: &HashMap<String, f64>,
        field_analyzer: &HashMap<String, AnalyzerConfig>,
    ) -> Self
    where
        I: IntoIterator<Item = &'a R>,
        R: RowAccess + 'a,
    {
        let mut statistics =
            SearchStatistics::new(text_fields, field_boost, field_k1, field_b, field_analyzer);
        for row in rows {
            statistics.add(row);
        }
        statistics.finish()
    }

    pub(crate) fn total_documents(&self) -> usize {
        self.total_documents
    }

    /// Count the materialized values of a derived column once, with the
    /// analyzer and scoring options of the original stored column.
    pub(super) fn for_source_values<'a>(
        &self,
        field: &str,
        values: impl Iterator<Item = &'a Value>,
        controls: &cassie_runtime::controls::QueryExecutionControls,
    ) -> Result<Self, cassie_runtime::CassieError> {
        let field = crate::sql::ColumnIdentifierPath::reference_field_key(field);
        let mut statistics = SearchStatistics::new(
            std::slice::from_ref(&field),
            &self.doc_boost,
            &self.field_k1,
            &self.field_b,
            &self.field_analyzer,
        );
        let mut memory = controls.reserve_query_memory(0)?;
        for value in values {
            controls.check_interruption()?;
            statistics.context.total_documents += 1;
            if let Value::String(text) = value {
                memory.try_grow(statistics.add_text(&field, text))?;
            }
        }
        Ok(statistics.finish().with_memory(memory))
    }

    pub(crate) fn from_term_stats<'a, I>(
        field: &str,
        documents: I,
        field_boost: &HashMap<String, f64>,
        field_k1: &HashMap<String, f64>,
        field_b: &HashMap<String, f64>,
        field_analyzer: &HashMap<String, AnalyzerConfig>,
    ) -> Self
    where
        I: IntoIterator<Item = &'a SearchTermStats>,
    {
        let field = crate::sql::ColumnIdentifierPath::reference_field_key(field);
        let mut context = Self {
            doc_boost: field_boost.clone(),
            field_k1: field_k1.clone(),
            field_b: field_b.clone(),
            field_analyzer: field_analyzer.clone(),
            ..Default::default()
        };
        let mut docs_with_field = 0usize;
        let mut length_sum = 0usize;

        for stats in documents {
            context.total_documents += 1;
            if !stats.has_text {
                continue;
            }

            docs_with_field += 1;
            length_sum += stats.doc_length;
            for term in stats.term_counts.keys() {
                context
                    .doc_frequency
                    .entry(field.clone())
                    .or_default()
                    .entry(term.clone())
                    .and_modify(|count| *count += 1)
                    .or_insert(1);
            }
        }

        if docs_with_field > 0 {
            context.avg_doc_length.insert(
                field,
                usize_to_f64(length_sum) / usize_to_f64(docs_with_field),
            );
        }

        context
    }

    fn average_doc_length(&self, field: &str) -> Option<f64> {
        self.avg_doc_length
            .get(&crate::sql::ColumnIdentifierPath::reference_field_key(
                field,
            ))
            .copied()
    }

    fn document_frequency(&self, field: &str, term: &str) -> Option<usize> {
        self.doc_frequency
            .get(&crate::sql::ColumnIdentifierPath::reference_field_key(
                field,
            ))
            .and_then(|terms| terms.get(term).copied())
    }

    fn field_boost(&self, field: &str) -> f64 {
        self.doc_boost
            .get(&crate::sql::ColumnIdentifierPath::reference_field_key(
                field,
            ))
            .copied()
            .unwrap_or(1.0)
    }

    fn field_k1(&self, field: &str) -> f64 {
        self.field_k1
            .get(&crate::sql::ColumnIdentifierPath::reference_field_key(
                field,
            ))
            .copied()
            .unwrap_or(crate::search::bm25::DEFAULT_BM25_K1)
    }

    fn field_b(&self, field: &str) -> f64 {
        self.field_b
            .get(&crate::sql::ColumnIdentifierPath::reference_field_key(
                field,
            ))
            .copied()
            .unwrap_or(crate::search::bm25::DEFAULT_BM25_B)
    }

    /// Whether `source` contains a query term, and its score. A document that
    /// matches can score zero (a zero boost scales every score to zero), so the
    /// match is decided from term presence and never from the score.
    pub(crate) fn match_and_score_text(
        &self,
        field: Option<&str>,
        source: &str,
        query: &str,
    ) -> (bool, f64) {
        let analyzer = field.map_or_default(|field| self.analyzer_for_field(field));
        let query_terms = prepare_query_terms_with_analyzer(query, &analyzer);
        let source_stats = SearchTermStats::from_text_with_analyzer(Some(source), &analyzer);
        (
            source_stats.contains_any_term(&query_terms),
            self.score_term_stats(field, &source_stats, &query_terms),
        )
    }

    pub(crate) fn analyzer_for_field(&self, field: &str) -> AnalyzerConfig {
        self.of_field(field)
            .field_analyzer
            .get(&crate::sql::ColumnIdentifierPath::reference_field_key(
                field,
            ))
            .cloned()
            .unwrap_or_default()
    }

    pub(crate) fn score_term_stats(
        &self,
        field: Option<&str>,
        source_stats: &SearchTermStats,
        query_terms: &[String],
    ) -> f64 {
        if query_terms.is_empty() || !source_stats.has_text || source_stats.doc_length == 0 {
            return 0.0;
        }
        if let Some(relation) = field.and_then(|field| self.relations.get(field)) {
            return relation.score_term_stats(field, source_stats, query_terms);
        }
        let dl = usize_to_f64(source_stats.doc_length);
        let docs = usize_to_f64(self.total_documents.max(1));
        let field = field.map(crate::sql::ColumnIdentifierPath::reference_field_key);
        let avg_dl = field
            .as_deref()
            .and_then(|field| self.average_doc_length(field))
            .unwrap_or(dl);
        let boost = field
            .as_deref()
            .map_or(1.0, |field| self.field_boost(field));
        let (k1, b) = field.as_deref().map_or(
            (
                crate::search::bm25::DEFAULT_BM25_K1,
                crate::search::bm25::DEFAULT_BM25_B,
            ),
            |field| (self.field_k1(field), self.field_b(field)),
        );

        let mut score = 0.0;
        for term in query_terms {
            // `query_terms` are already analyzed; analyzing them again would
            // re-stem them (Snowball stemming is not idempotent).
            let tf = usize_to_f64(source_stats.term_counts.get(term).copied().unwrap_or(0));
            if tf == 0.0 {
                continue;
            }

            let df = field
                .as_deref()
                .and_then(|field| self.document_frequency(field, term))
                .map_or(0.0, usize_to_f64);
            score += crate::search::bm25_score(tf, df, docs, k1, b, dl, avg_dl);
        }

        // A huge boost must not overflow the score to infinity.
        (score * boost).min(f64::MAX)
    }
}

pub(super) fn simple_search_score(haystack: &str, query: &str) -> f64 {
    if query.trim().is_empty() {
        return 0.0;
    }

    let haystack_tokens = crate::search::tokenizer::tokenize(haystack)
        .into_iter()
        .collect::<HashSet<_>>();
    let query_tokens = crate::search::tokenizer::tokenize(query);

    if query_tokens.is_empty() {
        return 0.0;
    }

    let mut hits = 0f64;
    for token in &query_tokens {
        if haystack_tokens.contains(token.as_str()) {
            hits += 1.0;
        }
    }
    hits / usize_to_f64(query_tokens.len())
}

pub(super) fn token_counts(tokens: &[String]) -> HashMap<String, usize> {
    let mut out = HashMap::new();
    for token in tokens {
        out.entry(token.clone())
            .and_modify(|count| *count += 1)
            .or_insert(1);
    }
    out
}

#[cfg(test)]
pub(crate) fn prepare_query_terms(query: &str) -> Vec<String> {
    prepare_query_terms_with_analyzer(query, &AnalyzerConfig::default())
}

pub(crate) fn prepare_query_terms_with_analyzer(
    query: &str,
    analyzer: &AnalyzerConfig,
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut terms = Vec::new();
    for token in analyzer.analyze(query) {
        if seen.insert(token.clone()) {
            terms.push(token);
        }
    }
    terms
}

#[cfg(test)]
mod snippet_vocabulary_tests {
    use super::{HashMap, SearchContext};
    use crate::config::CassieRuntimeLimits;
    use cassie_runtime::controls::QueryExecutionControls;
    use cassie_runtime::CassieError;

    #[test]
    fn should_preserve_snippet_vocabulary_capacity_when_term_admission_fails() {
        // Arrange
        let mut context = SearchContext::default();
        context
            .doc_frequency
            .insert("empty".to_owned(), HashMap::new());
        context
            .doc_frequency
            .insert("seeded".to_owned(), HashMap::from([("seen".to_owned(), 7)]));
        let controls = QueryExecutionControls::from_limits(
            &CassieRuntimeLimits {
                query_memory_budget_bytes: 1,
                ..Default::default()
            },
            std::time::Instant::now(),
        );
        let mut memory = controls.reserve_query_memory(0).unwrap();

        // Act
        let duplicate = context.add_snippet_terms("seeded", vec!["seen".to_owned()], &mut memory);
        let rejected = context.add_snippet_terms("empty", vec!["new".to_owned()], &mut memory);

        // Assert
        duplicate.expect("existing terms need no new reservation");
        assert_eq!(context.doc_frequency["seeded"]["seen"], 7);
        assert!(matches!(rejected, Err(CassieError::ResourceLimit(_))));
        assert_eq!(context.doc_frequency["empty"].capacity(), 0);
        assert_eq!(controls.current_query_memory_bytes(), 0);
    }
}
