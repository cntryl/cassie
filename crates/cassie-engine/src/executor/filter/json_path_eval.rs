//! SQL/JSON path evaluation shared by operators, functions and `JSON_TABLE`.
//!
//! Keep grammar validation and item methods in sql-json-path. Its lax member
//! accessor discards earlier matches on a missing key, its descendant accessor
//! skips array children, and its LAST evaluator assumes an actual array. For
//! those accessors, visit one input item at a time and keep the original order.

use super::QueryError;
use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};
use cassie_runtime::memory::retained::{add, serialized_json_bytes};
use cassie_runtime::CassieError;
use chrono::FixedOffset;
use serde_json::Value as Json;
use sql_json_path::{EvalError, JsonPath, ParseError};

pub(in crate::executor) enum Error {
    Evaluation(EvalError),
    Query(QueryError),
}

/// The PostgreSQL SQLSTATE of a jsonpath evaluation error.
pub(in crate::executor) fn eval_state(error: &EvalError) -> &'static str {
    use EvalError as E;
    match error {
        E::NoKey(_) | E::MemberAccess => "2203A",
        E::WildcardMemberAccess => "2203C",
        E::ArrayIndexOutOfBounds | E::ArrayIndexOutOfRange | E::ArrayIndexNotNumeric => "22033",
        E::NoVariable(_) => "42704",
        E::DivisionByZero => "22012",
        E::UnaryOperandNotNumeric(_) => "2203B",
        E::LeftOperandNotNumeric(_) | E::RightOperandNotNumeric(_) | E::ExpectSingleBoolean => {
            "22038"
        }
        E::MethodNotNumeric(_) => "22036",
        // ArrayAccess, WildcardArrayAccess and any later variant.
        _ => "22039",
    }
}

impl From<EvalError> for Error {
    fn from(error: EvalError) -> Self {
        Self::Evaluation(error)
    }
}

impl From<CassieError> for Error {
    fn from(error: CassieError) -> Self {
        Self::Query(error.into())
    }
}

impl From<QueryError> for Error {
    fn from(error: QueryError) -> Self {
        Self::Query(error)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::executor) enum Selection {
    All,
    First,
    Exists,
    SilentExists,
}

pub(in crate::executor) struct Path {
    native: JsonPath,
    plan: Option<Plan>,
}

enum Plan {
    Chain(Vec<Step>),
    Compare(Predicate),
    Exists(Vec<Step>),
    Unary(Vec<Step>, JsonPath),
}

struct Predicate {
    left: Vec<Step>,
    right: Vec<Step>,
    operator: JsonPath,
}

enum Step {
    Member(String, bool),
    Elements,
    Subscript { array: JsonPath, scalar: JsonPath },
    Descendants(Levels),
    Filter(Box<Predicate>),
    Native(JsonPath),
}

impl Path {
    pub(in crate::executor) fn new(text: &str) -> Result<Self, ParseError> {
        let native = JsonPath::new(text)?;
        let text = text.trim();
        let (strict, body) = match text.split_once(char::is_whitespace) {
            Some((mode, rest)) if mode.eq_ignore_ascii_case("strict") => (true, rest.trim()),
            Some((mode, rest)) if mode.eq_ignore_ascii_case("lax") => (false, rest.trim()),
            _ => (false, text),
        };
        Ok(Self {
            native,
            plan: plan(body, strict),
        })
    }

