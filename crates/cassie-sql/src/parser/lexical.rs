use std::borrow::Cow;

fn identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') || byte >= 128
}

pub(super) fn identifier_character(character: char) -> bool {
    character.is_alphanumeric()
        || matches!(character, '_' | '$')
        || !character.is_ascii() && !character.is_whitespace()
}

/// Bytes that can open a quoted literal or a dollar quote.
fn may_open_quote(byte: u8) -> bool {
    matches!(byte, b'\'' | b'"' | b'$')
}

/// Bytes that can open a comment.
fn may_open_comment(byte: u8) -> bool {
    matches!(byte, b'-' | b'/')
}

/// `quoted_end` or `comment_end` at `index`, skipping both calls for bytes that open neither.
fn skipped_end(input: &str, index: usize) -> Option<usize> {
    let byte = input.as_bytes()[index];
    if may_open_quote(byte) {
        if let Some(end) = quoted_end(input, index) {
            return Some(end);
        }
    }
    if may_open_comment(byte) {
        return comment_end(input, index);
    }
    None
}

/// The byte index of the next character, without decoding ASCII.
fn next_char(input: &str, index: usize) -> usize {
    let byte = input.as_bytes()[index];
    if byte.is_ascii() {
        index + 1
    } else {
        index + input[index..].chars().next().map_or(0, char::len_utf8)
    }
}

/// Tracks CASE nesting the way the top-level scanners do, testing only `c` and `e` bytes.
fn case_delta(input: &str, index: usize) -> Option<bool> {
    match input.as_bytes()[index] {
        b'c' | b'C' => pattern_end(input, index, "case").map(|_| true),
        b'e' | b'E' => pattern_end(input, index, "end").map(|_| false),
        _ => None,
    }
}

fn word_boundary(input: &str, index: usize) -> bool {
    input[index..]
        .chars()
        .next()
        .is_none_or(|character| !identifier_character(character))
}

fn dollar_quote_delimiter(input: &str, start: usize) -> Option<&str> {
    let bytes = input.as_bytes();
    if bytes.get(start) != Some(&b'$')
        || input[..start]
            .chars()
            .next_back()
            .is_some_and(identifier_character)
    {
        return None;
    }
    let mut end = start + 1;
    while bytes
        .get(end)
        .is_some_and(|byte| identifier_byte(*byte) && *byte != b'$')
    {
        end += 1;
    }
    if bytes.get(end) != Some(&b'$') || end > start + 1 && bytes[start + 1].is_ascii_digit() {
        return None;
    }
    Some(&input[start..=end])
}

#[doc(hidden)]
#[must_use]
pub fn dollar_quoted_content(input: &str) -> Option<&str> {
    let delimiter = dollar_quote_delimiter(input, 0)?;
    let start = delimiter.len();
    let end = start + input[start..].find(delimiter)?;
    (end + delimiter.len() == input.len()).then_some(&input[start..end])
}

#[doc(hidden)]
#[must_use]
pub fn dollar_quoted_end(input: &str, start: usize) -> Option<usize> {
    let delimiter = dollar_quote_delimiter(input, start)?;
    let content_start = start + delimiter.len();
    Some(
        input[content_start..]
            .find(delimiter)
            .map_or(input.len(), |offset| {
                content_start + offset + delimiter.len()
            }),
    )
}

#[doc(hidden)]
#[must_use]
pub fn escape_string_prefix(input: &str, quote: usize) -> bool {
    input[..quote]
        .strip_suffix(['e', 'E'])
        .is_some_and(|prefix| {
            prefix
                .chars()
                .next_back()
                .is_none_or(|value| !identifier_character(value))
        })
}

