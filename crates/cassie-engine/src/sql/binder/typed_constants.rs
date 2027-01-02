//! A string constant that is compared with a typed value has the type of that
//! value, as in PostgreSQL. A number becomes a number. A UUID, a date or a byte
//! string is rewritten the way its type stores it, so that a UUID in capitals
//! or a date without dashes equals the stored value.

mod char_arrays;

use super::coalesce_results::ResultTypes;
use super::{Catalog, DataType, Expr};
use crate::sql::ast::{BinaryOp, CastIdentity, FunctionCall};
use crate::types::extended::{ExtendedType, TypedOperator};
use crate::types::stored_text;
use cassie_runtime::CassieError;
use char_arrays::Search;

/// Types the constants that `expr` itself compares. The caller visits every
/// expression of a statement, so its operands get their own turn.
pub(super) fn rewrite(
    expr: &mut Expr,
    types: &ResultTypes,
    catalog: &Catalog,
) -> Result<(), CassieError> {
    json_between(expr, types);
    match expr {
        Expr::Binary {
            left,
            op: BinaryOp::Quantified { .. },
            right,
        } => type_elements(left, right, types)?,
        Expr::Binary { left, op, right } if is_comparison(op) => pair(left, right, types, catalog)?,
        Expr::Binary {
            left,
            op:
                BinaryOp::Typed {
                    operator:
                        TypedOperator::ContainsOrEqual
                        | TypedOperator::ContainedOrEqual
                        | TypedOperator::Overlap,
                },
            right,
        } => {
            whole_arrays(left, right, types);
            char_arrays::compare(left, right, types);
        }
        Expr::InList { expr, values, .. } => {
            for value in values.iter_mut() {
                pair(expr, value, types, catalog)?;
            }
            type_real_list(expr, values, types);
        }
        Expr::Between {
            expr, low, high, ..
        } => {
            pair(expr, low, types, catalog)?;
            pair(expr, high, types, catalog)?;
        }
        Expr::RowCompare(comparison) => {
            for (left, right) in comparison.left.iter_mut().zip(&mut comparison.right) {
                pair(left, right, types, catalog)?;
            }
        }
        Expr::Case {
            operand: Some(operand),
            branches,
            ..
        } => {
            for (when, _) in branches {
                pair(operand, when, types, catalog)?;
                json_constant(operand, when, types);
            }
        }
        Expr::Function(function) => rewrite_arguments(function, types, catalog)?,
        _ => {}
    }
    Ok(())
}

/// `NULLIF` compares its two arguments. The array functions take the type of
/// their array for a constant beside it, which is a value of the element type
/// or another array.
pub(super) fn rewrite_arguments(
    function: &mut FunctionCall,
    types: &ResultTypes,
    catalog: &Catalog,
) -> Result<(), CassieError> {
    let name = function.name.rsplit('.').next().unwrap_or(&function.name);
    let name = name.to_ascii_lowercase();
    let character_builtin = matches!(
        name.as_str(),
        "nullif" | "length" | "len" | "char_length" | "character_length"
    ) && types.declared_function(&function.name).is_none();
    if let ("array_remove" | "array_replace", [array, values @ ..]) =
        (name.as_str(), function.args.as_mut_slice())
    {
        if char_arrays::holds_chars(array, types) {
            // The elements keep their blanks, which the search ignores.
            function.name = format!("_cassie_char_{name}");
        } else {
            for value in values {
                array_element(value, array, types)?;
            }
        }
        return Ok(());
    }
    match (name.as_str(), function.args.as_mut_slice()) {
        ("nullif", [left, right]) => {
            if character_builtin {
                preserve_bpchar_parameter(left, types);
                preserve_bpchar_parameter(right, types);
            }
            pair(left, right, types, catalog)?;
        }
        ("length" | "len" | "char_length" | "character_length", [argument])
            if character_builtin =>
        {
            preserve_bpchar_parameter(argument, types);
        }
        ("octet_length" | "array_agg", [input]) => {
            // Stored CHAR omits its blanks. These functions consume the
            // logical value, even after the result loses its width modifier.
            if let Some(source @ DataType::Char { length: Some(_) }) = types.expression_type(input)
            {
                *input = Expr::Cast {
                    expr: Box::new(std::mem::replace(input, Expr::Null)),
                    data_type: DataType::Char { length: None },
                    source_type: Some(source),
                    identity: CastIdentity::Scalar,
                };
            }
        }
        ("array_length" | "array_lower" | "array_upper", [_, dimension]) => {
            if matches!(dimension, Expr::StringLiteral(_)) {
                *dimension = cast(std::mem::replace(dimension, Expr::Null), DataType::Int);
            }
        }
        ("array_position", [array, value] | [array, value, _])
        | ("array_positions", [array, value]) => {
            if char_arrays::holds_chars(array, types) {
                char_arrays::search(value, array, Search::Function, types);
            } else {
                array_element(value, array, types)?;
            }
        }
        ("array_append", [array, value]) | ("array_prepend", [value, array]) => {
            // A `CHAR` element keeps the blanks that it is written with.
            if !char_arrays::holds_chars(array, types) {
                array_element(value, array, types)?;
            }
        }
        ("array_cat", [left, right]) => whole_arrays(left, right, types),
        _ => {}
    }
    Ok(())
}

