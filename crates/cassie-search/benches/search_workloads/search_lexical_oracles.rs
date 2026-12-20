use std::collections::BTreeMap;
use std::convert::Infallible;

use cassie_search::analyzer::{AnalyzerConfig, TokenOccurrence};
use cassie_search::query::{
    CompiledQuery, SearchQueryError, SearchQueryInput, SearchSyntax, TermMatcher, Vocabulary,
};
use cassie_search::tokenize;

pub(super) type TermsFixture = (&'static str, &'static [&'static str]);

pub(super) const SHORT_ASCII: &[TermsFixture] = &[
    ("The Red MAP", &["red", "map"]),
    ("Select by Key", &["select", "key"]),
    ("Cache HIT!", &["cache", "hit"]),
    ("row 47", &["row", "47"]),
];

pub(super) const LONG_ASCII: &[TermsFixture] = &[
    (
        "The payment service writes a receipt after every captured order. Inventory workers read the receipt, update available stock, and publish the projected count. Client dashboards refresh from the projection.",
        &[
            "payment", "service", "writes", "receipt", "after", "every", "captured", "order",
            "inventory", "workers", "read", "receipt", "update", "available", "stock", "publish",
            "projected", "count", "client", "dashboards", "refresh", "projection",
        ],
    ),
    (
        "If the shipping label is missing, an operator reopens the delivery request. The warehouse scans the package again before adding it to the outbound trailer. A terminal confirms the resulting manifest entry.",
        &[
            "shipping", "label", "missing", "operator", "reopens", "delivery", "request",
            "warehouse", "scans", "package", "again", "before", "adding", "outbound", "trailer",
            "terminal", "confirms", "resulting", "manifest", "entry",
        ],
    ),
];

pub(super) const UNICODE: &[TermsFixture] = &[
    ("CAFÉ 東京", &["café", "東京"]),
    ("ΟΣ ΣΟ", &["ος", "σο"]),
    ("İzmir Straße", &["i\u{307}zmir", "straße"]),
    ("étoile Naïve", &["étoile", "naïve"]),
];

pub(super) const STOP_ONLY: &[TermsFixture] = &[
    ("The and are", &[]),
    ("FOR an IT", &[]),
    ("to be or NOT", &[]),
    ("is The", &[]),
];

pub(super) const EMPTY: &[TermsFixture] = &[("", &[]), (" ", &[]), ("\t\n", &[]), (" … ", &[])];

pub(super) const PUNCTUATION: &[TermsFixture] = &[
    ("v1.2—BETA", &["v1", "2", "beta"]),
    ("\u{301}Cafe\u{301}!", &["cafe\u{301}"]),
    ("check-in/check_out", &["check", "check", "out"]),
    ("'sync' (queue)", &["sync", "queue"]),
];

pub(super) const STOP_GAPS: &str = "The Alpha and BETA, gamma";
pub(super) const UNICODE_SPANS: &str = "İ and Cafe\u{301}, ÉTÉ";

type ConfiguredFixture = (
    &'static str,
    &'static [(&'static str, &'static str)],
    TermsFixture,
);

pub(super) const CONFIGURED_CASES: &[ConfiguredFixture] = &[
    (
        "whitespace",
        &[("tokenizer", "whitespace")],
        ("ETA, and Key: 123-A", &["eta,", "key:", "123-a"]),
    ),
    (
        "english-stem",
        &[("stemming", "english")],
        ("running and jumped", &["run", "jump"]),
    ),
    (
        "accent-simple",
        &[("analyzer", "simple"), ("accent_folding", "true")],
        (
            "İzmir and Café Cafe\u{301}",
            &["izmir", "and", "cafe", "cafe"],
        ),
    ),
    (
        "synonyms",
        &[("synonyms", "car,auto;tv,television")],
        (
            "CAR auto and TV Television",
            &["auto", "auto", "television", "television"],
        ),
    ),
];

pub(super) fn configured(options: &[(&str, &str)]) -> AnalyzerConfig {
    let options = options
        .iter()
        .map(|&(name, value)| (name.to_owned(), value.to_owned()))
        .collect::<BTreeMap<_, _>>();
    AnalyzerConfig::from_index_options(&options).expect("valid analyzer options")
}

pub(super) fn should_tokenize_to_expected_terms(fixtures: &[TermsFixture]) {
    for &(input, expected) in fixtures {
        // Arrange
        let text = input;
        // Act
        let terms = tokenize(text);
        // Assert
        assert_eq!(terms, expected, "{text:?}");
    }
}

pub(super) fn should_analyze_to_configured_terms(analyzer: &AnalyzerConfig, fixture: TermsFixture) {
    // Arrange
    let (input, expected) = fixture;
    // Act
    let terms = analyzer.analyze(input);
    // Assert
    assert_eq!(terms, expected);
}

pub(super) fn should_preserve_positions_across_stop_word_removal(analyzer: &AnalyzerConfig) {
    // Arrange
    let expected = [(1, "alpha"), (3, "beta"), (4, "gamma")]
        .map(|(position, term)| (position, term.to_owned()));
    // Act
    let positions = analyzer.analyze_positioned(STOP_GAPS);
    // Assert
    assert_eq!(positions, expected);
}

pub(super) fn should_preserve_ascii_origin_spans(analyzer: &AnalyzerConfig) {
    // Arrange
    let expected = [
        (1, "alpha", (4, 9)),
        (3, "beta", (14, 18)),
        (4, "gamma", (20, 25)),
    ]
    .map(|(position, term, span)| TokenOccurrence {
        position,
        term: term.to_owned(),
        span,
    });
    // Act
    let occurrences = analyzer.token_occurrences(STOP_GAPS);
    // Assert
    assert_eq!(occurrences, expected);
}

pub(super) fn should_preserve_unicode_origin_spans(analyzer: &AnalyzerConfig) {
    // Arrange
    let expected = [(0, "i", (0, 2)), (2, "cafe", (7, 13)), (3, "ete", (15, 20))].map(
        |(position, term, span)| TokenOccurrence {
            position,
            term: term.to_owned(),
            span,
        },
    );
    // Act
    let occurrences = analyzer.token_occurrences(UNICODE_SPANS);
    // Assert
    assert_eq!(occurrences, expected);
}

pub(super) fn should_highlight_only_the_selected_unicode_term(
    analyzer: &AnalyzerConfig,
    terms: &[String],
) {
    // Arrange
    let expected = [(7, 13), (15, 20)];
    // Act
    let spans = analyzer.matching_spans(UNICODE_SPANS, terms);
    // Assert
    assert_eq!(spans, expected);
}

pub(super) type QueryFixture = (&'static str, &'static [&'static str]);

pub(super) const QUERY_TERMS: &[TermsFixture] = &[
    ("Red shoes OR sneakers", &["red", "shoes", "sneakers"]),
    ("Café and tracking", &["café", "tracking"]),
];

pub(super) const BOOLEAN_PHRASE: &[QueryFixture] = &[
    (
        r#"("red and shoes"~1 OR sneaker) NOT damaged"#,
        &["red", "shoes", "sneaker"],
    ),
    ("(alpha OR beta) +gamma -delta", &["alpha", "beta", "gamma"]),
];

pub(super) const ESCAPED_PREFIX: &[QueryFixture] = &[
    (r"trace\* OR trac*", &["trace", "traced", "tracer"]),
    (r"trace\~ OR trac*", &["trace", "traced", "tracer"]),
];

pub(super) const REJECTED: &[&str] = &[r#""unclosed phrase"#, "red OR", "a*", r"trailing\"];

struct Words;

impl Vocabulary for Words {
    type Error = Infallible;

    fn matching_terms(
        &self,
        matchers: &[TermMatcher],
        limit: usize,
    ) -> Result<Vec<Vec<String>>, Self::Error> {
        Ok(cassie_search::query::matching_terms_in(
            ["tracer", "traced", "report"],
            matchers,
            limit,
        ))
    }
}

pub(super) fn should_compile_to_expected_positive_terms(
    analyzer: &AnalyzerConfig,
    input: &SearchQueryInput,
    expected: &[&str],
) {
    // Arrange
    let words = Words;
    // Act
    let query = CompiledQuery::compile(input, analyzer)
        .expect("valid query")
        .resolve(&words)
        .expect("valid vocabulary resolution");
    // Assert
    assert_eq!(query.positive_terms(), expected);
}

pub(super) fn should_reject_invalid_query(analyzer: &AnalyzerConfig, input: &SearchQueryInput) {
    // Arrange
    let expected_error = "invalid parameter";
    // Act
    let output = CompiledQuery::compile(input, analyzer);
    // Assert
    assert!(
        matches!(output, Err(SearchQueryError::InvalidParameter(_))),
        "{expected_error}: {input:?}"
    );
}

pub(super) fn query_input(text: &str) -> SearchQueryInput {
    SearchQueryInput::new(text, SearchSyntax::Query)
}
