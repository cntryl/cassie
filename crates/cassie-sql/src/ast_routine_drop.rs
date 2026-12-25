//! `DROP FUNCTION` and `DROP PROCEDURE`, which name each routine with or without
//! its argument types.

use cassie_core::catalog::scope::local_name;
use cassie_core::types::DataType;
use serde::{Deserialize, Serialize};

use crate::routine_declarations::FunctionArgMeta;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DropFunctionStatement {
    /// The functions named, in order; never empty.
    pub routines: Vec<RoutineSignature>,
    pub if_exists: bool,
    #[serde(default)]
    pub cascade: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DropProcedureStatement {
    /// The procedures named, in order; never empty.
    pub routines: Vec<RoutineSignature>,
    pub if_exists: bool,
}

/// One routine of a drop list.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutineSignature {
    pub name: String,
    /// The written argument types; `None` when no list follows the name.
    pub args: Option<Vec<DataType>>,
    /// Under `IF EXISTS`, the error for a written type that does not exist:
    /// no routine takes it, and the NOTICE repeats it.
    #[serde(default)]
    pub unknown_type: Option<String>,
}

impl RoutineSignature {
    /// Whether the routine declaring `declared` is the one named. PostgreSQL
    /// matches by argument type, never by length or precision.
    #[must_use]
    pub fn fits(&self, declared: &[FunctionArgMeta]) -> bool {
        self.unknown_type.is_none()
            && self.args.as_ref().is_none_or(|written| {
                written.len() == declared.len()
                    && written
                        .iter()
                        .zip(declared)
                        .all(|(written, declared)| same_type(written, &declared.data_type))
            })
    }

    /// PostgreSQL's words when no `noun` (`function` or `procedure`) fits.
    #[must_use]
    pub fn missing_message(&self, noun: &str) -> String {
        if let Some(message) = &self.unknown_type {
            return message.clone();
        }
        let name = local_name(&self.name);
        match &self.args {
            Some(args) => format!("{noun} {name}({}) does not exist", type_labels(args)),
            None => format!("could not find a {noun} named \"{name}\""),
        }
    }

    /// The NOTICE text when `IF EXISTS` skips a `noun` that does not fit.
    #[must_use]
    pub fn skip_message(&self, noun: &str) -> String {
        if let Some(message) = &self.unknown_type {
            return format!("{message}, skipping");
        }
        let name = local_name(&self.name);
        let args = self.args.as_deref().map_or_else(String::new, type_labels);
        format!("{noun} {name}({args}) does not exist, skipping")
    }
}

fn same_type(left: &DataType, right: &DataType) -> bool {
    match (left, right) {
        (DataType::Array(left), DataType::Array(right)) => same_type(left, right),
        (DataType::Vector(_), DataType::Vector(_)) => true,
        (DataType::Domain(left), DataType::Domain(right)) => left.oid == right.oid,
        (DataType::Array(_) | DataType::Vector(_) | DataType::Domain(_), _)
        | (_, DataType::Array(_) | DataType::Vector(_) | DataType::Domain(_)) => false,
        _ => left.type_oid() == right.type_oid(),
    }
}

fn type_labels(types: &[DataType]) -> String {
    types.iter().map(type_label).collect::<Vec<_>>().join(", ")
}

/// `format_type`'s spelling, without a length or precision.
fn type_label(data_type: &DataType) -> String {
    match data_type {
        DataType::Int => "integer".to_owned(),
        DataType::Float => "double precision".to_owned(),
        DataType::Char { .. } => "character".to_owned(),
        DataType::Varchar { .. } => "character varying".to_owned(),
        DataType::Time => "time without time zone".to_owned(),
        DataType::Timestamp => "timestamp without time zone".to_owned(),
        DataType::Array(element) => format!("{}[]", type_label(element)),
        other => other.type_name(),
    }
}
