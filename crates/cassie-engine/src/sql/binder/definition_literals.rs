//! Freeze literal input at definition time for SQL that is stored and reparsed.
//!
//! `PostgreSQL` stores the value that a constant such as `'2026-01-05 10:00'` has
//! for a `timestamptz` in the session that defines a view or a prepared statement.
//! The binder decides which literals are such constants, but its result does not
//! say where they are written. So the statement is bound with other blanks at the
//! end of each literal. No date or time reads them, and they lead from a constant
//! back to its place in the text. Parameters, clock functions, comments and strings
//! of another type stay as written.

use super::{BindingContext, Catalog, DataType, HashMap};
use crate::types::extended::temporal::TemporalSession;
use crate::types::extended::ExtendedType;
use crate::types::stored_text::{
    follows_session, is_value_in_some_session, stored_text_in, stored_text_in_every_session,
    stored_time_type,
};
use cassie_ddl::sql_text_tokens::{tokenize, Kind, Token};
use serde_json::Value as Json;

/// A plain string of a statement that sessions can read differently.
struct Literal<'a> {
    token: Token,
    text: &'a str,
}

/// The types that the binder casts each string to, `None` where it is text.
type StringTypes = HashMap<String, Vec<Option<DataType>>>;

/// `sql` with the value that each date, time and interval constant has in the
/// session of `context`.
pub(crate) fn definition_sql(sql: &str, catalog: &Catalog, context: &BindingContext) -> String {
    let mut output = sql.to_owned();
    let Some(session) = context.temporal.as_deref() else {
        return output;
    };
    let literals = session_literals(sql);
    if literals.is_empty() {
        return output;
    }
    let types = types_by_place(sql, &literals, catalog, context)
        .unwrap_or_else(|| types_by_text(sql, &literals, catalog, context));
    for (literal, data_type) in literals.iter().zip(types).rev() {
        let value = data_type.and_then(|data_type| value_in(literal.text, &data_type, session));
        if let Some(value) = value {
            let place = literal.token.start..literal.token.end;
            output.replace_range(place, &format!("'{value}'"));
        }
    }
    output
}

fn session_literals(sql: &str) -> Vec<Literal<'_>> {
    tokenize(sql)
        .into_iter()
        .filter(|token| token.kind == Kind::Literal)
        .filter_map(|token| {
            let text = token.text(sql).strip_prefix('\'')?.strip_suffix('\'')?;
            (!text.contains('\'') && depends_on_session(text)).then_some(Literal { token, text })
        })
        .collect()
}

/// Whether a session decides what `text` means for some type. What a `date` or a
/// `timestamp` reads that way, a `timestamptz` does too, and a `timetz` stands for
/// a `time`.
fn depends_on_session(text: &str) -> bool {
    [
        ExtendedType::TimestampTz { precision: None },
        ExtendedType::TimeTz { precision: None },
        ExtendedType::Interval { typmod: -1 },
    ]
    .map(DataType::Extended)
    .iter()
    .any(|data_type| {
        is_value_in_some_session(text, data_type)
            && stored_text_in_every_session(text, data_type).is_none()
    })
}

/// The type of each literal in its own place. `None` when the marked statement
/// cannot be bound: a blank makes another label of an enum, and another
/// expression than the one in `GROUP BY`.
fn types_by_place(
    sql: &str,
    literals: &[Literal<'_>],
    catalog: &Catalog,
    context: &BindingContext,
) -> Option<Vec<Option<DataType>>> {
    let width = format!("{:b}", literals.len()).len();
    let mut marked_sql = sql.to_owned();
    let mut marked_texts = Vec::with_capacity(literals.len());
    for (index, literal) in literals.iter().enumerate().rev() {
        // As many blanks for each literal, so that no two marked texts are equal.
        let mark = format!("{index:0width$b}")
            .replace('0', " ")
            .replace('1', "\t");
        marked_sql.insert_str(literal.token.end - 1, &mark);
        marked_texts.push(format!("{}{mark}", literal.text));
    }
    marked_texts.reverse();
    let types = string_types(&marked_sql, catalog, context)?;
    Some(
        marked_texts
            .iter()
            .map(|text| types.get(text).and_then(|types| only_type(types)))
            .collect(),
    )
}

/// The types in the statement as it is written, of the texts for which every
/// place has the same one.
fn types_by_text(
    sql: &str,
    literals: &[Literal<'_>],
    catalog: &Catalog,
    context: &BindingContext,
) -> Vec<Option<DataType>> {
    let types = string_types(sql, catalog, context).unwrap_or_default();
    literals
        .iter()
        .map(|literal| {
            let places = literals
                .iter()
                .filter(|other| other.text == literal.text)
                .count();
            types
                .get(literal.text)
                .filter(|types| types.len() == places)
                .and_then(|types| only_type(types))
        })
        .collect()
}

fn only_type(types: &[Option<DataType>]) -> Option<DataType> {
    let first = types.first()?;
    types
        .iter()
        .all(|data_type| data_type == first)
        .then(|| first.clone())
        .flatten()
}

fn string_types(sql: &str, catalog: &Catalog, context: &BindingContext) -> Option<StringTypes> {
    let parsed = crate::sql::parse_statement_in_catalog(catalog, context, sql).ok()?;
    let bound = super::bind_with_context(parsed, catalog, context).ok()?;
    let mut types = StringTypes::new();
    collect_types(
        &serde_json::to_value(&bound.statement.statement).ok()?,
        &mut types,
    );
    Some(types)
}

/// Reads the serialized statement, in which every clause and nested query is
/// reached alike.
fn collect_types(node: &Json, types: &mut StringTypes) {
    match node {
        Json::Array(nodes) => {
            for node in nodes {
                collect_types(node, types);
            }
        }
        Json::Object(fields) => {
            let cast = fields.get("Cast");
            let input = cast.and_then(|cast| cast.get("expr")?.get("StringLiteral")?.as_str());
            if let (Some(cast), Some(text)) = (cast, input) {
                let data_type = cast
                    .get("data_type")
                    .and_then(|data_type| serde_json::from_value(data_type.clone()).ok());
                types.entry(text.to_owned()).or_default().push(data_type);
            } else if let Some(text) = fields.get("StringLiteral").and_then(Json::as_str) {
                types.entry(text.to_owned()).or_default().push(None);
            } else {
                for node in fields.values() {
                    collect_types(node, types);
                }
            }
        }
        _ => {}
    }
}

/// The text that every session reads as what `session` reads in `text`. `None`
/// when `text` is such a text already, or not a date, a time or an interval.
fn value_in(text: &str, data_type: &DataType, session: &TemporalSession) -> Option<String> {
    if !follows_session(data_type) || stored_text_in_every_session(text, data_type).is_some() {
        return None;
    }
    let data_type =
        stored_time_type(data_type).map_or_else(|| data_type.clone(), DataType::Extended);
    stored_text_in(text, &data_type, session)
}
