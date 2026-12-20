use std::collections::{BTreeMap, HashMap, HashSet};
use std::convert::Infallible;

use cassie_search::analyzer::AnalyzerConfig;
use cassie_search::bm25_score;
use cassie_search::inverted_index::InvertedIndex;
use cassie_search::query::{
    matching_terms_in, CompiledQuery, DocumentPositions, ResolveError, ResolvedQuery,
    SearchQueryError, SearchQueryInput, SearchSyntax, TermMatcher, Vocabulary,
};

pub(super) const QUERY: &str = r#"("red and shoes"~1 OR sneak*) NOT damaged"#;
pub(super) const CORPUS_TEXTS: [&str; 8] = [
    "Red and shoes ship today",
    "We stock red woven trail shoes",
    "Red shoes ship early",
    "Shoes and red heels",
    "Sneakers arrive tomorrow",
    "Red and shoes damaged",
    "Damaged sneakers arrived",
    "Track the parcel",
];
pub(super) const PHRASE_HITS: [usize; 3] = [0, 1, 4];

pub(super) struct Document {
    positions: BTreeMap<String, Vec<u32>>,
    length: u32,
}

impl Document {
    pub(super) fn from_text(text: &str, analyzer: &AnalyzerConfig) -> Self {
        let tokens = analyzer.analyze_positioned(text);
        let length = u32::try_from(tokens.len()).expect("fixture term count fits u32");
        let mut positions = BTreeMap::<String, Vec<u32>>::new();
        for (position, term) in tokens {
            positions.entry(term).or_default().push(position);
        }
        Self { positions, length }
    }

    pub(super) fn score(&self, matched_terms: &[String]) -> f64 {
        matched_terms
            .iter()
            .map(|term| {
                let tf = self.positions(term).map_or(0, <[u32]>::len);
                let tf = f64::from(u32::try_from(tf).expect("fixture frequency fits u32"));
                let df = if term == "sneakers" { 2.0 } else { 5.0 };
                bm25_score(tf, df, 8.0, 1.2, 0.75, f64::from(self.length), 3.5)
            })
            .sum()
    }
}

impl DocumentPositions for Document {
    fn positions(&self, term: &str) -> Option<&[u32]> {
        self.positions.get(term).map(Vec::as_slice)
    }
}

pub(super) struct Words(pub(super) Vec<String>);

impl Vocabulary for Words {
    type Error = Infallible;

    fn matching_terms(
        &self,
        matchers: &[TermMatcher],
        limit: usize,
    ) -> Result<Vec<Vec<String>>, Self::Error> {
        Ok(matching_terms_in(
            self.0.iter().map(String::as_str),
            matchers,
            limit,
        ))
    }
}

pub(super) fn query_input(text: &str) -> SearchQueryInput {
    SearchQueryInput::new(text, SearchSyntax::Query)
}

pub(super) fn words_with_controls() -> Words {
    let mut words = (0..116)
        .map(|word| format!("reference{word:03}"))
        .collect::<Vec<_>>();
    words.extend(
        [
            "sneakerhead",
            "sneakers",
            "sneak",
            "sneaker",
            "sneer",
            "smear",
            "café",
            "cafés",
            "cafe",
            "cafè",
            "caéf",
            "caféine",
        ]
        .map(str::to_owned),
    );
    Words(words)
}

pub(super) fn should_resolve_only_expected_vocabulary_terms(
    query: &CompiledQuery,
    vocabulary: &Words,
    expected_terms: &[&str],
) {
    // Arrange
    let expected = expected_terms;
    // Act
    let resolved = query.resolve(vocabulary).expect("within expansion budget");
    // Assert
    assert_eq!(resolved.positive_terms(), expected);
    assert!(!resolved.is_empty());
}

pub(super) fn should_refuse_vocabulary_over_the_per_item_budget(
    query: &CompiledQuery,
    vocabulary: &Words,
) {
    // Arrange
    let expected_limit = "max_expansions_per_item";
    // Act
    let output = query.resolve(vocabulary);
    // Assert
    let Err(ResolveError::Query(SearchQueryError::ResourceLimit(message))) = output else {
        panic!("expected vocabulary limit error");
    };
    assert!(message.contains(expected_limit));
}