/// Keeps a declared `bpchar` parameter's type visible to scalar evaluation.
fn preserve_bpchar_parameter(argument: &mut Expr, types: &ResultTypes) {
    if !matches!(argument, Expr::Param(_)) {
        return;
    }
    let Some(data_type @ DataType::Char { .. }) = types.expression_type(argument) else {
        return;
    };
    let parameter = std::mem::replace(argument, Expr::Null);
    *argument = cast(parameter, data_type);
}

/// A constant that a simple `CASE` compares with a `jsonb` value.
fn json_constant(value: &Expr, constant: &mut Expr, types: &ResultTypes) {
    if matches!(constant, Expr::StringLiteral(_))
        && types.expression_type(value) == Some(DataType::Jsonb)
    {
        super::source_bindings::cast_input(constant, &DataType::Jsonb, types);
    }
}

/// `NULLIF` of a `char(n)` column finds the text without its blanks, as `=` does.
pub(super) fn null_if_blank_padded(function: &FunctionCall, types: &ResultTypes) -> Option<Expr> {
    let name = function.name.rsplit('.').next().unwrap_or(&function.name);
    let [value @ Expr::Column(_), other] = function.args.as_slice() else {
        return None;
    };
    if !name.eq_ignore_ascii_case("nullif")
        || !matches!(types.expression_type(value), Some(DataType::Char { .. }))
    {
        return None;
    }
    let equal = Expr::Binary {
        left: Box::new(value.clone()),
        op: BinaryOp::Eq,
        right: Box::new(other.clone()),
    };
    Some(Expr::Case {
        operand: None,
        branches: vec![(equal, Expr::Null)],
        else_expr: Some(Box::new(value.clone())),
    })
}

/// `BETWEEN` of `jsonb` values as the two comparisons that it stands for.
fn json_between(expr: &mut Expr, types: &ResultTypes) {
    let Expr::Between {
        expr: value,
        low,
        high,
        negated,
        symmetric: false,
    } = &*expr
    else {
        return;
    };
    if !matches!(value.as_ref(), Expr::Column(_) | Expr::Cast { .. })
        || types.expression_type(value) != Some(DataType::Jsonb)
    {
        return;
    }
    let compared = |op: BinaryOp, bound: &Expr| {
        Box::new(Expr::Binary {
            left: value.clone(),
            op,
            right: Box::new(bound.clone()),
        })
    };
    let within = Expr::Binary {
        left: compared(BinaryOp::Gte, low),
        op: BinaryOp::And,
        right: compared(BinaryOp::Lte, high),
    };
    *expr = if *negated {
        Expr::Not {
            expr: Box::new(within),
        }
    } else {
        within
    };
}

/// A constant that is joined with or compared with a whole array is an array of
/// its type.
fn whole_arrays(left: &mut Expr, right: &mut Expr, types: &ResultTypes) {
    let (literal, other) = match (&*left, &*right) {
        (Expr::StringLiteral(_), Expr::StringLiteral(_)) => return,
        (Expr::StringLiteral(_), _) => (left, right),
        (_, Expr::StringLiteral(_)) => (right, left),
        _ => return,
    };
    if let Some(data_type @ DataType::Array(_)) = types.expression_type(other) {
        // The constant is not cut off at the length that the column declares.
        let data_type = super::array_outputs::unmodified_result(data_type);
        super::source_bindings::cast_input(literal, &data_type, types);
    }
}

/// A constant that is searched for in an array, or added to it, is a value of
/// its element type.
fn array_element(value: &mut Expr, array: &Expr, types: &ResultTypes) -> Result<(), CassieError> {
    let Expr::StringLiteral(text) = value else {
        return Ok(());
    };
    let Some(DataType::Array(element)) = types.expression_type(array) else {
        return Ok(());
    };
    let constant = match element.flattened() {
        // An array holds these as values of their type, which no string equals.
        DataType::Extended(
            kind @ (ExtendedType::TimestampTz { .. }
            | ExtendedType::TimeTz { .. }
            | ExtendedType::Interval { .. }),
        ) => Some(cast(Expr::StringLiteral(text.clone()), untruncated(*kind))),
        element => typed_literal(text, element)?,
    };
    if let Some(constant) = constant {
        *value = constant;
    }
    Ok(())
}

