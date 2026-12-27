//! The rows of the function `pg_get_keywords()`, from PostgreSQL 19.
use cassie_core::types::{DataType, Value};

use super::VirtualRow;

pub const RELATION: &str = "pg_catalog.pg_get_keywords";

#[must_use]
pub fn schema() -> Vec<(String, DataType)> {
    vec![
        ("word".to_owned(), DataType::Text),
        ("catcode".to_owned(), DataType::Char { length: Some(1) }),
        ("barelabel".to_owned(), DataType::Boolean),
        ("catdesc".to_owned(), DataType::Text),
        ("baredesc".to_owned(), DataType::Text),
    ]
}

#[must_use]
pub fn rows() -> Vec<VirtualRow> {
    include_str!("keywords.tsv")
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let (word, category, bare) = (fields.next()?, fields.next()?, fields.next()?);
            let is_bare = bare == "true";
            let description = match category {
                "U" => "unreserved",
                "C" => "unreserved (cannot be function or type name)",
                "T" => "reserved (can be function or type name)",
                _ => "reserved",
            };
            let label = if is_bare {
                "can be bare label"
            } else {
                "requires AS"
            };
            Some(vec![
                ("word".into(), Value::String(word.to_owned())),
                ("catcode".into(), Value::String(category.to_owned())),
                ("barelabel".into(), Value::Bool(is_bare)),
                ("catdesc".into(), Value::String(description.to_owned())),
                ("baredesc".into(), Value::String(label.to_owned())),
            ])
        })
        .collect()
}
