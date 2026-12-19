//! Classification of existing builtin and private catalog types.
use crate::builtin_identity::BuiltinTypeRow;
use cassie_core::types::DataType;

#[must_use]
pub fn kind(data_type: &DataType, builtin: Option<&BuiltinTypeRow>) -> String {
    if let Some(metadata) = builtin {
        return metadata.typtype.to_string();
    }
    if matches!(data_type, DataType::Array(_)) {
        "a".to_string()
    } else if matches!(data_type, DataType::Composite(_)) {
        "c".to_string()
    } else if matches!(data_type, DataType::Enum(_)) {
        "e".to_string()
    } else {
        "b".to_string()
    }
}

#[must_use]
pub fn category(data_type: &DataType, builtin: Option<&BuiltinTypeRow>) -> String {
    if let Some(metadata) = builtin {
        return metadata.category.to_string();
    }
    match data_type {
        DataType::Null => "Z".to_string(),
        DataType::Boolean => "B".to_string(),
        DataType::SmallInt
        | DataType::Int
        | DataType::BigInt
        | DataType::Float
        | DataType::ObjectId(_) => "N".to_string(),
        DataType::Name
        | DataType::Text
        | DataType::Char { .. }
        | DataType::Varchar { .. }
        | DataType::Json => "S".to_string(),
        // pgvector's CREATE TYPE definition does not override CATEGORY, so
        // PostgreSQL assigns vector the user-defined base-type category.
        DataType::Bytea
        | DataType::Uuid
        | DataType::Jsonb
        | DataType::JsonPath
        | DataType::Vector(_) => "U".to_string(),
        DataType::Date | DataType::Time | DataType::Timestamp => "D".to_string(),
        DataType::Array(_) => "A".to_string(),
        DataType::Composite(_) => "C".to_string(),
        DataType::Enum(_) => "E".to_string(),
        DataType::Domain(descriptor) => category(&descriptor.base, builtin),
        DataType::Extended(kind) => kind.category().to_string(),
    }
}