pub(super) fn should_match_phrase_slop_and_boolean_intent(
    resolved: &ResolvedQuery,
    documents: &[Document],
) {
    // Arrange
    let expected: [Option<&[&str]>; 8] = [
        Some(&["red", "shoes"]),
        Some(&["red", "shoes"]),
        None,
        None,
        Some(&["sneakers"]),
        None,
        None,
        None,
    ];
    // Act
    let matches = documents
        .iter()
        .map(|document| resolved.matched_terms(document))
        .collect::<Vec<_>>();
    // Assert
    assert_eq!(matches.len(), expected.len());
    for (actual, expected) in matches.iter().zip(expected) {
        assert_eq!(actual.is_some(), expected.is_some());
        if let (Some(actual), Some(expected)) = (actual, expected) {
            assert_eq!(actual.as_slice(), expected);
        }
    }
}

pub(super) fn should_highlight_positions_from_satisfied_positive_branches(
    resolved: &ResolvedQuery,
    documents: &[Document],
) {
    // Arrange
    let expected: [&[u32]; 8] = [&[0, 2], &[2, 5], &[], &[], &[0], &[], &[], &[]];
    // Act
    let positions = documents
        .iter()
        .map(|document| resolved.highlight_positions(document))
        .collect::<Vec<_>>();
    // Assert
    assert_eq!(positions, expected);
}

pub(super) fn rank(resolved: &ResolvedQuery, documents: &[Document]) -> Vec<(usize, f64)> {
    let mut scored = documents
        .iter()
        .enumerate()
        .filter_map(|(row, document)| {
            let matched = resolved.matched_terms(document)?;
            Some((row, document.score(&matched)))
        })
        .collect::<Vec<_>>();
    scored.sort_by(|left, right| right.1.total_cmp(&left.1));
    scored
}

pub(super) fn should_rank_phrase_and_prefix_hits(resolved: &ResolvedQuery, documents: &[Document]) {
    // Arrange
    let expected = [
        (4, 1.360_440_084_145_916_8),
        (0, 0.930_569_063_865_770_8),
        (1, 0.762_224_911_608_646_4),
    ];
    // Act
    let scored = rank(resolved, documents);
    // Assert
    assert_eq!(scored.len(), PHRASE_HITS.len());
    for ((row, score), (expected_row, expected_score)) in scored.into_iter().zip(expected) {
        assert_eq!(row, expected_row);
        assert!(
            (score - expected_score).abs() < 1e-12,
            "row {row} scored {score}, expected {expected_score}"
        );
    }
}

pub(super) const INDEX_TERMS: [&str; 5] = ["common", "shared", "red", "green", "blue"];
const TOKENS: [&[&str]; 4] = [
    &["common", "shared", "shared", "blue"],
    &["common", "shared", "red"],
    &["common", "green", "green"],
    &["common", "green", "blue"],
];

pub(super) struct IndexRows {
    pub(super) ids: Vec<String>,
    pub(super) tokens: [Vec<String>; 4],
}

impl IndexRows {
    pub(super) fn new(count: usize) -> Self {
        Self {
            ids: (0..count).map(|row| format!("document-{row:04}")).collect(),
            tokens: TOKENS.map(|tokens| tokens.iter().map(|term| (*term).to_owned()).collect()),
        }
    }

    pub(super) fn build(&self) -> InvertedIndex {
        let mut index = InvertedIndex::default();
        for (row, id) in self.ids.iter().enumerate() {
            index.index_document(id, &self.tokens[row % self.tokens.len()]);
        }
        index
    }
}

pub(super) fn should_build_exact_posting_ids_and_frequencies(rows: &IndexRows) {
    // Arrange
    let expected = [
        ("common", [1, 1, 1, 1]),
        ("shared", [2, 1, 0, 0]),
        ("red", [0, 1, 0, 0]),
        ("green", [0, 0, 2, 1]),
        ("blue", [1, 0, 0, 1]),
    ];
    // Act
    let index = rows.build();
    // Assert
    for (term, pattern) in expected {
        let ids_and_freq = rows
            .ids
            .iter()
            .enumerate()
            .filter_map(|(row, id)| {
                let freq = pattern[row % pattern.len()];
                (freq != 0).then_some((id.clone(), freq))
            })
            .collect::<Vec<_>>();
        assert_eq!(index.postings(term), Some(&ids_and_freq));
    }
}

