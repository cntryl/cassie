//! Reads the file format of sqllogictest.

/// The name that `skipif` and `onlyif` compare.
const ENGINE: &str = "postgresql";

pub struct Record {
    /// The line of the `statement` or `query` keyword.
    pub line: usize,
    pub sql: String,
    pub expected: Expected,
}

pub enum Expected {
    Success,
    Failure,
    Rows {
        /// One letter for each column: `I`, `R` or `T`.
        types: Vec<char>,
        sort: Sort,
        values: Vec<String>,
    },
}

pub enum Sort {
    Written,
    Rows,
    Values,
}

/// The records of `script` that apply to this engine, up to a `halt`.
pub fn parse(script: &str) -> Vec<Record> {
    let mut lines = (1..).zip(script.lines().map(str::trim_end));
    let mut records = Vec::new();
    let mut applies = true;
    while let Some((line, text)) = lines.next() {
        let words = text
            .split('#')
            .next()
            .unwrap_or_default()
            .split_whitespace()
            .collect::<Vec<_>>();
        match words.as_slice() {
            [] | ["hash-threshold", _] => {}
            ["onlyif", engine] => applies &= *engine == ENGINE,
            ["skipif", engine] => applies &= *engine != ENGINE,
            ["halt"] => {
                if std::mem::replace(&mut applies, true) {
                    break;
                }
            }
            ["statement" | "query", ..] => {
                let block = lines
                    .by_ref()
                    .map(|(_, text)| text)
                    .take_while(|text| !text.is_empty())
                    .collect::<Vec<_>>();
                let end = block.iter().position(|text| *text == "----");
                let sql = block[..end.unwrap_or(block.len())].join("\n");
                let values = end.map_or(&[][..], |end| &block[end + 1..]);
                let expected = expectation(&words, values)
                    .unwrap_or_else(|| panic!("line {line}: unknown record '{text}'"));
                if std::mem::replace(&mut applies, true) {
                    records.push(Record {
                        line,
                        sql,
                        expected,
                    });
                }
            }
            _ => panic!("line {line}: unknown record '{text}'"),
        }
    }
    records
}

fn expectation(words: &[&str], values: &[&str]) -> Option<Expected> {
    match words {
        ["statement", "ok"] => Some(Expected::Success),
        ["statement", "error"] => Some(Expected::Failure),
        ["query", types, rest @ ..] => Some(Expected::Rows {
            types: types.chars().collect(),
            sort: match rest.first() {
                None | Some(&"nosort") => Sort::Written,
                Some(&"rowsort") => Sort::Rows,
                Some(&"valuesort") => Sort::Values,
                Some(_) => return None,
            },
            values: values.iter().map(ToString::to_string).collect(),
        }),
        _ => None,
    }
}
