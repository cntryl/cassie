//! PostgreSQL 18 grammar and expression contracts tracked by #796.

use cassie::types::Value;

use crate::support_sql_fixture::sql_fixture;

#[path = "grammar/default_unicode_identifier.rs"]
mod default_unicode_identifier;
#[path = "grammar/operators/integer_bitwise_operator_precedence.rs"]
mod integer_bitwise_operator_precedence;

type ValuePredicate = fn(&Value) -> bool;

#[path = "grammar/ddl/parameters.rs"]
mod ddl_parameters;

#[path = "grammar/parameters.rs"]
mod grammar_parameters;

#[path = "grammar/metadata.rs"]
mod grammar_metadata;

#[path = "grammar/semantics.rs"]
mod grammar_semantics;

#[path = "grammar/parameters/parameters.rs"]
mod parameters_parameters;

#[path = "grammar/functions/string/semantics.rs"]
mod string_semantics;

#[path = "grammar/predicates/semantics.rs"]
mod predicates_semantics;

#[path = "grammar/operators/semantics.rs"]
mod operators_semantics;

#[path = "grammar/patterns/semantics.rs"]
mod patterns_semantics;

#[path = "grammar/resources.rs"]
mod grammar_resources;

#[path = "grammar/predicates/nulls.rs"]
mod predicates_nulls;

#[path = "grammar/relations/semantics.rs"]
mod relations_semantics;

#[path = "grammar/types/numeric/semantics.rs"]
mod numeric_semantics;

#[path = "grammar/operators/binary.rs"]
mod operators_binary;

#[path = "grammar/functions/math/semantics.rs"]
mod math_semantics;

#[path = "grammar/errors.rs"]
mod grammar_errors;
