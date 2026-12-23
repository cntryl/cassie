//! Every type of a column, every kind of expression and every operator has a
//! case that compares an index with a query.

use super::cases::{Case, DOCUMENTS, ELEMENTS, KINDS, OPERATORS, TYPES};
use cassie::sql::ast::{BinaryOp, Expr};
use cassie::types::extended::ExtendedType;
use cassie::types::DataType;

/// The case of each variant. A new variant does not compile until it is listed
/// with a case, or as one that an index cannot have.
macro_rules! case_of_each {
    ($kind:ty, not in an index: [$($never:pat),*], $($variant:pat => $case:literal,)+) => {{
        let _ = |value: &$kind| match value {
            $($never)|* | $($variant)|+ => (),
        };
        [$($case),+]
    }};
}

/// The columns or expressions that no case in `tables` has.
fn without_a_case<'a>(
    listed: &[&'a str],
    tables: &[&[Case]],
    text: impl Fn(&Case) -> &'static str,
) -> Vec<&'a str> {
    let mut missing = listed.to_vec();
    missing.retain(|listed| !tables.iter().any(|cases| has_case(cases, listed, &text)));
    missing
}

fn has_case(cases: &[Case], listed: &str, text: impl Fn(&Case) -> &'static str) -> bool {
    cases.iter().any(|case| text(case) == listed)
}

#[test]
fn should_have_a_case_for_every_type_of_a_column() {
    // Arrange
    let types = case_of_each!(DataType,
        not in an index: [DataType::Null],
        DataType::SmallInt => "v SMALLINT",
        DataType::Int => "v INT",
        DataType::BigInt => "v BIGINT",
        DataType::Float => "v DOUBLE PRECISION",
        DataType::Boolean => "v BOOLEAN",
        DataType::Name => "v NAME",
        DataType::Text => "v TEXT",
        DataType::Char { .. } => "v CHAR(4)",
        DataType::Varchar { .. } => "v VARCHAR(10)",
        DataType::Uuid => "v UUID",
        DataType::Bytea => "v BYTEA",
        DataType::Date => "v DATE",
        DataType::Time => "v TIME",
        DataType::Timestamp => "v TIMESTAMP",
        DataType::Vector(_) => "v VECTOR(2)",
        DataType::Json => "v JSON",
        DataType::Jsonb => "v JSONB",
        DataType::JsonPath => "v JSONPATH",
        DataType::Array(_) => "v TEXT[]",
        DataType::Composite(_) => "v pair",
        DataType::Domain(_) => "v amount",
        DataType::Enum(_) => "v mood",
        DataType::ObjectId(_) => "v OID",
        DataType::Extended(_) => "v NUMERIC",
    );
    let extended = case_of_each!(ExtendedType,
        // A column of this type is a `DataType::Date`.
        not in an index: [ExtendedType::Date],
        ExtendedType::Real => "v REAL",
        ExtendedType::Numeric(_) => "v NUMERIC",
        ExtendedType::Inet => "v INET",
        ExtendedType::Cidr => "v CIDR",
        ExtendedType::Macaddr => "v MACADDR",
        ExtendedType::Macaddr8 => "v MACADDR8",
        ExtendedType::PgLsn => "v PG_LSN",
        ExtendedType::Bit { .. } => "v BIT(4)",
        ExtendedType::VarBit { .. } => "v VARBIT",
        ExtendedType::Time { .. } => "v TIME(0)",
        ExtendedType::TimeTz { .. } => "v TIMETZ",
        ExtendedType::Timestamp { .. } => "v TIMESTAMP(0)",
        ExtendedType::TimestampTz { .. } => "v TIMESTAMPTZ(0)",
        ExtendedType::Interval { .. } => "v INTERVAL",
    );

    // Act
    let missing = [types.as_slice(), &extended]
        .map(|listed| without_a_case(listed, &[TYPES], |case| case.columns));

    // Assert
    assert_eq!(missing, [Vec::<&str>::new(), Vec::new()]);
}

