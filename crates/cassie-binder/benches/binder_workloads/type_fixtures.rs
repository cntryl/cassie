use cassie_binder::conditional::{common_case_type, result_type, ConditionalTypeError};
use cassie_core::types::{extended::ExtendedType, DataType};

const NUMERIC: DataType = DataType::Extended(ExtendedType::Numeric(None));

pub type CommonCase = (DataType, DataType, Option<DataType>);
pub type ConditionalCase = (
    &'static str,
    Vec<DataType>,
    Result<DataType, ConditionalTypeError>,
);

pub fn common_cases(characters_and_arrays: bool) -> [CommonCase; 4] {
    if characters_and_arrays {
        let nested_array = DataType::Array(Box::new(DataType::Array(Box::new(DataType::Int))));
        [
            (
                DataType::Char { length: Some(12) },
                DataType::Varchar { length: Some(40) },
                Some(DataType::Char { length: None }),
            ),
            (
                nested_array.clone(),
                nested_array.clone(),
                Some(nested_array),
            ),
            (
                DataType::Array(Box::new(DataType::Int)),
                DataType::Array(Box::new(DataType::BigInt)),
                Some(DataType::Array(Box::new(DataType::BigInt))),
            ),
            (DataType::Text, DataType::Boolean, None),
        ]
    } else {
        [
            (DataType::Null, DataType::BigInt, Some(DataType::BigInt)),
            (DataType::SmallInt, DataType::Int, Some(DataType::Int)),
            (DataType::BigInt, NUMERIC, Some(NUMERIC)),
            (DataType::Int, DataType::Float, Some(DataType::Float)),
        ]
    }
}

pub fn should_select_exact_common_types(cases: &[CommonCase]) {
    for (left, right, expected) in cases {
        // Arrange
        let (left, right) = (left.clone(), right.clone());
        // Act
        let actual = common_case_type(left, right);
        // Assert
        assert_eq!(&actual, expected);
    }
}

pub fn conditional_cases(errors: bool) -> [ConditionalCase; 4] {
    if errors {
        [
            (
                "NULLIF",
                vec![DataType::Int],
                Err(ConditionalTypeError::InvalidArgumentCount {
                    function: "NULLIF".to_owned(),
                }),
            ),
            (
                "least",
                vec![DataType::Vector(Some(3)), DataType::Vector(Some(3))],
                Err(ConditionalTypeError::UnsupportedArgumentType {
                    function: "least".to_owned(),
                }),
            ),
            (
                "greatest",
                vec![DataType::Int, DataType::Boolean],
                Err(ConditionalTypeError::IncompatibleTypes {
                    function: "greatest".to_owned(),
                    left: DataType::Int,
                    right: DataType::Boolean,
                    equality: false,
                }),
            ),
            (
                "nullif",
                vec![DataType::Text, DataType::Int],
                Err(ConditionalTypeError::IncompatibleTypes {
                    function: "nullif".to_owned(),
                    left: DataType::Text,
                    right: DataType::Int,
                    equality: true,
                }),
            ),
        ]
    } else {
        [
            (
                "GREATEST",
                vec![
                    DataType::Null,
                    DataType::Int,
                    DataType::Float,
                    DataType::BigInt,
                ],
                Ok(DataType::Float),
            ),
            (
                "NULLIF",
                vec![DataType::SmallInt, DataType::BigInt],
                Ok(DataType::SmallInt),
            ),
            (
                "least",
                vec![DataType::Null, DataType::Null],
                Ok(DataType::Text),
            ),
            (
                "least",
                vec![DataType::BigInt, NUMERIC, DataType::Null],
                Ok(NUMERIC),
            ),
        ]
    }
}

pub fn should_resolve_or_reject_conditional_inputs(cases: &[ConditionalCase]) {
    for (name, arguments, expected) in cases {
        // Arrange
        let (name, arguments) = (*name, arguments.as_slice());
        // Act
        let actual = result_type(name, arguments);
        // Assert
        assert_eq!(&actual, expected);
    }
}
