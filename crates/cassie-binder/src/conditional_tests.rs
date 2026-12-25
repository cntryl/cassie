use cassie_core::types::{extended::ExtendedType, DataType};
use cassie_sql::ast::{CastIdentity, Expr, FunctionCall};
use cassie_sql::definition_guard::{case_operand, original_operand};

use super::{
    coerce_coalesce, coerce_function, common_case_type, float_carrier, has_float_domain,
    result_type, ConditionalTypeError,
};

#[test]
fn should_select_common_case_types() {
    // Arrange
    let integer = DataType::Int;
    let floating = DataType::Float;
    let text = DataType::Text;
    let varchar = DataType::Varchar { length: Some(8) };

    // Act
    let float_result = common_case_type(integer.clone(), floating);
    let string_result = common_case_type(text, varchar);
    let null_result = common_case_type(DataType::Null, integer);

    // Assert
    assert_eq!(float_result, Some(DataType::Float));
    assert_eq!(string_result, Some(DataType::Text));
    assert_eq!(null_result, Some(DataType::Int));
}

#[test]
fn should_select_conditional_result_domains() {
    // Arrange
    let arguments = [DataType::SmallInt, DataType::Float];

    // Act
    let greatest = result_type("greatest", &arguments);
    let null_anchor = result_type("greatest", &[DataType::Null, DataType::BigInt]);

    // Assert
    assert_eq!(greatest, Ok(DataType::Float));
    assert_eq!(null_anchor, Ok(DataType::BigInt));
}

#[test]
fn should_keep_nullif_first_argument_domain() {
    // Arrange
    let arguments = [DataType::SmallInt, DataType::BigInt];

    // Act
    let result = result_type("nullif", &arguments);

    // Assert
    assert_eq!(result, Ok(DataType::SmallInt));
}

#[test]
fn should_keep_the_common_domain_for_temporal_nullif() {
    // Arrange
    let zoned = DataType::Extended(ExtendedType::TimestampTz { precision: None });
    let arguments = [DataType::Timestamp, zoned.clone()];

    // Act
    let result = result_type("nullif", &arguments);

    // Assert
    assert_eq!(result, Ok(zoned));
}

#[test]
fn should_reject_invalid_conditional_type_inputs() {
    // Arrange
    let wrong_arity = [DataType::Int];
    let unsupported = [DataType::Vector(Some(3)), DataType::Vector(Some(3))];
    let incompatible = [DataType::Int, DataType::Boolean];

    // Act
    let arity_error = result_type("nullif", &wrong_arity);
    let unsupported_error = result_type("greatest", &unsupported);
    let incompatible_error = result_type("least", &incompatible);

    // Assert
    assert!(matches!(
        arity_error,
        Err(ConditionalTypeError::InvalidArgumentCount { .. })
    ));
    assert!(matches!(
        unsupported_error,
        Err(ConditionalTypeError::UnsupportedArgumentType { .. })
    ));
    assert!(matches!(
        incompatible_error,
        Err(ConditionalTypeError::IncompatibleTypes { .. })
    ));
}

#[test]
fn should_preserve_float_carrier_case_provenance() {
    // Arrange
    let operand: Expr = Expr::Column("amount".into());

    // Act
    let generated = float_carrier(operand);
    let repeated = float_carrier(generated.clone());
    let (generated_case, branch_count) = match &generated {
        Expr::Cast { expr, .. } => {
            let Expr::Case { branches, .. } = expr.as_ref() else {
                panic!("FLOAT carrier uses a searched CASE");
            };
            (case_operand(expr), branches.len())
        }
        _ => panic!("FLOAT carrier is a cast"),
    };
    let repeated_original = original_operand(&repeated);

    // Assert
    assert!(matches!(
        &generated,
        Expr::Cast {
            data_type: DataType::Float,
            identity: CastIdentity::Scalar,
            ..
        }
    ));
    assert!(matches!(
        generated_case,
        Some(Expr::Column(name)) if name == "amount"
    ));
    assert_eq!(
        branch_count, 0,
        "the CASE wrapper has no conditional branch"
    );
    assert!(matches!(
        repeated_original,
        Some(Expr::Column(name)) if name == "amount"
    ));
}

#[test]
fn should_add_float_coalesce_anchor_once() {
    // Arrange
    let mut function: FunctionCall = FunctionCall {
        name: "coalesce".into(),
        args: vec![Expr::IntegerLiteral(7), Expr::NumberLiteral(2.5)],
        ..FunctionCall::default()
    };
    let mut lookups = 0;
    let mut infer = |argument: &Expr| {
        lookups += 1;
        match argument {
            Expr::IntegerLiteral(_) => Some(DataType::Int),
            Expr::NumberLiteral(_) => Some(DataType::Float),
            _ => None,
        }
    };

    // Act
    coerce_coalesce(&mut function, true, &mut infer);
    let first_count = function.args.len();
    coerce_coalesce(&mut function, true, &mut infer);

    // Assert
    assert_eq!(first_count, 3);
    assert_eq!(lookups, 2, "the anchored call skips type inference");
    assert_eq!(function.args.len(), first_count);
    assert!(has_float_domain(&function));
    assert!(matches!(
        function.args.last(),
        Some(Expr::Cast {
            data_type: DataType::Float,
            expr,
            ..
        }) if matches!(expr.as_ref(), Expr::Case { operand: None, branches, else_expr: Some(value) } if branches.is_empty() && matches!(value.as_ref(), Expr::Null))
    ));
}