    pub(in crate::executor) fn query(
        &self,
        document: &Json,
        vars: &Json,
        timezone: Option<FixedOffset>,
        selection: Selection,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<Vec<Json>, Error> {
        let context = Context {
            vars,
            timezone,
            controls,
        };
        match &self.plan {
            Some(Plan::Chain(steps)) => context.collect(document, steps, selection),
            Some(Plan::Compare(predicate)) => context.compare(document, predicate),
            Some(Plan::Exists(steps)) => {
                let values = context.collect(document, steps, Selection::Exists)?;
                Ok(vec![Json::Bool(!values.is_empty())])
            }
            Some(Plan::Unary(steps, _)) if selection == Selection::SilentExists => {
                let values = context.collect(document, steps, Selection::All)?;
                let found = values.iter().any(|value| {
                    value.is_number()
                        || value
                            .as_array()
                            .is_some_and(|array| array.iter().any(Json::is_number))
                });
                Ok(if found { vec![Json::Null] } else { Vec::new() })
            }
            Some(Plan::Unary(steps, unary)) => {
                let values = context.operand(document, steps)?;
                native(unary, &values, vars, timezone, selection)
            }
            None => native(&self.native, document, vars, timezone, selection),
        }
    }
}

fn native(
    path: &JsonPath,
    document: &Json,
    vars: &Json,
    timezone: Option<FixedOffset>,
    selection: Selection,
) -> Result<Vec<Json>, Error> {
    use sql_json_path::json::Cow;
    let items = if let Some(timezone) = timezone {
        path.query_with_vars_tz(document, vars, timezone)?
    } else if selection == Selection::All {
        path.query_with_vars(document, vars)?
    } else {
        path.query_first_with_vars(document, vars)?
            .into_iter()
            .collect()
    };
    Ok(items.into_iter().map(Cow::into_owned).collect())
}

fn plan(body: &str, strict: bool) -> Option<Plan> {
    if !strict {
        if let Some(operand) = body.strip_prefix(['-', '+']) {
            let unary = JsonPath::new(&format!("{}$[*]", &body[..1])).ok()?;
            return Some(Plan::Unary(chain(operand.trim(), false)?.0, unary));
        }
        if let Some(predicate) = predicate(body) {
            return Some(Plan::Compare(predicate));
        }
        if let Some(inner) = body
            .strip_prefix("exists")
            .and_then(|text| text.trim().strip_prefix('('))
            .and_then(|text| text.strip_suffix(')'))
        {
            return Some(Plan::Exists(chain(inner.trim(), false)?.0));
        }
    }
    let (steps, needed) = chain(body, strict)?;
    needed.then_some(Plan::Chain(steps))
}

fn predicate(text: &str) -> Option<Predicate> {
    let (left, op, right) = comparison(text)?;
    Some(Predicate {
        left: operand(left)?,
        right: operand(right)?,
        operator: JsonPath::new(&format!("$[*] {op} $right[*]")).ok()?,
    })
}

fn operand(text: &str) -> Option<Vec<Step>> {
    if text.starts_with('$') {
        return chain(text, false).map(|(steps, _)| steps);
    }
    if let Some(suffix) = text.strip_prefix('@') {
        return chain(&format!("${suffix}"), false).map(|(steps, _)| steps);
    }
    // Leave datetime and other typed expressions to the native predicate.
    serde_json::from_str::<Json>(text).ok()?;
    Some(vec![Step::Native(JsonPath::new(text).ok()?)])
}

/// Find a top-level comparison without interpreting quoted keys or a filter's
/// own predicate as part of the surrounding expression.
fn comparison(text: &str) -> Option<(&str, &str, &str)> {
    let mut depth = 0usize;
    let mut chars = text.char_indices();
    while let Some((offset, ch)) = chars.next() {
        match ch {
            '"' => {
                skip_string(&mut chars)?;
            }
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.checked_sub(1)?,
            '=' | '!' | '<' | '>' if depth == 0 => {
                let op = ["==", "!=", "<>", "<=", ">=", "<", ">"]
                    .into_iter()
                    .find(|op| text[offset..].starts_with(*op))?;
                return Some((text[..offset].trim(), op, text[offset + op.len()..].trim()));
            }
            _ => {}
        }
    }
    None
}

fn skip_string(chars: &mut std::str::CharIndices<'_>) -> Option<usize> {
    while let Some((position, ch)) = chars.next() {
        match ch {
            '\\' => {
                chars.next()?;
            }
            '"' => return Some(position + 1),
            _ => {}
        }
    }
    None
}

fn chain(text: &str, strict: bool) -> Option<(Vec<Step>, bool)> {
    let mut rest = text.strip_prefix('$')?.trim_start();
    let mut steps = Vec::new();
    let mut needed = false;
    while !rest.is_empty() {
        if let Some(tail) = rest.strip_prefix('.') {
            let tail = tail.trim_start();
            if let Some(levels) = tail.strip_prefix("**") {
                let (range, suffix) = Levels::parse(levels.trim_start())?;
                steps.push(Step::Descendants(range));
                needed = true;
                rest = suffix;
            } else {
                let (key, suffix) = member(tail)?;
                if suffix.trim_start().starts_with('(') {
                    steps.push(Step::Native(accessor(rest, strict)?));
                    break;
                }
                steps.push(Step::Member(key, strict));
                needed |= !strict;
                rest = suffix;
            }
        } else if let Some(tail) = rest.strip_prefix('[') {
            let (index, suffix) = tail.split_once(']')?;
            if index.contains(['[', '"', '$', '@']) {
                return None;
            }
            if index.trim() == "*" && !strict {
                steps.push(Step::Elements);
            } else {
                let array = accessor(&rest[..rest.len() - suffix.len()], strict)?;
                let index = index.to_ascii_lowercase();
                needed |= index.contains("last");
                let scalar = accessor(&format!("[{}]", index.replace("last", "0")), strict)?;
                steps.push(Step::Subscript { array, scalar });
            }
            rest = suffix;
        } else {
            let filter = rest.strip_prefix('?')?;
            // A suffix using the root must retain the original document.
            if rest.contains('$') {
                return None;
            }
            let condition = filter
                .trim()
                .strip_prefix('(')
                .and_then(|text| text.strip_suffix(')'));
            if let Some(filter) = condition.filter(|_| !strict).and_then(predicate) {
                steps.push(Step::Filter(Box::new(filter)));
                needed = true;
            } else {
                steps.push(Step::Native(accessor(rest, strict)?));
            }
            break;
        }
        rest = rest.trim_start();
    }
    Some((steps, needed))
}

fn member(text: &str) -> Option<(String, &str)> {
    if text.starts_with('"') {
        let mut chars = text.char_indices();
        chars.next()?;
        let end = skip_string(&mut chars)?;
        return Some((serde_json::from_str(&text[..end]).ok()?, &text[end..]));
    }
    let end = text
        .find(|ch: char| !(ch.is_alphanumeric() || ch == '_' || !ch.is_ascii()))
        .unwrap_or(text.len());
    (end != 0).then(|| (text[..end].to_owned(), &text[end..]))
}

fn accessor(suffix: &str, strict: bool) -> Option<JsonPath> {
    let mode = if strict { "strict " } else { "" };
    JsonPath::new(&format!("{mode}${suffix}")).ok()
}

struct Context<'a> {
    vars: &'a Json,
    timezone: Option<FixedOffset>,
    controls: Option<&'a QueryExecutionControls>,
}

struct Output {
    values: Vec<Json>,
    selection: Selection,
    memory: Option<QueryMemoryReservation>,
}

impl Context<'_> {
    fn compare(&self, document: &Json, predicate: &Predicate) -> Result<Vec<Json>, Error> {
        let left = self.operand(document, &predicate.left)?;
        let right = self.operand(document, &predicate.right)?;
        let vars = Json::Object(serde_json::Map::from_iter([("right".into(), right)]));
        native(
            &predicate.operator,
            &left,
            &vars,
            self.timezone,
            Selection::All,
        )
    }

