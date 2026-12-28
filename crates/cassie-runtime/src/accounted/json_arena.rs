//! Isolated, not-yet-wired JSON arena storage experiments.
#[path = "json_arena/cursor.rs"]
mod cursor;
#[path = "json_arena/directory.rs"]
mod directory;
#[path = "json_arena/document.rs"]
mod document;
#[path = "json_arena/forest.rs"]
mod forest;
#[path = "json_arena/jsonb_array_envelope.rs"]
#[doc(hidden)]
pub mod jsonb_array_envelope;
#[path = "json_arena/jsonb_array_output.rs"]
#[doc(hidden)]
pub mod jsonb_array_output;
#[path = "json_arena/object.rs"]
mod object;
#[path = "json_arena/raw_decode.rs"]
pub mod raw_decode;
#[path = "json_arena/raw_number.rs"]
pub mod raw_number;
#[path = "json_arena/slots.rs"]
mod slots;
#[path = "json_arena/sources.rs"]
mod sources;
#[path = "json_arena/stored_work.rs"]
mod stored_work;
#[path = "json_arena/value.rs"]
mod value;

#[doc(hidden)]
pub use document::binary::{binary_json_text, BinaryJsonError};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub use document::cell::{
    Cell as PlainCell, CellError as PlainCellError, Identity as PlainIdentity,
};
pub use document::comparison::compare as compare_jsonb_candidate;
#[doc(hidden)]
pub use document::diagnostic::OwnedDiagnostic as JsonbDiagnostic;
#[cfg(any(test, feature = "test-hooks"))]
pub use document::exists::cancel_existence_parse_once;
pub use document::exists::parse as parse_existence_candidate;
pub use document::jsonb::{canonical_text as canonical_jsonb_text, JsonbTextError};
#[doc(hidden)]
pub use document::jsonb::{parse_field as parse_jsonb_field, JsonbFieldError};
pub use document::text_array::{parse as parse_text_array_candidate, OwnedTextArray};
#[cfg(any(test, feature = "test-hooks"))]
pub use forest::comparison::{
    cancel_comparison_frame_move_once, cancel_comparison_reverse_once, cancel_comparison_work_once,
};
pub use forest::object_keys::{build_object_keys_from_map, OwnedObjectKeys};
pub use forest::InspectionRoot;
#[doc(hidden)]
pub use value::{
    parse_value, parse_value_in_reserved_memory, parse_value_with_optional_controls, syntax_error,
    ValueParseError,
};

#[cfg(any(test, feature = "test-hooks"))]
pub use forest::object_keys::{
    cancel_object_keys_copy_once, cancel_object_keys_sort_compare_once,
    cancel_object_keys_sort_move_once, cancel_object_keys_visit_once,
};