#[doc(hidden)]
#[must_use]
pub fn quoted_end(input: &str, start: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    let quote = *bytes.get(start)?;
    if matches!(quote, b'\'' | b'"') {
        let escapes = quote == b'\'' && escape_string_prefix(input, start);
        let mut index = start + 1;
        while index < bytes.len() {
            if escapes && bytes[index] == b'\\' {
                index = (index + 2).min(bytes.len());
            } else if bytes[index] == quote {
                if bytes.get(index + 1) == Some(&quote) {
                    index += 2;
                } else {
                    return Some(index + 1);
                }
            } else {
                index += 1;
            }
        }
        return Some(bytes.len());
    }
    dollar_quoted_end(input, start)
}

pub(super) fn comment_end(input: &str, start: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    if bytes.get(start..start + 2) == Some(b"--") {
        return Some(
            input[start..]
                .find(['\n', '\r'])
                .map_or(bytes.len(), |offset| start + offset),
        );
    }
    if bytes.get(start..start + 2) != Some(b"/*") {
        return None;
    }
    let mut depth = 1;
    let mut index = start + 2;
    while index < bytes.len() {
        match bytes.get(index..index + 2) {
            Some(b"/*") => {
                depth += 1;
                index += 2;
            }
            Some(b"*/") => {
                depth -= 1;
                index += 2;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => index += 1,
        }
    }
    Some(bytes.len())
}

pub(super) fn separator_end(input: &str, start: usize) -> usize {
    let mut index = start;
    loop {
        if let Some(end) = comment_end(input, index) {
            index = end;
        } else if let Some(character) = input
            .get(index..)
            .and_then(|tail| tail.chars().next())
            .filter(|character| character.is_whitespace())
        {
            index += character.len_utf8();
        } else {
            return index;
        }
    }
}

/// `input` without the whitespace and comments it starts with.
pub(super) fn skip_separators(input: &str) -> &str {
    &input[separator_end(input, 0)..]
}

/// `input` without the whitespace and comments around it. Finding where they
/// begin at the end takes reading all of `input`.
pub(super) fn trim_separators(input: &str) -> &str {
    let start = separator_end(input, 0);
    let mut index = start;
    let mut end = start;
    while index < input.len() {
        let skipped = separator_end(input, index);
        if skipped > index {
            index = skipped;
            continue;
        }
        index = quoted_end(input, index)
            .unwrap_or_else(|| index + input[index..].chars().next().map_or(0, char::len_utf8));
        end = index;
    }
    &input[start..end]
}

pub(super) fn matching_paren(input: &str, open_at: usize) -> Option<usize> {
    if input.as_bytes().get(open_at) != Some(&b'(') {
        return None;
    }
    let mut depth = 1usize;
    let mut index = open_at + 1;
    while index < input.len() {
        if let Some(end) = skipped_end(input, index) {
            index = end;
            continue;
        }
        match input.as_bytes()[index] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
        index = next_char(input, index);
    }
    None
}

pub(super) fn matching_bracket(input: &str, open_at: usize) -> Option<usize> {
    if input.as_bytes().get(open_at) != Some(&b'[') {
        return None;
    }
    let mut depth = 1usize;
    let mut index = open_at + 1;
    while index < input.len() {
        if let Some(end) = skipped_end(input, index) {
            index = end;
            continue;
        }
        match input.as_bytes()[index] {
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
        index = next_char(input, index);
    }
    None
}

pub(super) fn without_comments(input: &str) -> Cow<'_, str> {
    let mut output: Option<Vec<u8>> = None;
    let mut index = 0;
    while index < input.len() {
        if let Some(end) = quoted_end(input, index) {
            index = end;
        } else if let Some(end) = comment_end(input, index) {
            output.get_or_insert_with(|| input.as_bytes().to_vec())[index..end].fill(b' ');
            index = end;
        } else {
            index += input[index..].chars().next().map_or(0, char::len_utf8);
        }
    }
    output.map_or(Cow::Borrowed(input), |bytes| {
        Cow::Owned(String::from_utf8(bytes).expect("comments replaced with ASCII spaces"))
    })
}

pub(super) struct DecodedSql<'a> {
    original: &'a str,
    text: Cow<'a, str>,
    source_offsets: Option<Vec<usize>>,
}