#[test]
fn should_cast_coalesce_integer_for_numeric_domain() {
    // Arrange
    let mut function: FunctionCall = FunctionCall {
        name: "coalesce".into(),
        args: vec![Expr::IntegerLiteral(7), Expr::Null],
        ..FunctionCall::default()
    };
    let numeric = DataType::Extended(ExtendedType::Numeric(None));

    // Act
    coerce_coalesce(&mut function, true, |argument| match argument {
        Expr::IntegerLiteral(_) => Some(DataType::Int),
        _ => Some(numeric.clone()),
    });

    // Assert
    assert!(matches!(
        function.args.first(),
        Some(Expr::Cast { data_type, identity: CastIdentity::Scalar, .. }) if data_type == &numeric
    ));
}

#[test]
fn should_coerce_without_requiring_clone_on_the_ast_parameter() {
    // Arrange
    struct NotClone;
    let mut function: FunctionCall<NotClone> = FunctionCall {
        name: "coalesce".into(),
        args: vec![Expr::IntegerLiteral(7), Expr::StringLiteral("8".into())],
        ..FunctionCall::default()
    };

    // Act
    coerce_coalesce(&mut function, true, |argument| match argument {
        Expr::IntegerLiteral(_) => Some(DataType::Int),
        Expr::StringLiteral(_) => Some(DataType::Text),
        _ => None,
    });

    // Assert
    assert!(matches!(
        function.args.get(1),
        Some(Expr::Cast {
            data_type: DataType::Int,
            ..
        })
    ));
}

#[test]
fn should_cast_every_temporal_conditional_argument_to_the_common_type() {
    // Arrange
    let zoned = DataType::Extended(ExtendedType::TimestampTz { precision: None });
    let mut function: FunctionCall = FunctionCall {
        name: "greatest".into(),
        args: vec![
            Expr::Column("without_zone".into()),
            Expr::Column("with_zone".into()),
        ],
        ..FunctionCall::default()
    };

    // Act
    coerce_function(&mut function, |argument| match argument {
        Expr::Column(name) if name == "without_zone" => Some(DataType::Timestamp),
        Expr::Column(name) if name == "with_zone" => Some(zoned.clone()),
        _ => None,
    });

    // Assert
    assert!(function.args.iter().all(|argument| {
        matches!(
            argument,
            Expr::Cast {
                data_type,
                ..
            } if data_type == &zoned
        )
    }));
}

#[test]
fn should_skip_type_lookup_for_ineligible_coercions() {
    // Arrange
    let mut function: FunctionCall = FunctionCall {
        name: "coalesce".into(),
        args: vec![Expr::IntegerLiteral(7)],
        ..FunctionCall::default()
    };
    let mut lookups = 0;
    let mut infer = |_: &Expr| {
        lookups += 1;
        Some(DataType::Float)
    };

    // Act
    coerce_coalesce(&mut function, false, &mut infer);
    function.name = "abs".into();
    coerce_coalesce(&mut function, true, &mut infer);
    coerce_function(&mut function, &mut infer);

    // Assert
    assert_eq!(lookups, 0);
    assert!(matches!(
        function.args.as_slice(),
        [Expr::IntegerLiteral(7)]
    ));
}

#[test]
fn should_stop_inferring_coalesce_arguments_after_incompatible_types() {
    // Arrange
    let mut function: FunctionCall = FunctionCall {
        name: "coalesce".into(),
        args: vec![Expr::IntegerLiteral(7), Expr::BoolLiteral(true), Expr::Null],
        ..FunctionCall::default()
    };
    let mut lookups = 0;

    // Act
    coerce_coalesce(&mut function, true, |argument| {
        lookups += 1;
        match argument {
            Expr::IntegerLiteral(_) => Some(DataType::Int),
            Expr::BoolLiteral(_) => Some(DataType::Boolean),
            _ => None,
        }
    });

    // Assert
    assert_eq!(lookups, 2);
    assert_eq!(function.args.len(), 3);
}

#[test]
fn should_leave_bound_conditional_arguments_as_they_are() {
    // Arrange
    let zoned = DataType::Extended(ExtendedType::TimestampTz { precision: None });
    let infer = |argument: &Expr| match argument {
        Expr::Column(_) => Some(zoned.clone()),
        Expr::Cast { data_type, .. } => Some(data_type.clone()),
        _ => None,
    };
    let call = |name: &str| FunctionCall {
        name: name.into(),
        args: vec![
            Expr::Column("at".into()),
            Expr::StringLiteral("2024-01-01".into()),
        ],
        ..FunctionCall::default()
    };
    let (mut coalesce, mut greatest) = (call("coalesce"), call("greatest"));
    coerce_coalesce(&mut coalesce, true, infer);
    coerce_function(&mut greatest, infer);
    let bound = format!("{coalesce:?} {greatest:?}");

    // Act
    coerce_coalesce(&mut coalesce, true, infer);
    coerce_function(&mut greatest, infer);

    // Assert
    assert_eq!(format!("{coalesce:?} {greatest:?}"), bound);
    assert!(matches!(
        coalesce.args.as_slice(),
        [Expr::Cast { expr: column, .. }, Expr::Cast { expr: literal, .. }]
            if case_operand(column).is_some()
                && matches!(literal.as_ref(), Expr::StringLiteral(_))
    ));
}