pub(super) const fn is_comparison(op: &BinaryOp) -> bool {
    matches!(
        op,
        BinaryOp::Eq
            | BinaryOp::NotEq
            | BinaryOp::IsDistinctFrom
            | BinaryOp::IsNotDistinctFrom
            | BinaryOp::Lt
            | BinaryOp::Lte
            | BinaryOp::Gt
            | BinaryOp::Gte
    )
}

fn pair(
    left: &mut Expr,
    right: &mut Expr,
    types: &ResultTypes,
    catalog: &Catalog,
) -> Result<(), CassieError> {
    let (literal, other) = match (&*left, &*right) {
        (Expr::StringLiteral(_), Expr::StringLiteral(_)) => return Ok(()),
        (Expr::StringLiteral(_), _) => (left, right),
        (_, Expr::StringLiteral(_)) => (right, left),
        _ => return Ok(()),
    };
    let Some(data_type) = types.expression_type(other) else {
        return Ok(());
    };
    if let DataType::Array(_) = data_type {
        super::source_bindings::cast_input(literal, &data_type, types);
        return Ok(());
    }
    // An expression can be reported as a float when it is only carried as one.
    let power = matches!(other, Expr::Function(function)
        if crate::sql::functions::function(&function.name)
            .is_some_and(|metadata| metadata.id == crate::sql::functions::FunctionId::Power));
    if data_type == DataType::Float
        && !power
        && !matches!(other, Expr::Column(_))
        && !types.proven_float8(other, catalog)
    {
        return Ok(());
    }
    if let Expr::StringLiteral(text) = literal {
        // Read even an unreachable constant at bind time. Its syntax and date
        // order must not depend on whether a scan produces a row.
        if stored_text::follows_session(&data_type) {
            let session = types
                .temporal
                .as_deref()
                .unwrap_or_else(|| crate::types::extended::temporal::default_session());
            if let Some(value) = stored_text::try_stored_text_in(text, &data_type, session) {
                value.map_err(CassieError::TypeInput)?;
            }
        }
        if let Some(typed) = typed_literal(text, data_type.flattened())? {
            *literal = typed;
        }
    }
    Ok(())
}

/// The array in `date_column = ANY('{...}')` holds values of the column's type.
/// The text in `'2026-01-05' = ANY(dates)` is a value of the element type.
/// So are `boolean_column = ANY('{t}')` and `'t' = ANY(flags)`.
fn type_elements(
    value: &mut Expr,
    elements: &mut Expr,
    types: &ResultTypes,
) -> Result<(), CassieError> {
    if char_arrays::holds_chars(elements, types) {
        char_arrays::search(value, elements, Search::Operator, types);
        return Ok(());
    }
    if let (Expr::StringLiteral(text), Some(DataType::Array(element))) =
        (&*value, types.expression_type(elements))
    {
        if let Some(typed) = typed_literal(text, element.flattened())? {
            // A textual DATE carrier can sort differently from its date,
            // for example at the transition from year 9999 to year 10000.
            *value = if matches!(typed, Expr::StringLiteral(_))
                && stored_text::stored_time_type(&element).is_some()
            {
                cast(typed, *element)
            } else {
                typed
            };
        }
        return Ok(());
    }
    if !matches!(elements, Expr::StringLiteral(_)) {
        return Ok(());
    }
    if let Some(data_type) = types.expression_type(value) {
        let element = data_type.flattened();
        if *element == DataType::Boolean
            || matches!(element, DataType::Uuid | DataType::Bytea)
            || stored_text::follows_session(element)
        {
            let array = DataType::Array(Box::new(element.clone()));
            super::source_bindings::cast_input(elements, &array, types);
        }
    }
    Ok(())
}

