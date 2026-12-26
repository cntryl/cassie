//! PostgreSQL 18 parser, relation, collation, and wire contracts tracked by #796 and #800.

use std::time::Duration;

use crate::support_parameter_occurrence_wire::{run_script, Step};
use crate::support_pgwire as wire;
use tokio::io::AsyncWriteExt;

#[path = "grammar/row_ordering_null_stopping.rs"]
mod row_ordering_null_stopping;
#[path = "patterns/unicode_identifier/resources.rs"]
mod unicode_identifier_residuals;
#[path = "grammar/unsupported_type_lookup.rs"]
mod unsupported_type_lookup;
#[path = "grammar/values_typed_source_descriptors.rs"]
mod values_typed_source_descriptors;

#[path = "grammar/parameters.rs"]
mod grammar_parameters;

#[path = "grammar/returning_arithmetic.rs"]
mod returning_arithmetic;

#[path = "grammar/semantics.rs"]
mod grammar_semantics;

#[path = "grammar/resources.rs"]
mod grammar_resources;

#[path = "grammar/errors.rs"]
mod grammar_errors;

#[path = "grammar/metadata.rs"]
mod grammar_metadata;

#[path = "aggregates/grouping/semantics.rs"]
mod grouping_semantics;

#[path = "grammar/cancellation.rs"]
mod cancellation;
