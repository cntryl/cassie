//! Comparisons of two number types that PostgreSQL makes as float8.

use super::coalesce_results::ResultTypes;
use crate::catalog::Catalog;
use crate::sql::ast::Expr;
use crate::sql::numeric_comparison::NumericComparisonDomain;
use crate::types::extended::ExtendedType;
use crate::types::DataType;

pub(super) fn coerce(left: &mut Expr, right: &mut Expr, types: &ResultTypes, catalog: &Catalog) {
    let (Some(left_type), Some(right_type)) =
        (types.expression_type(left), types.expression_type(right))
    else {
        return;
    };
    // PostgreSQL has no operator of its own for these pairs of columns, and a join
    // would look up a number of one kind among those of the other.
    let needs_float8 =
        compares_as_float8(&left_type, &right_type) || compares_as_float8(&right_type, &left_type);
    if needs_float8 && matches!((&*left, &*right), (Expr::Column(_), Expr::Column(_))) {
        carry_as_float(left, right);
        return;
    }
    // Carrier metadata alone cannot establish a PostgreSQL float8 signature.
    if (left_type == DataType::Float && !types.proven_float8(left, catalog))
        || (right_type == DataType::Float && !types.proven_float8(right, catalog))
    {
        return;
    }

    if NumericComparisonDomain::resolve(&left_type, &right_type) == NumericComparisonDomain::Float8
    {
        carry_as_float(left, right);
    }
}

fn carry_as_float(left: &mut Expr, right: &mut Expr) {
    for side in [left, right] {
        *side = cassie_binder::conditional::float_carrier(std::mem::replace(side, Expr::Null));
    }
}

fn compares_as_float8(float: &DataType, other: &DataType) -> bool {
    let is_numeric = matches!(other, DataType::Extended(ExtendedType::Numeric(_)));
    match float {
        DataType::Float => is_numeric,
        DataType::Extended(ExtendedType::Real) => {
            is_numeric
                || matches!(
                    other,
                    DataType::SmallInt | DataType::Int | DataType::BigInt | DataType::Float
                )
        }
        _ => false,
    }
}
