use cassie_sql::ast::{BinaryOp, Expr, FunctionCall};

/// Formats an aggregate function as stable, parseable SQL for durable metadata.
///
/// # Errors
/// Returns a diagnostic if the definition cannot be represented as durable SQL.
pub fn canonical_aggregate_expression<A>(function: &FunctionCall<A>) -> Result<String, String> {
    format_function(function)
}

/// Formats a rollup `WHERE` predicate as parseable SQL for durable metadata.
///
/// # Errors
/// Returns a diagnostic if the definition cannot be represented as durable SQL.
pub fn canonical_filter_expression<A>(filter: &Expr<A>) -> Result<String, String> {
    format_expression(filter)
}

fn format_expression<A>(expression: &Expr<A>) -> Result<String, String> {
    match expression {
        Expr::Column(name) if name == "*" => Ok("*".to_string()),
        Expr::Column(name) => Ok(quote_identifier(name)),
        Expr::Param(index) => Ok(format!("${}", index + 1)),
        Expr::NumericLiteral(value) => Ok(value.clone()),
        Expr::StringLiteral(value) => Ok(format!("'{}'", value.replace('\'', "''"))),
        Expr::NumberLiteral(value) => format_float(*value),
        Expr::IntegerLiteral(value) => Ok(value.to_string()),
        Expr::BoolLiteral(value) => Ok(value.to_string()),
        Expr::Null => Ok("NULL".to_string()),
        Expr::Case {
            operand,
            branches,
            else_expr,
        } => format_case(operand.as_deref(), branches, else_expr.as_deref()),
        Expr::Binary { left, op, right } => Ok(format!(
            "({} {} {})",
            format_expression(left)?,
            format_binary_operator(op),
            format_expression(right)?
        )),
        Expr::TruthTest {
            expr,
            truth,
            negated,
        } => Ok(format!(
            "({} {})",
            format_expression(expr)?,
            truth.label(*negated)
        )),
        Expr::IsNull { expr, negated } => Ok(format!(
            "({} IS{} NULL)",
            format_expression(expr)?,
            if *negated { " NOT" } else { "" }
        )),
        Expr::InList {
            expr,
            values,
            negated,
        } => format_in_list(expr, values, *negated),
        Expr::Like {
            expr,
            pattern,
            escape,
            case_insensitive,
        } => format_like(expr, pattern, escape, *case_insensitive),
        Expr::Between {
            expr,
            low,
            high,
            negated,
            symmetric,
        } => Ok(format!(
            "({}{} BETWEEN{} {} AND {})",
            format_expression(expr)?,
            if *negated { " NOT" } else { "" },
            if *symmetric { " SYMMETRIC" } else { "" },
            format_expression(low)?,
            format_expression(high)?
        )),
        Expr::Not { expr } => Ok(format!("(NOT {})", format_expression(expr)?)),
        Expr::RowCompare(comparison) => format_row_comparison(comparison),
        Expr::UnaryNumeric { expr, op } => Ok(format!(
            "({} {})",
            match op {
                cassie_sql::ast::UnaryNumericOp::Minus => "-",
                cassie_sql::ast::UnaryNumericOp::Plus => "+",
                cassie_sql::ast::UnaryNumericOp::Complement => "~",
                cassie_sql::ast::UnaryNumericOp::Absolute => "@",
                cassie_sql::ast::UnaryNumericOp::SquareRoot => "|/",
                cassie_sql::ast::UnaryNumericOp::CubeRoot => "||/",
            },
            format_expression(expr)?
        )),
        Expr::IntegerNegate { expr, .. } => Ok(format!("(-{})", format_expression(expr)?)),
        Expr::Cast {
            expr, data_type, ..
        } => Ok(format!(
            "CAST({} AS {})",
            format_expression(expr)?,
            data_type.type_name()
        )),
        Expr::Collate { expr, collation } => format_collated(expr, collation),
        Expr::ArraySubscript { array, subscripts } => format_array_subscript(array, subscripts),
        Expr::Exists(_) | Expr::Subquery(_) => {
            Err("subquery expressions cannot be stored in rollup aggregates".into())
        }
        Expr::Function(function) => format_function(function),
    }
}