/// Reads a constant that a cast gives its type, which PostgreSQL does when it
/// parses the statement.
///
/// # Errors
/// Returns the error of a constant that is no value of the type.
pub(super) fn require_input(expr: &Expr, types: &ResultTypes) -> Result<(), CassieError> {
    let Expr::Cast {
        expr,
        data_type,
        identity,
        ..
    } = expr
    else {
        return Ok(());
    };
    let Expr::StringLiteral(text) = expr.as_ref() else {
        return Ok(());
    };
    if matches!(data_type, DataType::Extended(ExtendedType::Real)) {
        crate::types::extended::real::parse_text(text).map_err(CassieError::TypeInput)?;
    }
    if stored_text::follows_session(data_type) {
        let session = types
            .temporal
            .as_deref()
            .unwrap_or_else(|| crate::types::extended::temporal::default_session());
        if let Some(value) = stored_text::try_stored_text_in(text, data_type, session) {
            value.map_err(CassieError::TypeInput)?;
        }
    }
    crate::sql::literal_inputs::validate_with_controls(expr, data_type, *identity, types.controls())
}

/// The value of a quoted constant that is read as a `boolean`.
///
/// # Errors
///
/// Returns SQLSTATE `22P02` for text that is no `boolean`.
pub(super) fn boolean_literal(text: &str) -> Result<Expr, CassieError> {
    crate::types::boolean::parse_text(text)
        .map(Expr::BoolLiteral)
        .ok_or_else(|| {
            let message = format!("invalid input syntax for type boolean: {text:?}");
            cassie_runtime::DiagnosticError::new("22P02", message).into()
        })
}

/// PostgreSQL compares a `real` column with a list of two or more constants as
/// `real`, but with a single one as `double precision`.
fn type_real_list(value: &Expr, constants: &mut [Expr], types: &ResultTypes) {
    let is_real = types.expression_type(value).is_some_and(|data_type| {
        matches!(
            data_type.flattened(),
            DataType::Extended(ExtendedType::Real)
        )
    });
    let is_number =
        |value: &Expr| matches!(value, Expr::NumericLiteral(_) | Expr::IntegerLiteral(_));
    if is_real && constants.len() > 1 && constants.iter().all(is_number) {
        for constant in constants {
            let number = std::mem::replace(constant, Expr::Null);
            *constant = cast(number, DataType::Extended(ExtendedType::Real));
        }
    }
}

fn cast(expr: Expr, data_type: DataType) -> Expr {
    Expr::Cast {
        expr: Box::new(expr),
        data_type,
        source_type: None,
        identity: CastIdentity::Scalar,
    }
}

/// `text` as a constant of `data_type`, or `None` if it stays a string.
///
/// An integer stays a plain literal so that index bounds still apply; a
/// malformed one keeps its cast and reports `22P02` when it is evaluated. The
/// precision of a column is not part of its type, so no digits are rounded off.
fn typed_literal(text: &str, data_type: &DataType) -> Result<Option<Expr>, CassieError> {
    let typed = |data_type| cast(Expr::StringLiteral(text.to_owned()), data_type);
    Ok(match data_type {
        DataType::Boolean => Some(boolean_literal(text)?),
        DataType::SmallInt | DataType::Int | DataType::BigInt => {
            let input = Expr::StringLiteral(text.to_owned());
            if crate::types::integer::parse(text, integer_width(data_type))
                == Err(crate::types::integer::IntegerInputError::Range)
            {
                require_value(&input, data_type)?;
            }
            Some(
                text.trim()
                    .parse::<i64>()
                    .map_or_else(|_| typed(data_type.clone()), Expr::IntegerLiteral),
            )
        }
        DataType::Extended(ExtendedType::Numeric(_)) => {
            Some(typed(DataType::Extended(ExtendedType::Numeric(None))))
        }
        DataType::Float | DataType::Extended(ExtendedType::Real) => Some(typed(data_type.clone())),
        DataType::Extended(kind) => typed_text(text, untruncated(*kind)),
        DataType::Date | DataType::Time | DataType::Timestamp => {
            let constant = typed_text(text, data_type.clone());
            if constant.is_none() {
                return Err(CassieError::Planner(format!(
                    "invalid {} literal '{text}'",
                    data_type.type_name().to_ascii_uppercase()
                )));
            }
            constant
        }
        DataType::Char { .. } => Some(Expr::StringLiteral(
            crate::types::char_text::canonical_char_text(text).to_owned(),
        )),
        DataType::Uuid | DataType::Bytea => {
            let input = Expr::StringLiteral(text.to_owned());
            require_value(&input, data_type)?;
            canonical_text(text, data_type).map(Expr::StringLiteral)
        }
        _ => None,
    })
}

/// Refuses a constant that is no value of `data_type`. The error keeps its
/// SQLSTATE where the statement of a view wraps it.
fn require_value(input: &Expr, data_type: &DataType) -> Result<(), CassieError> {
    crate::sql::literal_inputs::validate(input, data_type, CastIdentity::Scalar).map_err(|error| {
        let state = error.sql_state();
        match error {
            CassieError::Execution(message) => {
                cassie_runtime::DiagnosticError::new(state, message).into()
            }
            error => error,
        }
    })
}

