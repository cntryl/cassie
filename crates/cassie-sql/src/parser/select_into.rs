//! `SELECT ... INTO table`, which is another spelling of `CREATE TABLE AS`.
use super::clauses::find_top_level_keyword;

/// The `CREATE TABLE ... AS` statement for a query with `INTO`.
pub(super) fn as_create_table(sql: &str) -> Option<String> {
    let has_word = sql
        .as_bytes()
        .windows(4)
        .any(|word| word.eq_ignore_ascii_case(b"into"));
    if !has_word {
        return None;
    }
    let first = super::lexical::skip_separators(sql);
    let is_query = ["select", "with"]
        .iter()
        .any(|keyword| super::lexical::pattern_end(first, 0, keyword).is_some());
    if !is_query {
        return None;
    }
    let into = find_top_level_keyword(first, 0, "into")?;
    // In `WITH ... INSERT INTO t SELECT` the word belongs to the insert.
    find_top_level_keyword(first, 0, "select").filter(|select| *select < into)?;
    let after = super::lexical::skip_separators(&first[into + 4..]);
    let (options, after) = table_options(after);
    if super::lexical::pattern_end(after, 0, "from").is_some() {
        return None;
    }
    let (_, rest) = super::identifiers::parse_relation_path_prefix(after).ok()?;
    let name = after[..after.len() - rest.len()].trim();
    if name.is_empty() {
        return None;
    }
    Some(format!(
        "CREATE {options}TABLE {name} AS {} {rest}",
        first[..into].trim_end()
    ))
}

/// The words before the name: `[TEMP | TEMPORARY | UNLOGGED] [TABLE]`.
fn table_options(raw: &str) -> (String, &str) {
    let mut options = String::new();
    let mut rest = raw;
    for word in ["temporary", "temp", "unlogged", "table"] {
        if let Some(end) = super::lexical::pattern_end(rest, 0, word) {
            if word != "table" {
                options.push_str(word);
                options.push(' ');
            }
            rest = super::lexical::skip_separators(&rest[end..]);
        }
    }
    (options, rest)
}

#[cfg(test)]
mod tests {
    use super::as_create_table;

    /// Refs #2160.
    #[test]
    fn should_read_select_into_as_create_table_as() {
        // Arrange
        let statements = [
            "SELECT a INTO t FROM s",
            "WITH q AS (SELECT 1) SELECT * INTO TABLE \"t t\" FROM q",
            "SELECT 1 INTO TEMP t",
            "WITH q AS (SELECT 1) INSERT INTO t SELECT * FROM q",
            "SELECT 'x into y' FROM s",
            "SELECT 1 INTO FROM s",
        ];

        // Act
        let created = statements.map(as_create_table);

        // Assert
        let expected = [
            Some("CREATE TABLE t AS SELECT a FROM s"),
            Some("CREATE TABLE \"t t\" AS WITH q AS (SELECT 1) SELECT * FROM q"),
            Some("CREATE temp TABLE t AS SELECT 1 "),
            None,
            None,
            None,
        ];
        assert_eq!(created.each_ref().map(Option::as_deref), expected);
    }
}