fn format_in_list<A>(expr: &Expr<A>, values: &[Expr<A>], negated: bool) -> Result<String, String> {
    let values = values
        .iter()
        .map(format_expression)
        .collect::<Result<Vec<_>, _>>()?
        .join(", ");
    Ok(format!(
        "({}{} IN ({}))",
        format_expression(expr)?,
        if negated { " NOT" } else { "" },
        values
    ))
}

fn format_array_subscript<A>(
    array: &Expr<A>,
    subscripts: &[cassie_sql::ast::ArraySubscript<A>],
) -> Result<String, String> {
    let mut output = format_expression(array)?;
    for subscript in subscripts {
        match subscript {
            cassie_sql::ast::ArraySubscript::Index(index) => {
                output.push('[');
                output.push_str(&format_expression(index)?);
                output.push(']');
            }
            cassie_sql::ast::ArraySubscript::Slice { lower, upper } => {
                output.push('[');
                if let Some(lower) = lower {
                    output.push_str(&format_expression(lower)?);
                }
                output.push(':');
                if let Some(upper) = upper {
                    output.push_str(&format_expression(upper)?);
                }
                output.push(']');
            }
        }
    }
    Ok(output)
}

fn format_collated<A>(expr: &Expr<A>, collation: &str) -> Result<String, String> {
    Ok(format!(
        "({}) COLLATE {}",
        format_expression(expr)?,
        quote_identifier(collation)
    ))
}

fn format_function<A>(function: &FunctionCall<A>) -> Result<String, String> {
    if function.is_distinct() || function.filter.is_some() || !function.order_by.is_empty() {
        return Err(
            "aggregate modifiers are not supported in incremental rollup definitions".into(),
        );
    }
    let args = function
        .args
        .iter()
        .map(format_expression)
        .collect::<Result<Vec<_>, _>>()?
        .join(", ");
    Ok(format!("{}({args})", function.name.to_ascii_lowercase()))
}

fn format_float(value: f64) -> Result<String, String> {
    if !value.is_finite() {
        return Err("non-finite numeric literals cannot be stored in rollup definitions".into());
    }
    let formatted = value.to_string();
    if formatted.contains(['.', 'e', 'E']) {
        Ok(formatted)
    } else {
        Ok(format!("{formatted}.0"))
    }
}

fn format_case<A>(
    operand: Option<&Expr<A>>,
    branches: &[(Expr<A>, Expr<A>)],
    else_expr: Option<&Expr<A>>,
) -> Result<String, String> {
    let mut sql = String::from("CASE");
    if let Some(operand) = operand {
        sql.push(' ');
        sql.push_str(&format_expression(operand)?);
    }
    for (when, then) in branches {
        sql.push_str(" WHEN ");
        sql.push_str(&format_expression(when)?);
        sql.push_str(" THEN ");
        sql.push_str(&format_expression(then)?);
    }
    if let Some(else_expr) = else_expr {
        sql.push_str(" ELSE ");
        sql.push_str(&format_expression(else_expr)?);
    }
    sql.push_str(" END");
    Ok(sql)
}

fn format_binary_operator(operator: &BinaryOp) -> &'static str {
    match operator {
        BinaryOp::JsonbCompare { comparison } => comparison.symbol(),
        BinaryOp::Eq => "=",
        BinaryOp::IsDistinctFrom => "IS DISTINCT FROM",
        BinaryOp::IsNotDistinctFrom => "IS NOT DISTINCT FROM",
        BinaryOp::NotEq => "<>",
        BinaryOp::Lt => "<",
        BinaryOp::Lte => "<=",
        BinaryOp::Gt => ">",
        BinaryOp::Gte => ">=",
        BinaryOp::And => "AND",
        BinaryOp::Or => "OR",
        BinaryOp::Integer { operation, .. } | BinaryOp::Bitwise { operation } => operation.symbol(),
        BinaryOp::Concat | BinaryOp::ByteaConcat => "||",
        BinaryOp::Add => "+",
        BinaryOp::Sub => "-",
        BinaryOp::Mul => "*",
        BinaryOp::Div => "/",
        BinaryOp::Modulo => "%",
        BinaryOp::Power => "^",
        BinaryOp::JsonbKeyExists => "?",
        BinaryOp::JsonbKeyExistsAny => "?|",
        BinaryOp::JsonbKeyExistsAll => "?&",
        BinaryOp::JsonPathExists => "@?",
        BinaryOp::JsonPathMatch => "@@",
        BinaryOp::JsonbDeletePath => "#-",
        BinaryOp::JsonExtract {
            path: false,
            as_text: false,
            ..
        } => "->",
        BinaryOp::JsonExtract {
            path: false,
            as_text: true,
            ..
        } => "->>",
        BinaryOp::JsonExtract {
            path: true,
            as_text: false,
            ..
        } => "#>",
        BinaryOp::JsonExtract {
            path: true,
            as_text: true,
            ..
        } => "#>>",
        BinaryOp::Like => "LIKE",
        BinaryOp::PgvectorCosine => "<=>",
        BinaryOp::PgvectorL2 => "<->",
        BinaryOp::PgvectorDot => "<#>",
        BinaryOp::Quantified { comparison, .. } => format_binary_operator(comparison),
        BinaryOp::Typed { operator } => match operator {
            cassie_sql::types::extended::TypedOperator::ContainedOrEqual => "<<=",
            cassie_sql::types::extended::TypedOperator::ContainsOrEqual => ">>=",
            _ => "&&",
        },
    }
}