impl std::ops::Deref for DecodedSql<'_> {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        &self.text
    }
}

impl DecodedSql<'_> {
    /// The statement with one space for each run of whitespace and comments,
    /// up to the query that a declaration ends with. Text in quotes stays as it
    /// is, and positions still refer to the original.
    pub(super) fn with_single_spaces(self) -> Self {
        let input = &*self.text;
        let source = |byte: usize| {
            let offsets = self.source_offsets.as_ref();
            offsets.map_or(byte, |offsets| offsets[byte])
        };
        let mut text = String::with_capacity(input.len());
        let mut offsets = Vec::with_capacity(input.len() + 1);
        let mut index = separator_end(input, 0);
        while index < input.len() {
            let gap = separator_end(input, index);
            if gap > index {
                text.push(' ');
                offsets.push(source(index));
                index = gap;
                continue;
            }
            let end = if query_follows(&text, &input[index..]) {
                input.len()
            } else {
                quoted_end(input, index).unwrap_or_else(|| next_char(input, index))
            };
            text.push_str(&input[index..end]);
            offsets.extend((index..end).map(source));
            index = end;
        }
        if text == input {
            return self;
        }
        offsets.push(source(input.len()));
        Self {
            original: self.original,
            text: Cow::Owned(text),
            source_offsets: Some(offsets),
        }
    }

    pub(super) fn source_position(&self, decoded_byte: usize) -> usize {
        let source_byte = self
            .source_offsets
            .as_ref()
            .and_then(|offsets| offsets.get(decoded_byte).copied())
            .unwrap_or(decoded_byte)
            .min(self.original_len());
        self.original[..source_byte].chars().count() + 1
    }

    fn original_len(&self) -> usize {
        self.source_offsets
            .as_ref()
            .and_then(|offsets| offsets.last())
            .copied()
            .unwrap_or(self.text.len())
    }
}

/// Whether `declaration` ends with `AS` and `rest` is a query, as in a view.
fn query_follows(declaration: &str, rest: &str) -> bool {
    let words = declaration.trim_end();
    let ends_with_as = words
        .len()
        .checked_sub(3)
        .and_then(|start| words.get(start..))
        .is_some_and(|word| word.eq_ignore_ascii_case(" as"));
    ends_with_as
        && ["select", "with", "values", "table"]
            .iter()
            .any(|keyword| pattern_end(rest, 0, keyword).is_some())
}

pub(super) fn decode_unicode_identifiers(input: &str) -> Result<DecodedSql<'_>, super::SqlError> {
    let mut output: Option<String> = None;
    let mut source_offsets = None;
    let mut copied = 0;
    let mut index = 0;
    while index < input.len() {
        let unicode_prefix = input[index..]
            .get(..3)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("U&\""));
        let boundary = input[..index]
            .chars()
            .next_back()
            .is_none_or(|value| !identifier_character(value));
        if unicode_prefix && boundary {
            let (identifier, consumed) = super::expr::unicode_identifier_prefix(&input[index..])?;
            let rewritten = format!("\"{}\"", identifier.replace('"', "\"\""));
            let output = output.get_or_insert_with(String::new);
            output.push_str(&input[copied..index]);
            let offsets = source_offsets.get_or_insert_with(|| (0..=copied).collect::<Vec<_>>());
            offsets.extend((copied + 1)..=index);
            output.push_str(&rewritten);
            offsets.extend(std::iter::repeat_n(index, rewritten.len() - 1));
            offsets.push(index + consumed);
            index += consumed;
            copied = index;
        } else if let Some(end) = quoted_end(input, index).or_else(|| comment_end(input, index)) {
            index = end;
        } else {
            index += input[index..].chars().next().map_or(0, char::len_utf8);
        }
    }
    if let Some(mut output) = output {
        output.push_str(&input[copied..]);
        let offsets = source_offsets.as_mut().expect("decoded output has offsets");
        offsets.extend((copied + 1)..=input.len());
        Ok(DecodedSql {
            original: input,
            text: Cow::Owned(output),
            source_offsets,
        })
    } else {
        Ok(DecodedSql {
            original: input,
            text: Cow::Borrowed(input),
            source_offsets: None,
        })
    }
}

