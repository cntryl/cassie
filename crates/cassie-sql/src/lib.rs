//! Cassie's SQL syntax model and parser.

pub mod ast;
pub mod attachment;
pub use cassie_core::{catalog, types};
pub mod catalog_declarations;
pub mod column_identifier;
pub mod composite_unique;
pub mod default_expression;
pub mod definition_guard;
pub mod identifier_text;
mod index_definition_version;
pub mod index_options;
pub mod index_sql_spelling;
pub mod maintenance_declarations;
pub mod output_label;
mod parameter_count;
pub mod parser;
pub mod projection_slot;
pub mod rollup_declarations;
pub mod routine_declarations;
pub mod sequence_default;
pub mod syntax_names;
pub mod type_publication;
pub mod window_rows;
pub mod with_reads;

#[cfg(test)]
mod ast_attachment_tests;
pub mod declarations;
mod foreign_key;
pub mod registry;

pub use parameter_count::parameter_count;
pub use registry::{functions, table_sources};

pub use parser::{
    parse_statement, with_domain_scope, with_enum_scope, with_type_scope, DomainResolver,
    EnumResolver, SqlError, SqlErrorKind, TypeResolver,
};

/// Compatibility namespace for syntax consumers moving from the engine SQL module.
pub mod sql {
    pub use crate::ast;
    pub use crate::ast::*;
    pub use crate::column_identifier::ColumnIdentifierPath;
    pub use crate::functions;
    pub use crate::parameter_count;
    pub use crate::parse_statement;
    pub use crate::parser;
}