fn quote_identifier(identifier: &str) -> String {
    cassie_sql::column_identifier::ColumnIdentifierPath::parse(identifier).map_or_else(
        |_| format!("\"{}\"", identifier.replace('"', "\"\"")),
        |column| column.canonical_sql(),
    )
}

fn format_row_comparison<A>(
    comparison: &cassie_sql::ast::RowComparison<A>,
) -> Result<String, String> {
    let fields = |fields: &[Expr<A>]| {
        fields
            .iter()
            .map(format_expression)
            .collect::<Result<Vec<_>, _>>()
            .map(|fields| fields.join(", "))
    };
    let op = match comparison.op {
        cassie_sql::ast::RowComparisonOp::Eq => "=",
        cassie_sql::ast::RowComparisonOp::NotEq => "<>",
        cassie_sql::ast::RowComparisonOp::Lt => "<",
        cassie_sql::ast::RowComparisonOp::Lte => "<=",
        cassie_sql::ast::RowComparisonOp::Gt => ">",
        cassie_sql::ast::RowComparisonOp::Gte => ">=",
        cassie_sql::ast::RowComparisonOp::IsDistinctFrom => "IS DISTINCT FROM",
        cassie_sql::ast::RowComparisonOp::IsNotDistinctFrom => "IS NOT DISTINCT FROM",
    };
    Ok(format!(
        "(ROW({}) {op} ROW({}))",
        fields(&comparison.left)?,
        fields(&comparison.right)?
    ))
}

fn format_like<A>(
    expr: &Expr<A>,
    pattern: &Expr<A>,
    escape: &Expr<A>,
    case_insensitive: bool,
) -> Result<String, String> {
    Ok(format!(
        "({} {} {} ESCAPE {})",
        format_expression(expr)?,
        if case_insensitive { "ILIKE" } else { "LIKE" },
        format_expression(pattern)?,
        format_expression(escape)?
    ))
}

#[cfg(test)]
mod tests {
    use cassie_sql::ast::Expr;

    use super::canonical_aggregate_expression;

    #[test]
    fn should_round_trip_arithmetic_aggregate_expression_as_sql() {
        // Arrange
        let Expr::Function(function) = cassie_sql::parser::parse_expression("MAX(amount * 10)")
            .expect("parse source expression")
        else {
            panic!("aggregate expression should parse as a function")
        };

        // Act
        let canonical = canonical_aggregate_expression(&function).expect("format expression");
        let reparsed =
            cassie_sql::parser::parse_expression(&canonical).expect("parse canonical SQL");

        // Assert
        assert_eq!(canonical, "max((\"amount\" * 10))");
        assert!(Expr::Function(function).structurally_eq(&reparsed));
    }

