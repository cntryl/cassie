//! Qualified input rules are separate from the public return metadata.

use super::{json::JsonFunction, FunctionId};
use cassie_core::types::extended::ExtendedType;
use cassie_core::types::DataType;

/// Reports whether an aggregate accepts an input of the given type.
#[must_use]
pub fn aggregate_accepts_input(id: FunctionId, data_type: &DataType) -> bool {
    if super::temporal::aggregate_input(id, data_type) {
        return true;
    }
    match id {
        id if super::statistical::is_statistical_function(id)
            || super::regression::is_regression_function(id) =>
        {
            matches!(
                data_type,
                DataType::Null
                    | DataType::SmallInt
                    | DataType::Int
                    | DataType::BigInt
                    | DataType::Float
                    | DataType::Extended(ExtendedType::Numeric(_) | ExtendedType::Real)
            )
        }
        FunctionId::Sum | FunctionId::Avg => matches!(
            data_type,
            DataType::Null
                | DataType::SmallInt
                | DataType::Int
                | DataType::BigInt
                | DataType::Float
                | DataType::Extended(ExtendedType::Numeric(_) | ExtendedType::Real)
        ),
        FunctionId::BitAnd | FunctionId::BitOr | FunctionId::BitXor => matches!(
            data_type,
            DataType::Null | DataType::SmallInt | DataType::Int | DataType::BigInt
        ),
        FunctionId::Min
        | FunctionId::Max
        | FunctionId::Mode
        | FunctionId::Rank
        | FunctionId::DenseRank
        | FunctionId::PercentRank
        | FunctionId::CumeDist => matches!(
            data_type,
            DataType::Null
                | DataType::SmallInt
                | DataType::Int
                | DataType::BigInt
                | DataType::Float
                | DataType::Text
                | DataType::Name
                | DataType::Char { .. }
                | DataType::Varchar { .. }
                | DataType::Bytea
                | DataType::Date
                | DataType::Time
                | DataType::Timestamp
                | DataType::ObjectId(_)
                | DataType::Array(_)
                // Enum values order by declared label order (#827).
                | DataType::Enum(_)
                // Cassie's established vector extension retains row extrema.
                | DataType::Vector(_)
                | DataType::Extended(ExtendedType::Numeric(_) | ExtendedType::Real)
        ),
        FunctionId::BoolAnd | FunctionId::BoolOr => {
            matches!(data_type, DataType::Null | DataType::Boolean)
        }
        FunctionId::StringAgg => matches!(
            data_type,
            DataType::Null
                | DataType::Text
                | DataType::Name
                | DataType::Char { .. }
                | DataType::Varchar { .. }
                | DataType::Bytea
        ),
        _ => true,
    }
}

/// Reports whether a type supports DISTINCT equality in aggregates.
#[must_use]
pub fn has_distinct_equality(data_type: &DataType) -> bool {
    match data_type {
        DataType::Json => false,
        DataType::Array(element) => has_distinct_equality(element),
        _ => true,
    }
}

