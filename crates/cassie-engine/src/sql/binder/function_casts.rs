//! Resolve type-function notation without hiding exact catalog routine signatures.
use super::{coalesce_results::ResultTypes, DataType, Expr, FunctionCall, SelectItem};
use crate::sql::ast::CastIdentity;
use crate::sql::functions::primitive_casts;
use cassie_runtime::CassieError;

pub(super) fn lower(
    function: &mut FunctionCall,
    types: &ResultTypes,
) -> Result<Option<Expr>, CassieError> {
    if let Some(typed) = super::graph_key_part::lower(function, types)? {
        return Ok(Some(typed));
    }
    if let Some(null_if) = super::typed_constants::null_if_blank_padded(function, types) {
        return Ok(Some(null_if));
    }
    if let Some(type_of) = lower_type_of(function, types) {
        return Ok(Some(type_of));
    }
    let Some(target) = primitive_casts::candidate(function) else {
        return Ok(None);
    };
    let argument = &function.args[0];
    let unknown = primitive_casts::unknown_literal(argument);
    if !unknown {
        if let Expr::Param(index) = argument {
            if matches!(
                types.parameter_types().get(*index).copied(),
                None | Some(0 | 705)
            ) {
                return Ok(None);
            }
        }
        let Some(source) = types.expression_type(argument) else {
            return Ok(None);
        };
        if types
            .declared_function(&function.name)
            .is_some_and(|metadata| {
                metadata.args.len() == 1 && metadata.args[0].data_type == source
            })
        {
            return Ok(None);
        }
        if matches!(
            source,
            DataType::Array(_) | DataType::Json | DataType::Jsonb | DataType::Vector(_)
        ) {
            return Err(CassieError::Unsupported(
                "array, JSON and vector type-function conversions remain pending under #807/#809/#793".into(),
            ));
        }
        if crate::sql::functions::has_unselected_numeric(argument) {
            return Err(CassieError::Unsupported(
                "NUMERIC type-function conversions remain pending under #793/#812".into(),
            ));
        }
    }
    Ok(Some(Expr::Cast {
        expr: Box::new(function.args.pop().expect("one admitted cast argument")),
        data_type: target.data_type,
        source_type: None,
        identity: CastIdentity::Scalar,
    }))
}

fn is_type_of(function: &FunctionCall) -> bool {
    let name = &function.name;
    let local = name.strip_prefix("pg_catalog.").unwrap_or(name);
    local.eq_ignore_ascii_case("pg_typeof") && function.args.len() == 1
}

/// Whether `expr` calls `pg_typeof`.
pub(super) fn reads_type(expr: &Expr) -> bool {
    expr.any_descendant_or_self(
        &mut |expr| matches!(expr, Expr::Function(function) if is_type_of(function)),
    )
}

/// Whether `item` calls `pg_typeof`.
pub(super) fn item_reads_type(item: &SelectItem) -> bool {
    match item {
        SelectItem::Expr { expr, .. } => reads_type(expr),
        SelectItem::Function { function, .. } => {
            is_type_of(function) || function.expressions().any(reads_type)
        }
        _ => false,
    }
}

/// Resolves each `pg_typeof` in `expr`.
pub(super) fn lower_types(expr: &mut Expr, types: &ResultTypes) -> Result<(), CassieError> {
    if let Expr::Function(function) = expr {
        if let Some(type_of) = lower_type_of(function, types) {
            *expr = type_of;
            return Ok(());
        }
    }
    expr.try_visit_children_mut(|child| lower_types(child, types))
}

/// Resolves each `pg_typeof` in `item`.
pub(super) fn lower_item_types(
    item: &mut SelectItem,
    types: &ResultTypes,
) -> Result<(), CassieError> {
    match item {
        SelectItem::Expr { expr, .. } => lower_types(expr, types),
        SelectItem::Function { function, .. } if is_type_of(function) => lower_item(item, types),
        SelectItem::Function { function, .. } => {
            for argument in function.expressions_mut() {
                lower_types(argument, types)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// `pg_typeof(x)` is the `regtype` of the argument's resolved type, known
/// at bind time; an untyped literal or NULL is `unknown`.
fn lower_type_of(function: &FunctionCall, types: &ResultTypes) -> Option<Expr> {
    if !is_type_of(function) {
        return None;
    }
    let argument = &function.args[0];
    let oid = if primitive_casts::unknown_literal(argument) || matches!(argument, Expr::Null) {
        705
    } else if let Expr::Param(index) = argument {
        let Some(oid) = types.parameter_types().get(*index).copied() else {
            // The first binding pass has no Parse OIDs yet. Keep pg_typeof($n)
            // intact so the OID-aware pass can distinguish a declared type
            // from an unknown parameter instead of freezing it as UNKNOWN.
            return None;
        };
        if matches!(oid, 0 | 705) {
            705
        } else {
            i64::from(oid)
        }
    } else {
        let data_type = types.expression_type(argument)?;
        let internal_char = matches!(argument, Expr::Column(name)
            if crate::sql::ColumnIdentifierPath::parse(name).is_ok_and(|column|
                types.internal_char_columns.contains(&column.final_name())
                    || types.joined_char_references.contains(&column.namespace_key())));
        let percentile_id = match argument {
            Expr::Function(percentile) => crate::sql::functions::function(&percentile.name)
                .map(|metadata| metadata.id)
                .filter(|id| {
                    matches!(
                        id,
                        crate::sql::functions::FunctionId::PercentileCont
                            | crate::sql::functions::FunctionId::PercentileDisc
                    )
                }),
            Expr::Column(_) => types.percentile_function_for_column(argument),
            _ => None,
        };
        let percentile_array_oid = match (&data_type, percentile_id) {
            (DataType::Array(element), Some(_)) => u32::try_from(element.type_oid())
                .ok()
                .and_then(cassie_catalog::builtin_identity::builtin_array_oid)
                .map(i64::from),
            _ => None,
        };
        if let Some(domain) = types.declared_domain(argument) {
            i64::from(domain.oid)
        } else if internal_char {
            18
        } else {
            percentile_array_oid.unwrap_or_else(|| data_type.type_oid())
        }
    };
    let mut oid = Expr::IntegerLiteral(oid);
    if crate::sql::functions::contains_aggregate(argument) {
        // The aggregate still makes one row of the rows it reads.
        let computed = Expr::IsNull {
            expr: Box::new(argument.clone()),
            negated: false,
        };
        oid = Expr::Case {
            operand: None,
            branches: vec![(computed, oid.clone())],
            else_expr: Some(Box::new(oid)),
        };
    }
    Some(Expr::Cast {
        expr: Box::new(oid),
        data_type: DataType::ObjectId(crate::types::ObjectIdKind::RegType),
        source_type: Some(DataType::BigInt),
        identity: CastIdentity::Scalar,
    })
}

pub(super) fn lower_expression(
    expression: &mut Expr,
    types: &ResultTypes,
) -> Result<(), CassieError> {
    if let Expr::Function(function) = expression {
        if let Some(cast) = lower(function, types)? {
            *expression = cast;
        }
    }
    Ok(())
}

pub(super) fn lower_item(item: &mut SelectItem, types: &ResultTypes) -> Result<(), CassieError> {
    let SelectItem::Function { function, alias } = item else {
        return Ok(());
    };
    if let Some(expr) = lower(function, types)? {
        let alias = alias.take().or_else(|| {
            Some(
                function
                    .name
                    .rsplit('.')
                    .next()
                    .unwrap_or(&function.name)
                    .to_ascii_lowercase(),
            )
        });
        *item = SelectItem::Expr { expr, alias };
    }
    Ok(())
}