pub(super) fn should_replace_only_the_selected_documents_postings(
    index: &mut InvertedIndex,
    rows: &IndexRows,
    term_counts: &HashMap<String, usize>,
) {
    // Arrange
    let id = &rows.ids[0];
    let expected_blue = index
        .postings("blue")
        .expect("blue is indexed")
        .iter()
        .filter(|(posted, _)| posted != id)
        .cloned()
        .collect::<Vec<_>>();
    let expected_amber = vec![(id.clone(), 2)];
    let expected_shared = index.postings("shared").expect("shared is indexed");
    let mut expected_shared = expected_shared[1..].to_vec();
    expected_shared.push((id.clone(), 1));
    // Act
    index.index_term_counts(id, term_counts);
    // Assert
    assert_eq!(index.postings("blue"), Some(&expected_blue));
    assert_eq!(index.postings("amber"), Some(&expected_amber));
    assert_eq!(index.postings("shared"), Some(&expected_shared));
}

pub(super) fn should_merge_overlapping_postings_without_duplicates(
    index: &InvertedIndex,
    rows: &IndexRows,
    terms: &[String],
) {
    // Arrange
    let expected = rows
        .ids
        .iter()
        .enumerate()
        .filter(|(row, _)| row % 4 != 2)
        .map(|(_, id)| id.clone())
        .collect::<HashSet<_>>();
    // Act
    let candidates = index.candidate_documents(terms);
    // Assert
    assert_eq!(candidates, expected);
}

pub(super) const REALISTIC_TEXTS: &[(&str, &[&str])] = &[
    (
        "Payment received for order 0142. The payment processor recorded an authorization.",
        &["payment", "received", "order", "0142", "payment", "processor", "recorded", "authorization"],
    ),
    (
        "Warehouse staff attempted delivery at 08:30. The customer requested a new delivery window.",
        &["warehouse", "staff", "attempted", "delivery", "08", "30", "customer", "requested", "new", "delivery", "window"],
    ),
    (
        "An invalid label blocked the shipment. Staff printed a corrected label before pickup.",
        &["invalid", "label", "blocked", "shipment", "staff", "printed", "corrected", "label", "before", "pickup"],
    ),
    (
        "Café equipment shipped from Montréal. The customer signed for two packages.",
        &["café", "equipment", "shipped", "montréal", "customer", "signed", "two", "packages"],
    ),
    (
        "Inventory counted 16 filters, but stock fell to 14 after a damaged return.",
        &["inventory", "counted", "16", "filters", "stock", "fell", "14", "after", "damaged", "return"],
    ),
    (
        "SÃO PAULO receipt: Correios accepted the parcel; tracking was delayed.",
        &["são", "paulo", "receipt", "correios", "accepted", "parcel", "tracking", "delayed"],
    ),
    (
        "Café and Cafe\u{301} labels share a product code. An operator confirmed the spelling.",
        &["café", "cafe\u{301}", "labels", "share", "product", "code", "operator", "confirmed", "spelling"],
    ),
    (
        "The nightly projection lagged during a reconnect. The event stream kept its offset.",
        &["nightly", "projection", "lagged", "during", "reconnect", "event", "stream", "kept", "its", "offset"],
    ),
];

pub(super) fn build_text_index(ids: &[String]) -> (InvertedIndex, usize) {
    let mut index = InvertedIndex::default();
    let mut tokens_observed = 0;
    for (id, &(text, _)) in ids.iter().zip(REALISTIC_TEXTS) {
        let tokens = cassie_search::tokenize(std::hint::black_box(text));
        tokens_observed += tokens.len();
        index.index_document(id, &tokens);
    }
    (index, tokens_observed)
}

pub(super) fn should_index_exact_terms_from_independent_texts(ids: &[String]) {
    // Arrange
    let mut expected_postings = BTreeMap::<&str, Vec<(String, usize)>>::new();
    for (id, &(text, expected)) in ids.iter().zip(REALISTIC_TEXTS) {
        assert_eq!(cassie_search::tokenize(text), expected);
        let mut frequencies = BTreeMap::new();
        for &term in expected {
            *frequencies.entry(term).or_insert(0) += 1;
        }
        for (term, frequency) in frequencies {
            expected_postings
                .entry(term)
                .or_default()
                .push((id.clone(), frequency));
        }
    }
    // Act
    let (index, tokens) = build_text_index(ids);
    // Assert
    assert_eq!(tokens, 74);
    for (term, posted) in expected_postings {
        assert_eq!(index.postings(term), Some(&posted));
    }
}
