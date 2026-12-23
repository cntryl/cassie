//! Engine-side adapters and compatibility exports for shared value types.

pub use cassie_core::types::{
    array_bounds, array_value, boolean, builtin, bytea_input, char_text, composite, domain,
    enum_type, float_input, float_text, integer, integer_bytea, json, jsonb_format, name, numeric,
    object_id, row, row_identity, schema, stored_text, temporal, typed, uuid_text, value, vector,
    ArrayDimension, BooleanInputError, ByteaInputError, ColumnName, CompositeField, CompositeRef,
    CompositeType, DataType, DomainCheck, DomainDefault, DomainRef, DomainType, EnumInputError,
    EnumMember, EnumRef, EnumType, EnumValue, EnumValuePlacement, FieldSchema, FloatInputError,
    IntegerArithmeticError, IntegerByteaError, IntegerInputError, IntegerOperation, IntegerWidth,
    ObjectIdKind, ObjectIdentifierError, RecordValue, Row, Schema, SizeInputError, SqlArray,
    TypedKey, TypedValue, Value, Vector,
};

#[doc(hidden)]
pub mod array;
#[doc(hidden)]
pub mod session_text;
pub use cassie_catalog::catalog::graph;
pub(crate) use cassie_core::types::lanes;
#[doc(hidden)]
pub use cassie_expressions::values::context;
pub use cassie_expressions::values::extended;
#[doc(hidden)]
pub use cassie_expressions::values::jsonb;
pub(crate) use cassie_expressions::values::numeric_validation;
pub(crate) use cassie_expressions::values::semantic;
pub(crate) use cassie_expressions::values::semantic_index;
#[doc(hidden)]
pub use context::parameter_from_text_with_controls as temporal_parameter_from_text_with_controls;

pub(crate) use cassie_expressions::values::primitive_copy;
