use std::collections::BTreeMap;

use super::{AnalyzerConfig, TokenOccurrence};

#[test]
fn should_preserve_ascii_source_spans_in_both_tokenizers() {
    for tokenizer in ["standard", "whitespace"] {
        for case_folding in [false, true] {
            for byte in 0..=127 {
                // Arrange
                let analyzer = AnalyzerConfig {
                    tokenizer: tokenizer.to_owned(),
                    case_folding,
                    accent_folding: true,
                    ..AnalyzerConfig::default()
                };
                let text = format!("X{}Y", char::from(byte));
                let (left, right) = if case_folding { ("x", "y") } else { ("X", "Y") };
                let splits = if tokenizer == "standard" {
                    !byte.is_ascii_alphanumeric()
                } else {
                    matches!(byte, b'\t'..=b'\r' | b' ')
                };
                let expected = if splits {
                    vec![
                        TokenOccurrence {
                            position: 0,
                            term: left.to_owned(),
                            span: (0, 1),
                        },
                        TokenOccurrence {
                            position: 1,
                            term: right.to_owned(),
                            span: (2, 3),
                        },
                    ]
                } else {
                    let term = if case_folding {
                        text.to_lowercase()
                    } else {
                        text.clone()
                    };
                    vec![TokenOccurrence {
                        position: 0,
                        term,
                        span: (0, 3),
                    }]
                };
                let terms = expected
                    .iter()
                    .map(|token| token.term.clone())
                    .collect::<Vec<_>>();
                let expected_spans = expected.iter().map(|token| token.span).collect::<Vec<_>>();

                // Act
                let occurrences = analyzer.token_occurrences(&text);
                let spans = analyzer.matching_spans(&text, &terms);

                // Assert
                assert_eq!(occurrences, expected, "{tokenizer} with byte {byte:#04x}");
                assert_eq!(spans, expected_spans, "{tokenizer} with byte {byte:#04x}");
            }
        }
    }
}

#[test]
fn should_map_canonical_ascii_terms_to_original_byte_spans() {
    // Arrange
    let analyzer = AnalyzerConfig::from_index_options(&BTreeMap::from([
        ("accent_folding".to_owned(), "true".to_owned()),
        ("stemming".to_owned(), "english".to_owned()),
        ("synonyms".to_owned(), "car,auto".to_owned()),
    ]))
    .expect("valid analyzer options");
    let text = "THE running CarS and cars";
    let terms = ["auto".to_owned()];
    let expected = [
        (1, "run", (4, 11)),
        (2, "auto", (12, 16)),
        (4, "auto", (21, 25)),
    ]
    .map(|(position, term, span)| TokenOccurrence {
        position,
        term: term.to_owned(),
        span,
    });

    // Act
    let occurrences = analyzer.token_occurrences(text);
    let spans = analyzer.matching_spans(text, &terms);

    // Assert
    assert_eq!(occurrences, expected);
    assert_eq!(spans, [(12, 16), (21, 25)]);
}

#[test]
fn should_map_original_unicode_offsets_when_folded_byte_length_matches_source() {
    // Arrange
    let analyzer = AnalyzerConfig {
        accent_folding: true,
        ..AnalyzerConfig::default()
    };
    let text = "Ⱥ É";
    let terms = ["ⱥ".to_owned(), "e".to_owned()];
    let expected =
        [(0, "ⱥ", (0, 2)), (1, "e", (3, 5))].map(|(position, term, span)| TokenOccurrence {
            position,
            term: term.to_owned(),
            span,
        });

    // Act
    let occurrences = analyzer.token_occurrences(text);
    let spans = analyzer.matching_spans(text, &terms);

    // Assert
    assert_eq!(occurrences, expected);
    assert_eq!(spans, [(0, 2), (3, 5)]);
}

#[test]
fn should_preserve_contextual_unicode_source_spans() {
    for (name, accent_folding, dotted_i, cafe) in [
        ("standard", false, "i\u{307}", "cafe\u{301}"),
        ("simple", true, "i", "cafe"),
    ] {
        // Arrange
        let analyzer = AnalyzerConfig {
            name: name.to_owned(),
            accent_folding,
            ..AnalyzerConfig::default()
        };
        let text = "ΟΣ İ Cafe\u{301}";
        let terms = ["ος".to_owned(), dotted_i.to_owned(), cafe.to_owned()];
        let expected = [(0, "ος", (0, 4)), (1, dotted_i, (5, 7)), (2, cafe, (8, 14))].map(
            |(position, term, span)| TokenOccurrence {
                position,
                term: term.to_owned(),
                span,
            },
        );

        // Act
        let occurrences = analyzer.token_occurrences(text);
        let spans = analyzer.matching_spans(text, &terms);

        // Assert
        assert_eq!(occurrences, expected, "{name}");
        assert_eq!(spans, [(0, 4), (5, 7), (8, 14)], "{name}");
    }
}
