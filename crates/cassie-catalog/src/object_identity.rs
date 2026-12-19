//! Shared parsing and rendering for built-in object identity names.

pub mod enum_types;
mod names;
mod routines;

pub use names::{builtin_type_oid, quote_identifier, signature, strip_array_dimensions};
pub use routines::{
    operator_label, operator_signature_label, resolve_operator, resolve_operator_signature,
};