    #[test]
    fn should_round_trip_supported_aggregate_expression_forms_as_sql() {
        // Arrange
        let expressions = [
            "MAX(COALESCE(amount, 0) + 2.5)",
            "MAX(CASE WHEN tenant = 'O''Reilly' THEN amount ELSE 0 END)",
            "MAX(CAST(amount AS FLOAT))",
            "MAX(amount BETWEEN 1 AND 5)",
            "MAX(amount BETWEEN SYMMETRIC 5 AND 1)",
            "MAX(amount NOT BETWEEN SYMMETRIC 5 AND 1)",
            "MAX(amount IS NOT NULL)",
            "MAX(amount IN (1, 2))",
            "MAX(amount NOT IN (1, 2))",
            "MAX(NOT (amount = 0))",
            "MAX(amount = 1 AND tenant LIKE 'O''Reilly%')",
            "MAX(1.25e2)",
            "MAX(TRUE)",
            "MAX(NULL)",
            "MAX(\"odd\"\"name\")",
            "MAX($1)",
        ];

        // Act
        let round_tripped = expressions
            .iter()
            .map(|source| {
                let Expr::Function(function) =
                    cassie_sql::parser::parse_expression(source).expect("parse source expression")
                else {
                    panic!("aggregate expression should parse as a function")
                };
                let canonical =
                    canonical_aggregate_expression(&function).expect("format expression");
                let reparsed =
                    cassie_sql::parser::parse_expression(&canonical).expect("parse canonical SQL");
                (source, canonical, Expr::Function(function), reparsed)
            })
            .collect::<Vec<_>>();

        // Assert
        for (source, canonical, original, reparsed) in round_tripped {
            assert!(
                original.structurally_eq(&reparsed),
                "canonical expression {canonical:?} did not preserve source {source:?}: {original:?} != {reparsed:?}"
            );
        }
    }
    #[test]
    fn should_round_trip_negative_unary_math_given_aggregate_when_canonical_sql_is_parsed() {
        // Arrange
        let sources = ["MAX(||/ -8.0)", "MAX(|/ -0.0)", "MAX(@ -7)", "MAX(~ -1)"];
        // Act
        let results = sources.map(|source| {
            let original = cassie_sql::parser::parse_expression(source).expect("source");
            let Expr::Function(function) = &original else {
                panic!("aggregate");
            };
            let canonical = canonical_aggregate_expression(function).expect("canonical SQL");
            let reparsed = cassie_sql::parser::parse_expression(&canonical);
            (original, canonical, reparsed)
        });
        // Assert
        for (original, canonical, reparsed) in results {
            assert!(original
                .structurally_eq(&reparsed.unwrap_or_else(|error| panic!("{canonical}: {error}"))));
        }
    }
    #[test]
    fn should_round_trip_truth_predicates_given_aggregate_when_canonical_sql_is_parsed() {
        // Arrange
        let sources = [
            "BOOL_OR(flag IS TRUE)",
            "BOOL_AND(flag IS NOT FALSE)",
            "COUNT(flag IS UNKNOWN)",
            "COUNT(flag IS NOT UNKNOWN)",
        ];
        // Act
        let results = sources.map(|source| {
            let original = cassie_sql::parser::parse_expression(source).expect("source");
            let Expr::Function(function) = &original else {
                panic!("aggregate");
            };
            let canonical = canonical_aggregate_expression(function).expect("canonical SQL");
            let reparsed =
                cassie_sql::parser::parse_expression(&canonical).expect("parse canonical SQL");
            (original, reparsed)
        });
        // Assert
        assert!(results
            .iter()
            .all(|(original, reparsed)| original.structurally_eq(reparsed)));
    }
    #[test]
    fn should_round_trip_qualified_operators_given_aggregate_when_builtin_precedence_is_rendered() {
        // Arrange
        let sources = [
            "MAX(amount OPERATOR(pg_catalog.*) 3 + 4)",
            "MAX(OPERATOR(pg_catalog.-) amount + 3)",
            "MAX(OPERATOR(pg_catalog.~) (amount | 2))",
            "MAX(payload OPERATOR(pg_catalog.||) '\\x01'::BYTEA)",
        ];
        // Act
        let results = sources.map(|source| {
            let original = cassie_sql::parser::parse_expression(source).expect("qualified source");
            let Expr::Function(function) = &original else {
                panic!("aggregate")
            };
            let canonical = canonical_aggregate_expression(function).expect("canonical SQL");
            let reparsed = cassie_sql::parser::parse_expression(&canonical).expect("reparse");
            (original, canonical, reparsed)
        });
        // Assert
        for (original, canonical, reparsed) in results {
            assert!(original.structurally_eq(&reparsed), "{canonical}");
        }
    }
}