/// A keyword may directly follow a closing delimiter, as in `(a = 1)AND(b = 2)`.
fn closing_delimiter_before(input: &str, index: usize) -> bool {
    input[..index]
        .chars()
        .next_back()
        .is_some_and(|character| matches!(character, ')' | ']' | '\'' | '"'))
}

/// A keyword may directly precede an opening delimiter, as in `ON(a = b)` or `AND'x' = y`.
fn opening_delimiter_at(input: &str, index: usize) -> bool {
    input[index..]
        .chars()
        .next()
        .is_some_and(|character| matches!(character, '(' | '[' | '\'' | '"' | '+' | '-'))
}

pub(super) fn pattern_end(input: &str, start: usize, pattern: &str) -> Option<usize> {
    let bytes = input.as_bytes();
    // A non-separator ASCII prefix must match before any keyword can match.
    // Unicode and leading-separator patterns retain the complete matcher.
    if let Some((expected, actual)) = pattern.as_bytes().first().zip(bytes.get(start)) {
        if expected.is_ascii()
            && !char::from(*expected).is_whitespace()
            && !expected.eq_ignore_ascii_case(actual)
        {
            return None;
        }
    }
    let leading_separator = pattern.starts_with(char::is_whitespace);
    // With a leading separator, an ASCII byte that is neither whitespace nor a comment opener
    // cannot start one, so the match needs a closing delimiter just before `start`.
    if leading_separator {
        if let Some(&byte) = bytes.get(start) {
            if byte.is_ascii()
                && !char::from(byte).is_whitespace()
                && !may_open_comment(byte)
                && !closing_delimiter_before(input, start)
            {
                return None;
            }
        }
    }
    let trimmed = pattern.trim();
    let mut index = start;
    if leading_separator {
        index = separator_end(input, index);
        if index == start && !closing_delimiter_before(input, start) {
            return None;
        }
    }
    // The first word compares case-insensitively from `index`; an ASCII mismatch ends it here.
    if let (Some(&expected), Some(&actual)) = (trimmed.as_bytes().first(), bytes.get(index)) {
        if expected.is_ascii() && !expected.eq_ignore_ascii_case(&actual) {
            return None;
        }
    }
    let mut words = trimmed.split_whitespace().peekable();
    while let Some(word) = words.next() {
        if word
            .as_bytes()
            .first()
            .is_some_and(|byte| identifier_byte(*byte))
            && input[..index]
                .chars()
                .next_back()
                .is_some_and(identifier_character)
        {
            return None;
        }
        let end = index.checked_add(word.len())?;
        if !bytes.get(index..end)?.eq_ignore_ascii_case(word.as_bytes()) {
            return None;
        }
        if word
            .as_bytes()
            .last()
            .is_some_and(|byte| identifier_byte(*byte))
            && !word_boundary(input, end)
        {
            return None;
        }
        index = end;
        if words.peek().is_some() {
            let next = separator_end(input, index);
            if next == index {
                return None;
            }
            index = next;
        }
    }
    if pattern.ends_with(char::is_whitespace) {
        let end = separator_end(input, index);
        if end == index && !opening_delimiter_at(input, index) {
            return None;
        }
        index = end;
    }
    Some(index)
}

pub(super) fn find_top_level_span(
    input: &str,
    start: usize,
    pattern: &str,
) -> Option<(usize, usize)> {
    scan_top_level(input, 0, start, pattern)
}