    fn operand(&self, document: &Json, steps: &[Step]) -> Result<Json, Error> {
        let mut items = Vec::new();
        for value in self.collect(document, steps, Selection::All)? {
            match value {
                Json::Array(array) => items.extend(array),
                value => items.push(value),
            }
        }
        Ok(Json::Array(items))
    }

    fn collect(
        &self,
        document: &Json,
        steps: &[Step],
        selection: Selection,
    ) -> Result<Vec<Json>, Error> {
        let mut output = Output {
            values: Vec::new(),
            selection,
            memory: self
                .controls
                .map(|controls| controls.reserve_query_memory(0))
                .transpose()?,
        };
        self.visit(document, steps, &mut output)?;
        Ok(output.values)
    }

    fn visit(&self, value: &Json, steps: &[Step], output: &mut Output) -> Result<(), Error> {
        if let Some(controls) = self.controls {
            controls.check_interruption()?;
        }
        if output.done() {
            return Ok(());
        }
        let Some((step, tail)) = steps.split_first() else {
            return output.push(value);
        };
        match step {
            Step::Member(key, true) => {
                let object = value.as_object().ok_or(EvalError::MemberAccess)?;
                let member = object
                    .get(key)
                    .ok_or_else(|| EvalError::NoKey(key.as_str().into()))?;
                self.visit(member, tail, output)?;
            }
            Step::Member(key, false) => {
                for item in value
                    .as_array()
                    .map_or_else(|| std::slice::from_ref(value), Vec::as_slice)
                {
                    if let Some(member) = item.get(key) {
                        self.visit(member, tail, output)?;
                    }
                }
            }
            Step::Elements => {
                for item in value
                    .as_array()
                    .map_or_else(|| std::slice::from_ref(value), Vec::as_slice)
                {
                    self.visit(item, tail, output)?;
                }
            }
            Step::Descendants(levels) => self.descend(value, levels, 0, tail, output)?,
            Step::Filter(predicate) => {
                for item in value
                    .as_array()
                    .map_or_else(|| std::slice::from_ref(value), Vec::as_slice)
                {
                    if self
                        .compare(item, predicate)?
                        .first()
                        .and_then(Json::as_bool)
                        == Some(true)
                    {
                        self.visit(item, tail, output)?;
                    }
                }
            }
            Step::Subscript { array, scalar } => {
                let path = if value.is_array() { array } else { scalar };
                self.apply(path, value, tail, output)?;
            }
            Step::Native(path) => self.apply(path, value, tail, output)?,
        }
        Ok(())
    }

