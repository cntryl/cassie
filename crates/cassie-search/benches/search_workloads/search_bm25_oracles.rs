use cassie_search::analyzer::AnalyzerConfig;
use cassie_search::{bm25_score, snippet};

pub(super) type ScoreInput = [f64; 7];

pub(super) const LENGTH_FREQUENCY: &[(ScoreInput, f64)] = &[
    (
        [1.0, 50.0, 100.0, 1.0, 0.75, 10.0, 10.0],
        std::f64::consts::LN_2,
    ),
    (
        [1.0, 50.0, 100.0, 1.0, 0.75, 5.0, 10.0],
        0.853_104_222_227_625,
    ),
    (
        [1.0, 50.0, 100.0, 1.0, 0.75, 20.0, 10.0],
        0.504_107_040_407_232_9,
    ),
    (
        [3.0, 50.0, 100.0, 1.0, 0.75, 10.0, 10.0],
        1.039_720_770_839_917_9,
    ),
];

pub(super) const BOUNDARIES: &[(ScoreInput, f64)] = &[
    ([0.0, 1.0, 10.0, 1.2, 0.75, 5.0, 5.0], 0.0),
    ([2.0, 0.0, 10.0, 1.2, 0.75, 5.0, 5.0], 0.0),
    ([2.0, 1.0, 0.0, 1.2, 0.75, 5.0, 5.0], 0.0),
    (
        [1.0, 11.0, 10.0, 1.2, 0.75, 5.0, 5.0],
        0.046_520_015_634_892_91,
    ),
    (
        [3.0, 1.0, 10.0, 1e308, 0.0, 5.0, 5.0],
        5.977_290_494_070_618,
    ),
    (
        [1.0, 50.0, 100.0, 1.0, 0.75, 1.0, 0.0],
        std::f64::consts::LN_2,
    ),
];

pub(super) const SNIPPETS: &[(&str, &str)] = &[
    (
        "İCAFÉ and Cafe\u{301}",
        "İCAFÉ and <mark>Cafe\u{301}</mark>",
    ),
    (
        "Café, 東京, CAFÉ",
        "<mark>Café</mark>, <mark>東京</mark>, <mark>CAFÉ</mark>",
    ),
    ("Tea and cakes", "Tea and cakes"),
    (
        "東京: Cafe\u{301} again",
        "<mark>東京</mark>: <mark>Cafe\u{301}</mark> again",
    ),
];

pub(super) fn should_score_against_bm25_reference(cases: &[(ScoreInput, f64)]) {
    for &(input, expected) in cases {
        // Arrange
        let [tf, df, n, k1, b, dl, avgdl] = input;
        // Act
        let result = bm25_score(tf, df, n, k1, b, dl, avgdl);
        // Assert
        assert!(result.is_finite());
        assert!(
            (result - expected).abs() < 1e-12,
            "{input:?} scored {result}; expected {expected}"
        );
    }
}

pub(super) fn should_render_original_unicode_text(analyzer: &AnalyzerConfig, terms: &[String]) {
    for &(input, expected) in SNIPPETS {
        // Arrange
        let text = input;
        // Act
        let output = snippet(text, terms, analyzer);
        // Assert
        assert_eq!(output, expected);
    }
}
