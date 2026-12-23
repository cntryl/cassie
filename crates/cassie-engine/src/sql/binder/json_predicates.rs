use crate::sql::ast::{BinaryOp, Expr, SelectStatement};
use cassie_catalog::CollectionSchema;
use cassie_runtime::CassieError;

pub(super) fn rewrite_select(
    select: &mut SelectStatement,
    fields: &crate::sql::FieldTypeMap,
) -> Result<(), CassieError> {
    super::clauses::try_visit(select, &mut |expression| {
        rewrite(expression, fields);
        Ok(())
    })
}

pub(super) fn rewrite_filter(filter: Option<&mut Expr>, schema: &CollectionSchema) {
    if let Some(filter) = filter {
        let fields = schema
            .fields
            .iter()
            .map(|field| (field.name.clone(), field.data_type.clone()))
            .collect();
        rewrite(filter, &fields);
    }
}

pub(super) fn rewrite(expr: &mut Expr, fields: &crate::sql::FieldTypeMap) {
    *expr = rewritten(expr, fields);
}

fn rewritten(expr: &Expr, fields: &crate::sql::FieldTypeMap) -> Expr {
    let mut expr = expr.map_children(|child| rewritten(child, fields));
    match &mut expr {
        Expr::Binary {
            left,
            op: BinaryOp::Eq | BinaryOp::NotEq,
            right,
        } => {
            if matches!(right.as_ref(), Expr::StringLiteral(_)) {
                cast_column(left, fields);
            }
            if matches!(left.as_ref(), Expr::StringLiteral(_)) {
                cast_column(right, fields);
            }
        }
        Expr::InList { expr, values, .. }
            if values
                .iter()
                .any(|value| matches!(value, Expr::StringLiteral(_))) =>
        {
            cast_column(expr, fields);
        }
        _ => {}
    }
    expr
}

fn cast_column(expr: &mut Expr, fields: &crate::sql::FieldTypeMap) {
    if let Expr::Column(column) = expr {
        if let Some(kind) =
            crate::sql::field_type_for_column(fields, column).filter(|kind| kind.is_json())
        {
            *expr = Expr::Cast {
                expr: Box::new(expr.clone()),
                data_type: kind.clone(),
                source_type: None,
                identity: crate::sql::ast::CastIdentity::Scalar,
            };
        }
    }
}