#[derive(Clone, Copy)]
pub enum FunctionInputSignature {
    Text,
    Boolean,
    AnyElement,
    CommonArguments,
    PercentileFraction,
    OrderedSetOrderKey,
    HypotheticalSetArguments,
    BitwiseInteger,
    Digest,
    RegexpReplace,
    Positional(&'static [i32]),
    VariadicTail { first: i32, tail: i32 },
}

impl FunctionInputSignature {
    #[must_use]
    pub fn argument_oid(self, index: usize) -> Option<i32> {
        match self {
            Self::Positional(oids) => oids.get(index).copied(),
            Self::VariadicTail { first, tail } => Some(if index == 0 { first } else { tail }),
            _ => None,
        }
    }
}

/// Returns the catalog OID kind an input function expects, if any.
#[must_use]
pub const fn catalog_oid_input(id: FunctionId) -> Option<cassie_core::types::ObjectIdKind> {
    match id {
        FunctionId::PgGetStatisticsObjDefColumns => Some(cassie_core::types::ObjectIdKind::Oid),
        FunctionId::PgRelationIsPublishable => Some(cassie_core::types::ObjectIdKind::RegClass),
        _ => None,
    }
}

const fn json_input_signature(kind: JsonFunction) -> Option<FunctionInputSignature> {
    match kind {
        JsonFunction::ExtractPath { binary, .. } => Some(FunctionInputSignature::VariadicTail {
            first: if binary { 3802 } else { 114 },
            tail: 25,
        }),
        JsonFunction::ToJson(_) | JsonFunction::RowToJson | JsonFunction::IsJson => {
            Some(FunctionInputSignature::AnyElement)
        }
        _ => match super::json::inputs(kind) {
            Some(oids) => Some(FunctionInputSignature::Positional(oids)),
            None => None,
        },
    }
}

const fn bytea_input_signature(id: FunctionId) -> Option<FunctionInputSignature> {
    match id {
        FunctionId::Encode | FunctionId::ConvertFrom => {
            Some(FunctionInputSignature::Positional(&[17, 25]))
        }
        FunctionId::GetByte => Some(FunctionInputSignature::Positional(&[17, 23])),
        FunctionId::SetByte => Some(FunctionInputSignature::Positional(&[17, 23, 23])),
        FunctionId::GetBit => Some(FunctionInputSignature::Positional(&[17, 20])),
        FunctionId::SetBit => Some(FunctionInputSignature::Positional(&[17, 20, 23])),
        FunctionId::BitCount
        | FunctionId::Sha224
        | FunctionId::Sha256
        | FunctionId::Sha384
        | FunctionId::Sha512 => Some(FunctionInputSignature::Positional(&[17])),
        _ => None,
    }
}

const fn sleep_input_signature(id: FunctionId) -> Option<FunctionInputSignature> {
    match id {
        FunctionId::PgSleep => Some(FunctionInputSignature::Positional(&[701])),
        FunctionId::PgSleepFor => Some(FunctionInputSignature::Positional(&[1186])),
        FunctionId::PgSleepUntil => Some(FunctionInputSignature::Positional(&[1184])),
        _ => None,
    }
}

/// Returns the declared input signature of a built-in function, if any.
#[must_use]
pub const fn input_signature(id: FunctionId) -> Option<FunctionInputSignature> {
    match id {
        FunctionId::Json(kind) => json_input_signature(kind),
        FunctionId::AnyValue => Some(FunctionInputSignature::AnyElement),
        FunctionId::PgcryptoDigest => Some(FunctionInputSignature::Digest),
        FunctionId::PgSleep | FunctionId::PgSleepFor | FunctionId::PgSleepUntil => {
            sleep_input_signature(id)
        }
        FunctionId::Power => Some(FunctionInputSignature::Positional(&[701, 701])),
        FunctionId::PgInputIsValid | FunctionId::Normalize => {
            Some(FunctionInputSignature::Positional(&[25, 25]))
        }
        FunctionId::PgRelationIsPublishable => Some(FunctionInputSignature::Positional(&[2205])),
        FunctionId::AclDefault => Some(FunctionInputSignature::Positional(&[25, 26])),
        FunctionId::ObjDescription => Some(FunctionInputSignature::Positional(&[26, 19])),
        FunctionId::ColDescription => Some(FunctionInputSignature::Positional(&[26, 23])),
        FunctionId::PgCharToEncoding
        | FunctionId::PgSizeBytes
        | FunctionId::Reverse
        | FunctionId::TextConversion
        | FunctionId::Initcap
        | FunctionId::Length
        | FunctionId::OctetLength
        | FunctionId::BitLength
        | FunctionId::Ascii
        | FunctionId::Format
        | FunctionId::ToRegClass
        | FunctionId::ToRegNamespace
        | FunctionId::ToRegType
        | FunctionId::ToRegProcedure => Some(FunctionInputSignature::Positional(&[25])),
        FunctionId::PgSizePretty => Some(FunctionInputSignature::Positional(&[20])),
        FunctionId::PgGetStatisticsObjDefColumns
        | FunctionId::PgGetFunctionArguments
        | FunctionId::PgGetFunctionIdentityArguments
        | FunctionId::PgGetFunctionResult
        | FunctionId::PgIsOtherTempSchema => Some(FunctionInputSignature::Positional(&[26])),
        FunctionId::PgMyTempSchema => Some(FunctionInputSignature::Positional(&[])),
        FunctionId::Lower | FunctionId::ConcatWs => Some(FunctionInputSignature::Text),
        FunctionId::BoolAnd | FunctionId::BoolOr => Some(FunctionInputSignature::Boolean),
        FunctionId::BitAnd | FunctionId::BitOr | FunctionId::BitXor => {
            Some(FunctionInputSignature::BitwiseInteger)
        }
        id if super::regression::is_regression_function(id) => {
            Some(FunctionInputSignature::Positional(&[701, 701]))
        }
        id if super::statistical::is_statistical_function(id) => {
            Some(FunctionInputSignature::CommonArguments)
        }
        FunctionId::PercentileCont | FunctionId::PercentileDisc => {
            Some(FunctionInputSignature::PercentileFraction)
        }
        FunctionId::Mode => Some(FunctionInputSignature::OrderedSetOrderKey),
        FunctionId::Rank
        | FunctionId::DenseRank
        | FunctionId::PercentRank
        | FunctionId::CumeDist => Some(FunctionInputSignature::HypotheticalSetArguments),
        FunctionId::Coalesce => Some(FunctionInputSignature::CommonArguments),
        FunctionId::Substring => Some(FunctionInputSignature::Positional(&[25, 23, 23])),
        FunctionId::Decode
        | FunctionId::StartsWith
        | FunctionId::Trim
        | FunctionId::Ltrim
        | FunctionId::Rtrim
        | FunctionId::SimilarToEscape
        | FunctionId::Strpos => Some(FunctionInputSignature::Positional(&[25, 25])),
        FunctionId::SplitPart => Some(FunctionInputSignature::Positional(&[25, 25, 23])),
        FunctionId::Replace
        | FunctionId::Translate
        | FunctionId::RegexpLike
        | FunctionId::RegexpMatch
        | FunctionId::RegexpSplitToArray => Some(FunctionInputSignature::Positional(&[25, 25, 25])),
        FunctionId::Left | FunctionId::Right | FunctionId::Repeat => {
            Some(FunctionInputSignature::Positional(&[25, 23]))
        }
        FunctionId::Lpad | FunctionId::Rpad => {
            Some(FunctionInputSignature::Positional(&[25, 23, 25]))
        }
        FunctionId::Overlay => Some(FunctionInputSignature::Positional(&[25, 25, 23, 23])),
        FunctionId::Chr => Some(FunctionInputSignature::Positional(&[23])),
        FunctionId::QuantifiedPattern => {
            Some(FunctionInputSignature::Positional(&[25, 1009, 25, 16, 16]))
        }
        FunctionId::RegexpCount => Some(FunctionInputSignature::Positional(&[25, 25, 23, 25])),
        FunctionId::RegexpReplace => Some(FunctionInputSignature::RegexpReplace),
        FunctionId::RegexpSubstr => Some(FunctionInputSignature::Positional(&[
            25, 25, 23, 23, 25, 23,
        ])),
        FunctionId::RegexpInstr => Some(FunctionInputSignature::Positional(&[
            25, 25, 23, 23, 23, 25, 23,
        ])),
        _ => bytea_input_signature(id),
    }
}

#[cfg(test)]
mod tests {
    use super::{input_signature, FunctionInputSignature};
    use crate::functions::FunctionId;