#[test]
fn should_have_a_case_for_every_kind_of_expression() {
    // Arrange
    let expressions = case_of_each!(Expr,
        not in an index: [Expr::Param(_), Expr::Exists(_), Expr::Subquery(_)],
        Expr::Column(_) => "lower(v)",
        Expr::StringLiteral(_) => "v || '!'",
        Expr::NumberLiteral(_) => "v * 1.5",
        Expr::IntegerLiteral(_) => "v * 2",
        Expr::NumericLiteral(_) => "v > 9223372036854775808",
        Expr::BoolLiteral(_) => "coalesce(v, false)",
        Expr::Null => "CASE WHEN v > 9 THEN NULL ELSE v END",
        Expr::Case { .. } => "CASE v WHEN 1.0 THEN 'one' ELSE 'more' END",
        Expr::Binary { .. } => "v < w",
        Expr::TruthTest { .. } => "v IS TRUE",
        Expr::IsNull { .. } => "v IS NULL",
        Expr::InList { .. } => "v IN (1.0, 2)",
        Expr::Like { .. } => "v LIKE 'a!%%' ESCAPE '!'",
        Expr::Between { .. } => "v BETWEEN 1 AND 5",
        Expr::Not { .. } => "NOT v",
        Expr::Cast { .. } => "v::text",
        Expr::Collate { .. } => "v COLLATE \"C\"",
        Expr::ArraySubscript { .. } => "v[1]",
        Expr::UnaryNumeric { .. } => "~v",
        Expr::IntegerNegate { .. } => "-v",
        Expr::RowCompare(_) => "(v, w) < (9, 2)",
        Expr::Function(_) => "abs(v)",
    );
    let operators = case_of_each!(BinaryOp,
        not in an index: [],
        BinaryOp::Eq => "v = '2024-1-31'",
        BinaryOp::NotEq => "v <> 1.0",
        BinaryOp::IsDistinctFrom => "v IS DISTINCT FROM 1.0",
        BinaryOp::IsNotDistinctFrom => "v IS NOT DISTINCT FROM 1.0",
        BinaryOp::Lt => "v < w",
        BinaryOp::Lte => "v <= 9",
        BinaryOp::Gt => "v > 'sad'",
        BinaryOp::Gte => "v >= 9",
        BinaryOp::And => "v > 5 AND w > 5",
        BinaryOp::Or => "v = 1.0 OR w = 1.0",
        BinaryOp::Concat => "v || '!'",
        BinaryOp::ByteaConcat => "v || '\\x01'::bytea",
        BinaryOp::Add => "v + 1",
        BinaryOp::Sub => "v - 1",
        BinaryOp::Mul => "v * w",
        BinaryOp::Div => "v / 2",
        BinaryOp::Bitwise { .. } => "v & 1",
        BinaryOp::Modulo => "v % 2",
        BinaryOp::Power => "v ^ 2",
        BinaryOp::JsonbKeyExists => "v ? 'a'",
        BinaryOp::JsonbKeyExistsAny => "v ?| ARRAY['a', 'b']",
        BinaryOp::JsonbKeyExistsAll => "v ?& ARRAY['a', 'b']",
        BinaryOp::JsonPathExists => "v @? '$.a'",
        BinaryOp::JsonPathMatch => "v @@ '$.a == 1'",
        BinaryOp::JsonbDeletePath => "v #- '{a}'",
        BinaryOp::JsonExtract { .. } => "v #>> '{a,b}'",
        BinaryOp::JsonbCompare { .. } => "v < '{\"a\":2}'",
        BinaryOp::Integer { .. } => "v << 1",
        BinaryOp::Like => "v LIKE 'a%'",
        BinaryOp::PgvectorCosine => "v <=> '[1,0]'",
        BinaryOp::PgvectorL2 => "v <-> '[1,2]'",
        BinaryOp::PgvectorDot => "v <#> '[1,2]'",
        BinaryOp::Typed { .. } => "v <<= '10.0.0.0/8'",
        BinaryOp::Quantified { .. } => "v = ANY (ARRAY[1.0, 2.0])",
    );
    let tables = [TYPES, ELEMENTS, KINDS, OPERATORS, DOCUMENTS];

    // Act
    let missing = [expressions.as_slice(), &operators]
        .map(|listed| without_a_case(listed, &tables, |case| case.expression));

    // Assert
    assert_eq!(missing, [Vec::<&str>::new(), Vec::new()]);
}
