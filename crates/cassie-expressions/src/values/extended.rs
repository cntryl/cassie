//! Engine compatibility facade for Cassie's shared extended value types.

pub use cassie_core::types::extended::{
    bit_ops, bit_string, index_key, network, network_ops, numeric, numeric_types, operations,
    pg_lsn, real, temporal, ExtendedFamily, ExtendedType, TypeInputError, TypedOperator,
};

#[doc(hidden)]
pub use crate::values::context::parameter_from_text_with_controls as temporal_parameter_from_text_with_controls;

pub use cassie_core::types::extended::{
    convert_temporal, has_no_time, temporal_column_value, temporal_date_column_value,
    temporal_display_name, temporal_legacy_text, temporal_parameter_from_text, temporal_type_name,
};