/// As [`find_top_level_span`], for a `start` that is itself outside of all
/// quotes, comments and nested syntax, as the end of an earlier match is.
/// Finding one match after the other this way reads the input only once.
pub(super) fn find_next_top_level_span(
    input: &str,
    start: usize,
    pattern: &str,
) -> Option<(usize, usize)> {
    scan_top_level(input, start, start, pattern)
}

/// Finds the first match at or after `start`, reading `input` from `index`.
fn scan_top_level(
    input: &str,
    mut index: usize,
    start: usize,
    pattern: &str,
) -> Option<(usize, usize)> {
    if let Some(&first) = pattern
        .trim_start()
        .as_bytes()
        .first()
        .filter(|byte| byte.is_ascii())
    {
        // Separators may move the match forward, but its first word cannot start before `start`.
        let suffix = input.as_bytes().get(start..)?;
        let lower = first.to_ascii_lowercase();
        let upper = first.to_ascii_uppercase();
        if !suffix.contains(&lower) && (lower == upper || !suffix.contains(&upper)) {
            return None;
        }
    }
    let mut depth = 0usize;
    let mut brackets = 0usize;
    let mut cases = 0usize;
    while index < input.len() {
        let byte = input.as_bytes()[index];
        if may_open_quote(byte) {
            if let Some(end) = quoted_end(input, index) {
                index = end;
                continue;
            }
        }
        if cases == 0 && depth == 0 && brackets == 0 && index >= start {
            if let Some(end) = pattern_end(input, index, pattern) {
                return Some((index, end));
            }
        }
        if may_open_comment(byte) {
            if let Some(end) = comment_end(input, index) {
                index = end;
                continue;
            }
        }
        match case_delta(input, index) {
            Some(true) => cases += 1,
            Some(false) => cases = cases.saturating_sub(1),
            None => {}
        }
        match byte {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b'[' => brackets += 1,
            b']' => brackets = brackets.saturating_sub(1),
            _ => {}
        }
        index = next_char(input, index);
    }
    None
}

pub(super) fn top_level_cast_positions(input: &str) -> impl Iterator<Item = usize> + '_ {
    let mut index = 0;
    let mut depth = 0usize;
    let mut brackets = 0usize;
    let mut cases = 0usize;
    std::iter::from_fn(move || {
        while index < input.len() {
            if let Some(end) = skipped_end(input, index) {
                index = end;
                continue;
            }
            if depth == 0 && brackets == 0 && cases == 0 && input[index..].starts_with("::") {
                let position = index;
                index += 2;
                return Some(position);
            }
            match case_delta(input, index) {
                Some(true) => cases += 1,
                Some(false) => cases = cases.saturating_sub(1),
                None => {}
            }
            match input.as_bytes()[index] {
                b'(' => depth += 1,
                b')' => depth = depth.saturating_sub(1),
                b'[' => brackets += 1,
                b']' => brackets = brackets.saturating_sub(1),
                _ => {}
            }
            index = next_char(input, index);
        }
        None
    })
}

