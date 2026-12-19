use crate::analyzer::AnalyzerConfig;
use std::collections::HashSet;
use std::sync::LazyLock;

#[must_use]
pub fn tokenize(input: &str) -> Vec<String> {
    static DEFAULT: LazyLock<AnalyzerConfig> = LazyLock::new(AnalyzerConfig::default);
    DEFAULT.analyze(input)
}

pub fn stop_words() -> &'static HashSet<&'static str> {
    use std::sync::OnceLock;
    static WORDS: OnceLock<HashSet<&'static str>> = OnceLock::new();

    WORDS.get_or_init(|| {
        let words = [
            "a", "an", "and", "are", "as", "at", "be", "but", "by", "for", "from", "if", "in",
            "into", "is", "it", "no", "not", "of", "on", "or", "that", "the", "this", "to", "with",
            "was", "would", "you",
        ];
        words.into_iter().collect()
    })
}

#[cfg(test)]
mod tests {
    use super::tokenize;
    use crate::analyzer::AnalyzerConfig;

    #[test]
    fn should_match_fresh_default_analysis_across_independent_inputs() {
        // Arrange
        let inputs = [
            "The Café and CATS",
            "THE",
            "one, two, one!",
            "",
            "The Café and CATS",
        ];
        let expected = inputs.map(|text| AnalyzerConfig::default().analyze(text));
        // Act
        let tokens = inputs.map(tokenize);
        // Assert
        assert_eq!(tokens, expected);
        assert_eq!(tokens[0], ["café", "cats"]);
        assert_eq!(tokens[1], Vec::<String>::new());
    }
}