    fn apply(
        &self,
        path: &JsonPath,
        value: &Json,
        tail: &[Step],
        output: &mut Output,
    ) -> Result<(), Error> {
        for item in native(path, value, self.vars, self.timezone, Selection::All)? {
            self.visit(&item, tail, output)?;
        }
        Ok(())
    }

    fn descend(
        &self,
        value: &Json,
        levels: &Levels,
        depth: usize,
        tail: &[Step],
        output: &mut Output,
    ) -> Result<(), Error> {
        if let Some(controls) = self.controls {
            controls.check_interruption()?;
        }
        if output.done() {
            return Ok(());
        }
        let leaf = match value {
            Json::Array(array) => array.is_empty(),
            Json::Object(object) => object.is_empty(),
            _ => true,
        };
        if levels.contains(depth, leaf) {
            self.visit(value, tail, output)?;
        }
        match value {
            Json::Array(array) => {
                for child in array {
                    self.descend(child, levels, depth + 1, tail, output)?;
                }
            }
            Json::Object(object) => {
                let mut fields = object.iter().collect::<Vec<_>>();
                fields.sort_unstable_by(|(left, _), (right, _)| {
                    left.len().cmp(&right.len()).then_with(|| left.cmp(right))
                });
                for (_, child) in fields {
                    self.descend(child, levels, depth + 1, tail, output)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

impl Output {
    fn done(&self) -> bool {
        self.selection != Selection::All && !self.values.is_empty()
    }

    fn push(&mut self, value: &Json) -> Result<(), Error> {
        if matches!(self.selection, Selection::Exists | Selection::SilentExists) {
            self.values.push(Json::Null);
        } else {
            if let Some(memory) = &mut self.memory {
                memory.try_grow(add(
                    std::mem::size_of::<Json>(),
                    serialized_json_bytes(value)?,
                )?)?;
            }
            self.values.push(value.clone());
        }
        Ok(())
    }
}

struct Levels {
    start: Option<usize>,
    end: Option<usize>,
}

impl Levels {
    fn parse(text: &str) -> Option<(Self, &str)> {
        let Some(text) = text.strip_prefix('{') else {
            return Some((
                Self {
                    start: Some(0),
                    end: None,
                },
                text,
            ));
        };
        let (levels, suffix) = text.split_once('}')?;
        let levels = levels.to_ascii_lowercase();
        let (start, end) = levels.split_once("to").unwrap_or((&levels, &levels));
        let bound = |text: &str| {
            let text = text.trim();
            if text == "last" {
                Some(None)
            } else {
                text.parse().ok().map(Some)
            }
        };
        Some((
            Self {
                start: bound(start)?,
                end: bound(end)?,
            },
            suffix,
        ))
    }

    fn contains(&self, depth: usize, leaf: bool) -> bool {
        self.start.map_or(leaf, |start| start <= depth) && self.end.is_none_or(|end| depth <= end)
    }
}
