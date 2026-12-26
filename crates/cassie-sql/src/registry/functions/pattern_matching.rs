//! Registered regular-expression scalar functions with stable SQL identities.

use super::{FunctionArity, FunctionId, FunctionReturnType, ScalarFunction};

pub const QUANTIFIED_PATTERN_FUNCTION: &str = "__cassie_quantified_pattern";

const fn scalar(
    id: FunctionId,
    name: &'static str,
    arity: FunctionArity,
    return_type: FunctionReturnType,
) -> ScalarFunction {
    ScalarFunction {
        id,
        name,
        arity,
        return_type,
        is_aggregate: false,
        bypass_arity_validation: false,
    }
}

pub(super) const FUNCTIONS: &[ScalarFunction] = &[
    scalar(
        FunctionId::QuantifiedPattern,
        QUANTIFIED_PATTERN_FUNCTION,
        FunctionArity::Exact(5),
        FunctionReturnType::Boolean,
    ),
    scalar(
        FunctionId::SimilarToEscape,
        "similar_to_escape",
        FunctionArity::Range { min: 1, max: 2 },
        FunctionReturnType::Text,
    ),
    scalar(
        FunctionId::SimilarToEscape,
        "pg_catalog.similar_to_escape",
        FunctionArity::Range { min: 1, max: 2 },
        FunctionReturnType::Text,
    ),
    scalar(
        FunctionId::RegexpLike,
        "regexp_like",
        FunctionArity::Range { min: 2, max: 3 },
        FunctionReturnType::Boolean,
    ),
    scalar(
        FunctionId::RegexpLike,
        "pg_catalog.regexp_like",
        FunctionArity::Range { min: 2, max: 3 },
        FunctionReturnType::Boolean,
    ),
    scalar(
        FunctionId::RegexpCount,
        "regexp_count",
        FunctionArity::Range { min: 2, max: 4 },
        FunctionReturnType::Int,
    ),
    scalar(
        FunctionId::RegexpCount,
        "pg_catalog.regexp_count",
        FunctionArity::Range { min: 2, max: 4 },
        FunctionReturnType::Int,
    ),
    scalar(
        FunctionId::RegexpReplace,
        "regexp_replace",
        FunctionArity::Range { min: 3, max: 6 },
        FunctionReturnType::Text,
    ),
    scalar(
        FunctionId::RegexpReplace,
        "pg_catalog.regexp_replace",
        FunctionArity::Range { min: 3, max: 6 },
        FunctionReturnType::Text,
    ),
    scalar(
        FunctionId::RegexpMatch,
        "regexp_match",
        FunctionArity::Range { min: 2, max: 3 },
        FunctionReturnType::TextArray,
    ),
    scalar(
        FunctionId::RegexpMatch,
        "pg_catalog.regexp_match",
        FunctionArity::Range { min: 2, max: 3 },
        FunctionReturnType::TextArray,
    ),
    scalar(
        FunctionId::RegexpSplitToArray,
        "regexp_split_to_array",
        FunctionArity::Range { min: 2, max: 3 },
        FunctionReturnType::TextArray,
    ),
    scalar(
        FunctionId::RegexpSplitToArray,
        "pg_catalog.regexp_split_to_array",
        FunctionArity::Range { min: 2, max: 3 },
        FunctionReturnType::TextArray,
    ),
    scalar(
        FunctionId::RegexpSubstr,
        "regexp_substr",
        FunctionArity::Range { min: 2, max: 6 },
        FunctionReturnType::Text,
    ),
    scalar(
        FunctionId::RegexpSubstr,
        "pg_catalog.regexp_substr",
        FunctionArity::Range { min: 2, max: 6 },
        FunctionReturnType::Text,
    ),
    scalar(
        FunctionId::RegexpInstr,
        "regexp_instr",
        FunctionArity::Range { min: 2, max: 7 },
        FunctionReturnType::Int,
    ),
    scalar(
        FunctionId::RegexpInstr,
        "pg_catalog.regexp_instr",
        FunctionArity::Range { min: 2, max: 7 },
        FunctionReturnType::Int,
    ),
];

#[cfg(test)]
mod tests {
    use super::{FunctionArity, FunctionId, FunctionReturnType};

    #[test]
    fn should_register_similar_translation_with_text_identity() {
        // Arrange
        let names = ["similar_to_escape", "pg_catalog.similar_to_escape"];

        // Act
        let functions =
            names.map(|name| crate::sql::functions::function(name).expect("selected helper"));

        // Assert
        for function in functions {
            assert_eq!(function.id, FunctionId::SimilarToEscape);
            assert_eq!(function.arity, FunctionArity::Range { min: 1, max: 2 });
            assert_eq!(function.return_type, FunctionReturnType::Text);
            assert!(!function.is_aggregate);
        }
    }

    #[test]
    fn should_register_regexp_replace_with_stable_text_identity() {
        // Arrange
        let names = ["regexp_replace", "pg_catalog.regexp_replace"];

        // Act
        let functions = names.map(|name| {
            crate::sql::functions::function(name).expect("regexp_replace is registered")
        });

        // Assert
        for function in functions {
            assert_eq!(function.id, FunctionId::RegexpReplace);
            assert_eq!(function.arity, FunctionArity::Range { min: 3, max: 6 });
            assert_eq!(function.return_type, FunctionReturnType::Text);
            assert!(!function.is_aggregate);
        }
    }
}