const fn integer_width(data_type: &DataType) -> crate::types::IntegerWidth {
    match data_type {
        DataType::SmallInt => crate::types::IntegerWidth::I16,
        DataType::Int => crate::types::IntegerWidth::I32,
        _ => crate::types::IntegerWidth::I64,
    }
}

/// A date, time, interval or network constant. One that every session reads the
/// same way becomes the text its type stores, which an index can look up.
/// Another keeps a cast, which reads it as the session that runs the statement
/// does. `None` when `text` is not a value of the type.
fn typed_text(text: &str, data_type: DataType) -> Option<Expr> {
    if let Some(stored) = stored_text::stored_text_in_every_session(text, &data_type) {
        // Text that orders as its values do can be compared as it is.
        let is_text = !matches!(data_type, DataType::Extended(_))
            || matches!(
                data_type,
                DataType::Extended(
                    ExtendedType::TimestampTz { .. }
                        | ExtendedType::TimeTz { .. }
                        | ExtendedType::Interval { .. }
                )
            );
        let literal = Expr::StringLiteral(stored);
        return Some(if is_text {
            literal
        } else {
            cast(literal, data_type)
        });
    }
    stored_text::is_value_in_some_session(text, &data_type)
        .then(|| cast(Expr::StringLiteral(text.to_owned()), data_type))
}

/// A constant takes the type of a column without its length or precision, so
/// nothing is cut off before it is compared.
fn untruncated(kind: ExtendedType) -> DataType {
    DataType::Extended(match kind {
        ExtendedType::Bit { .. } | ExtendedType::VarBit { .. } => {
            ExtendedType::VarBit { length: None }
        }
        ExtendedType::Time { .. } => ExtendedType::Time { precision: None },
        ExtendedType::TimeTz { .. } => ExtendedType::TimeTz { precision: None },
        ExtendedType::Timestamp { .. } => ExtendedType::Timestamp { precision: None },
        ExtendedType::TimestampTz { .. } => ExtendedType::TimestampTz { precision: None },
        ExtendedType::Interval { .. } => ExtendedType::Interval { typmod: -1 },
        kind => kind,
    })
}

/// `text` as a value of a type that is stored as text in one spelling.
fn canonical_text(text: &str, data_type: &DataType) -> Option<String> {
    match data_type {
        DataType::Uuid => crate::types::uuid_text::parse(text).map(|uuid| uuid.to_string()),
        DataType::Bytea => crate::types::bytea_input::canonical(text).ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{typed_literal, DataType, Expr, ExtendedType};

    #[test]
    fn should_spell_temporal_constants_the_way_they_are_stored() {
        // Arrange
        let cases = [
            ("2024-1-1", DataType::Date, "2024-01-01"),
            ("12:00:00.000", DataType::Time, "12:00:00"),
            (
                "2024-01-01 12:00:00",
                DataType::Timestamp,
                "2024-01-01T12:00:00.000000Z",
            ),
        ];

        for (text, data_type, stored) in cases {
            // Act
            let typed = typed_literal(text, &data_type).expect("a value of the type");

            // Assert
            assert!(
                matches!(&typed, Some(Expr::StringLiteral(literal)) if literal == stored),
                "{text} as {data_type:?} became {typed:?}"
            );
        }
    }

    #[test]
    fn should_make_an_integer_of_a_quoted_integer() {
        // Arrange
        let text = " 7";

        // Act
        let typed = typed_literal(text, &DataType::Int).expect("an integer");

        // Assert
        assert!(matches!(typed, Some(Expr::IntegerLiteral(7))));
    }

    #[test]
    fn should_keep_a_quoted_number_for_a_text_column() {
        // Arrange
        let text = "7";

        // Act
        let typed = typed_literal(text, &DataType::Text).expect("text");

        // Assert
        assert!(typed.is_none());
    }

    #[test]
    fn should_not_round_a_constant_to_the_scale_of_a_column() {
        // Arrange
        let typmod = crate::types::extended::numeric::NumericTypmod {
            precision: 10,
            scale: 2,
        };
        let column = DataType::Extended(ExtendedType::Numeric(Some(typmod)));

        // Act
        let typed = typed_literal("12.505", &column).expect("a number");

        // Assert
        assert!(matches!(
            typed,
            Some(Expr::Cast {
                data_type: DataType::Extended(ExtendedType::Numeric(None)),
                ..
            })
        ));
    }
}