pub(super) fn strip_keyword_suffix<'a>(input: &'a str, keyword: &str) -> Option<&'a str> {
    let mut cursor = 0;
    while let Some((position, end)) = find_top_level_span(input, cursor, keyword) {
        if trim_separators(&input[end..]).is_empty() {
            return Some(trim_separators(&input[..position]));
        }
        cursor = end;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{find_next_top_level_span, find_top_level_span, pattern_end};

    #[test]
    fn should_match_keyword_patterns_across_sql_separators() {
        // Arrange
        let cases = [
            ("FROM/*sep*/TABLE", 0, "from table", Some(16)),
            ("/*c*/FROM", 0, " from", Some(9)),
            ("\u{b}FROM", 0, "\u{b}from", Some(5)),
            ("\u{b}FROM", 0, "\u{a0}from", Some(5)),
            ("\u{a0}FROM", 0, "\u{a0}from", Some(6)),
            ("é FROM", 3, "from", Some(7)),
            ("éFROM", 2, "from", None),
            ("9FROM", 1, "from", None),
            ("FROM9", 0, "from", None),
            ("FROMÜ", 0, "from", None),
            ("Ü", 0, "from", None),
            ("FrOm", 0, "from", Some(4)),
            ("DROP", 0, "from", None),
            ("::", 0, "::", Some(2)),
            ("", 0, "", Some(0)),
        ];
        // Act
        let observed = cases.map(|(input, start, pattern, _)| pattern_end(input, start, pattern));
        // Assert
        assert_eq!(observed, cases.map(|(_, _, _, expected)| expected));
    }

    #[test]
    fn should_begin_top_level_search_at_the_requested_byte_offset() {
        // Arrange
        let cases = [
            ("FROM é FrOm", 0, Some((0, 4))),
            ("FROM é FrOm", 6, Some((8, 12))),
            ("FROM é x", 6, None),
            ("FROM é FrOm", 12, None),
            ("FROM é FrOm", 13, None),
            ("FROM é FrOm", usize::MAX, None),
        ];

        // Act
        let observed = cases.map(|(input, start, _)| find_top_level_span(input, start, "from"));

        // Assert
        assert_eq!(observed, cases.map(|(_, _, expected)| expected));
    }

    #[test]
    fn should_match_top_level_keywords_after_sql_separators() {
        // Arrange
        let input = "\u{a0}/* source /* detail */ done */WhErE/* middle */ EXISTS(x)";

        // Act
        let span = find_top_level_span(input, 0, "\u{a0}where exists");

        // Assert
        assert_eq!(span, Some((0, 56)));
    }

    #[test]
    fn should_skip_top_level_search_matches_inside_nested_syntax() {
        // Arrange
        let hidden =
            "(FROM) [FROM] 'FROM' \"FROM\" $q$FROM$q$ CASE WHEN x THEN FROM ELSE x END Fromage";
        let visible = format!("{hidden} fRoM");

        // Act
        let spans = [hidden, &visible].map(|input| find_top_level_span(input, 0, "from"));

        // Assert
        assert_eq!(spans, [None, Some((80, 84))]);
    }

    #[test]
    fn should_find_the_same_matches_when_a_search_resumes_at_the_previous_one() {
        // Arrange
        let inputs = [
            "",
            ",",
            "a, b,c , ,d,",
            "1, 'x, y', \"p,q\", $q$r,s$q$, E'\\',t', 2",
            "f(a, b), ARRAY[1, 2], (3, (4, 5)), 6",
            "a /* , */, /* b, */ c, -- d, e\n f, g",
            "CASE WHEN a, b THEN c END, casement, weekend, d END, e",
            "a), b], (c, d), [e, f], g",
            "'unclosed, a, b",
            "é, 'ü,', Ü,\u{a0}x",
        ];
        let matches = |input: &str, search: fn(&str, usize, &str) -> Option<(usize, usize)>| {
            let mut found = Vec::new();
            let mut start = 0;
            while let Some(span) = search(input, start, ",") {
                found.push(span);
                start = span.1;
            }
            found
        };

        // Act
        let resumed = inputs.map(|input| matches(input, find_next_top_level_span));

        // Assert
        assert_eq!(
            resumed,
            inputs.map(|input| matches(input, find_top_level_span))
        );
    }

    #[test]
    fn should_handle_non_keyword_patterns_in_top_level_searches() {
        // Arrange
        let cases = [
            ("x::int", "::", Some((1, 3))),
            ("value", "::", None),
            ("value", "", Some((0, 0))),
            ("", "", None),
            ("  (", " ", Some((0, 2))),
            ("ü Ü", "Ü", Some((3, 5))),
            ("é", "É", None),
        ];

        // Act
        let observed = cases.map(|(input, pattern, _)| find_top_level_span(input, 0, pattern));

        // Assert
        assert_eq!(observed, cases.map(|(_, _, expected)| expected));
    }
}