    fn positional(id: FunctionId) -> &'static [i32] {
        match input_signature(id) {
            Some(FunctionInputSignature::Positional(oids)) => oids,
            _ => panic!("expected positional input signature for {id:?}"),
        }
    }

    #[test]
    fn should_define_postgresql_input_types_for_text_transform_functions() {
        // Arrange
        let signatures = [
            (FunctionId::Overlay, &[25, 25, 23, 23][..]),
            (FunctionId::Lpad, &[25, 23, 25][..]),
            (FunctionId::Rpad, &[25, 23, 25][..]),
            (FunctionId::Repeat, &[25, 23][..]),
            (FunctionId::Reverse, &[25][..]),
            (FunctionId::Initcap, &[25][..]),
            (FunctionId::Translate, &[25, 25, 25][..]),
        ];

        // Act
        // Assert
        for (function, expected) in signatures {
            assert_eq!(positional(function), expected, "{function:?}");
        }
        assert!(matches!(
            input_signature(FunctionId::ConcatWs),
            Some(FunctionInputSignature::Text)
        ));
    }

    #[test]
    fn should_define_postgresql_input_types_for_regex_functions() {
        // Arrange
        let signatures = [
            (FunctionId::RegexpLike, &[25, 25, 25][..]),
            (FunctionId::RegexpCount, &[25, 25, 23, 25][..]),
        ];

        // Act
        // Assert
        for (function, expected) in signatures {
            assert_eq!(positional(function), expected, "{function:?}");
        }
        assert!(matches!(
            input_signature(FunctionId::RegexpReplace),
            Some(FunctionInputSignature::RegexpReplace)
        ));
    }

    #[test]
    fn should_define_postgresql_input_types_for_sleep_functions() {
        // Arrange
        let signatures = [
            (FunctionId::PgSleep, &[701][..]),
            (FunctionId::PgSleepFor, &[1186][..]),
            (FunctionId::PgSleepUntil, &[1184][..]),
        ];

        // Act
        // Assert
        for (function, expected) in signatures {
            assert_eq!(positional(function), expected, "{function:?}");
        }
    }

    #[test]
    fn should_define_within_group_input_signatures_for_ordered_aggregates() {
        // Arrange
        let hypothetical = [
            FunctionId::Rank,
            FunctionId::DenseRank,
            FunctionId::PercentRank,
            FunctionId::CumeDist,
        ];

        // Act
        // Assert
        assert!(matches!(
            input_signature(FunctionId::Mode),
            Some(FunctionInputSignature::OrderedSetOrderKey)
        ));
        for id in hypothetical {
            assert!(matches!(
                input_signature(id),
                Some(FunctionInputSignature::HypotheticalSetArguments)
            ));
        }
    }

    #[test]
    fn should_define_postgresql_polymorphic_input_for_any_value() {
        // Arrange
        let function_id = FunctionId::AnyValue;

        // Act
        let signature = input_signature(function_id);

        // Assert
        assert!(matches!(
            signature,
            Some(FunctionInputSignature::AnyElement)
        ));
    }
}
