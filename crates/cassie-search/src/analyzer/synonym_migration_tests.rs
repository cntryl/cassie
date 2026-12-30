use super::AnalyzerConfig;
use std::collections::BTreeMap;

/// Refs #2703.
#[test]
fn should_keep_existing_synonym_definitions_when_english_stems_converge() {
    // Arrange
    let options = |synonyms: &str| {
        BTreeMap::from([
            ("stemming".to_owned(), "english".to_owned()),
            ("synonyms".to_owned(), synonyms.to_owned()),
        ])
    };
    let singleton = options("geologist,geology");
    let overlapping = options("geologist,rock;geology,stone");

    // Act
    let collapsed = AnalyzerConfig::from_persisted_index_options(&singleton)
        .expect("read existing singleton after stemming");
    let combined = AnalyzerConfig::from_persisted_index_options(&overlapping)
        .expect("read existing groups that share a new stem");

    // Assert
    assert_eq!(collapsed.analyze("geologist geology"), ["geolog", "geolog"]);
    assert_eq!(
        combined.analyze("geologist rock stone"),
        ["geolog", "geolog", "geolog"]
    );
    assert!(AnalyzerConfig::from_index_options(&singleton).is_err());
    assert!(AnalyzerConfig::from_index_options(&overlapping).is_err());
}
