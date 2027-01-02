use super::{
    build_exists_logical_plan_with_fields, exists_binding, exists_predicate, predicates, BatchRow,
    Cassie, CassieSession, CteContext, ExistsResolutionContext, Expr, ExprResolution, FunctionMeta,
    HashMap, LogicalPlan, QueryError, Value,
};
use crate::types::row_identity::LEGACY_ID_COLUMN;
use crate::types::ColumnName;
use cassie_runtime::controls::QueryExecutionControls;
pub(in crate::executor::execution) fn resolve_statement_exists(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    expr: &Expr,
    user_functions: &HashMap<String, FunctionMeta>,
    params: &[Value],
    controls: &QueryExecutionControls,
) -> Result<Expr, QueryError> {
    let cte_context = CteContext::new();
    resolve_exists_expr(
        &ExistsResolutionContext {
            cassie,
            session,
            binding_context: None,
            cte_context: &cte_context,
            user_functions,
            params,
            parameter_type_oids: &[],
            controls,
            outer_row: None,
            subqueries: None,
        },
        expr,
    )
}

pub(in crate::executor::execution) fn resolve_exists_expr(
    context: &ExistsResolutionContext<'_>,
    expr: &Expr,
) -> ExprResolution {
    match expr {
        Expr::Case {
            operand,
            branches,
            else_expr,
        } => {
            let operand = operand
                .as_ref()
                .map(|expr| resolve_exists_expr(context, expr).map(Box::new))
                .transpose()?;
            let mut resolved_branches = Vec::with_capacity(branches.len());
            for (when, then) in branches {
                resolved_branches.push((
                    resolve_exists_expr(context, when)?,
                    resolve_exists_expr(context, then)?,
                ));
            }
            let else_expr = else_expr
                .as_ref()
                .map(|expr| resolve_exists_expr(context, expr).map(Box::new))
                .transpose()?;
            Ok(Expr::Case {
                operand,
                branches: resolved_branches,
                else_expr,
            })
        }
        Expr::RowCompare(comparison) => resolve_row_exists_expr(context, comparison),
        Expr::Binary { left, op, right } => resolve_binary_exists_expr(context, left, op, right),
        Expr::TruthTest {
            expr,
            truth,
            negated,
        } => Ok(Expr::TruthTest {
            expr: Box::new(resolve_exists_expr(context, expr)?),
            truth: *truth,
            negated: *negated,
        }),
        Expr::IsNull { expr, negated } => resolve_is_null_exists_expr(context, expr, *negated),
        Expr::InList {
            expr,
            values,
            negated,
        } => resolve_in_list_exists_expr(context, expr, values, *negated),
        Expr::Between {
            expr,
            low,
            high,
            negated,
            symmetric,
        } => predicates::between(context, expr, low, high, *negated, *symmetric),
        Expr::Like {
            expr,
            pattern,
            escape,
            case_insensitive,
        } => predicates::like(context, expr, pattern, escape, *case_insensitive),
        Expr::Not { expr } => resolve_not_exists_expr(context, expr),
        Expr::UnaryNumeric { expr, op } => Ok(Expr::UnaryNumeric {
            expr: Box::new(resolve_exists_expr(context, expr)?),
            op: *op,
        }),
        Expr::IntegerNegate { expr, width } => Ok(Expr::IntegerNegate {
            expr: Box::new(resolve_exists_expr(context, expr)?),
            width: *width,
        }),
        Expr::Cast {
            expr,
            data_type,
            source_type,
            identity,
        } => resolve_cast_exists_expr(context, expr, data_type, source_type.as_ref(), *identity),
        Expr::Collate { expr, collation } => Ok(Expr::Collate {
            expr: Box::new(resolve_exists_expr(context, expr)?),
            collation: collation.clone(),
        }),
        Expr::ArraySubscript { array, subscripts } => {
            resolve_subscript_exists_expr(context, array, subscripts)
        }
        Expr::Exists(statement) => exists_predicate::execute(context, statement),
        Expr::Subquery(subquery) => super::super::subquery_eval::resolve(context, subquery),
        Expr::Column(_)
        | Expr::Param(_)
        | Expr::StringLiteral(_)
        | Expr::NumberLiteral(_)
        | Expr::IntegerLiteral(_)
        | Expr::NumericLiteral(_)
        | Expr::BoolLiteral(_)
        | Expr::Null => Ok(expr.clone()),
        Expr::Function(function) => {
            let mut function = function.clone();
            for argument in function.expressions_mut() {
                *argument = resolve_exists_expr(context, argument)?;
            }
            Ok(Expr::Function(function))
        }
    }
}

pub(in crate::executor::execution) fn resolve_exists_expr_with_local_args(
    context: &ExistsResolutionContext<'_>,
    expr: &Expr,
    local_args: Option<&HashMap<String, Value>>,
) -> ExprResolution {
    let Some(local_args) = local_args else {
        return resolve_exists_expr(context, expr);
    };
    context.controls.check_interruption()?;
    let body_context = exists_binding_context(context).for_function_body();
    // A name in a subquery of the body means what it means in one of a query,
    // and after every column the argument of that name.
    let argument = local_args.get(LEGACY_ID_COLUMN);
    let mut expr = expr.clone();
    crate::sql::binder::qualify_function_body(
        &mut expr,
        &context.cassie.catalog,
        &body_context,
        argument.is_some(),
    )?;
    let fields = local_args
        .iter()
        .map(|(name, value)| (name.as_str(), name.capacity(), value))
        .chain(argument.map(|value| {
            let name: &str = crate::sql::binder::ARGUMENT_ID;
            (name, name.len(), value)
        }));
    let count = local_args.len() + usize::from(argument.is_some());
    let (entries_bytes, names_bytes, values_bytes) = fields.clone().try_fold(
        (0_usize, 0_usize, 0_usize),
        |(entries, names, values), (_, name_bytes, value)| {
            Ok::<_, QueryError>((
                cassie_runtime::memory::retained::add(
                    entries,
                    std::mem::size_of::<(ColumnName, Value)>(),
                )?,
                cassie_runtime::memory::retained::add(names, name_bytes)?,
                cassie_runtime::memory::retained::add(
                    values,
                    cassie_runtime::memory::retained::value_clone_bytes(value)?,
                )?,
            ))
        },
    )?;
    let memory_bytes = cassie_runtime::memory::retained::add(
        cassie_runtime::memory::retained::add(
            std::mem::size_of::<BatchRow>(),
            cassie_runtime::memory::retained::add(
                entries_bytes,
                cassie_runtime::memory::retained::hash_table_bytes::<(String, usize)>(count)?,
            )?,
        )?,
        cassie_runtime::memory::retained::add(
            cassie_runtime::memory::retained::mul(names_bytes, 2)?,
            values_bytes,
        )?,
    )?;
    let memory = std::sync::Arc::new(context.controls.reserve_query_memory(memory_bytes)?);
    let row = BatchRow::new(
        fields
            .map(|(name, _, value)| (name.into(), value.clone()))
            .collect(),
    )
    .with_query_memory(Some(memory));
    // A function body reads tables, views and its arguments. The `WITH` queries
    // of the statement that calls it are not among them.
    let no_ctes = CteContext::new();
    let scoped = ExistsResolutionContext {
        binding_context: context.binding_context.map(|_| &body_context),
        cte_context: &no_ctes,
        outer_row: Some(&row),
        subqueries: None,
        ..*context
    };
    resolve_exists_expr(&scoped, &expr)
}

fn resolve_subscript_exists_expr(
    context: &ExistsResolutionContext<'_>,
    array: &Expr,
    subscripts: &[crate::sql::ast::ArraySubscript],
) -> ExprResolution {
    Ok(Expr::ArraySubscript {
        array: Box::new(resolve_exists_expr(context, array)?),
        subscripts: subscripts
            .iter()
            .map(
                |subscript| -> Result<crate::sql::ast::ArraySubscript, QueryError> {
                    match subscript {
                        crate::sql::ast::ArraySubscript::Index(index) => {
                            Ok(crate::sql::ast::ArraySubscript::Index(resolve_exists_expr(
                                context, index,
                            )?))
                        }
                        crate::sql::ast::ArraySubscript::Slice { lower, upper } => {
                            Ok(crate::sql::ast::ArraySubscript::Slice {
                                lower: lower
                                    .as_ref()
                                    .map(|bound| resolve_exists_expr(context, bound))
                                    .transpose()?,
                                upper: upper
                                    .as_ref()
                                    .map(|bound| resolve_exists_expr(context, bound))
                                    .transpose()?,
                            })
                        }
                    }
                },
            )
            .collect::<Result<_, _>>()?,
    })
}

fn resolve_row_exists_expr(
    context: &ExistsResolutionContext<'_>,
    comparison: &crate::sql::ast::RowComparison,
) -> ExprResolution {
    Ok(Expr::RowCompare(Box::new(crate::sql::ast::RowComparison {
        left: comparison
            .left
            .iter()
            .map(|field| resolve_exists_expr(context, field))
            .collect::<Result<_, _>>()?,
        op: comparison.op,
        right: comparison
            .right
            .iter()
            .map(|field| resolve_exists_expr(context, field))
            .collect::<Result<_, _>>()?,
    })))
}

fn resolve_binary_exists_expr(
    context: &ExistsResolutionContext<'_>,
    left: &Expr,
    op: &crate::sql::ast::BinaryOp,
    right: &Expr,
) -> ExprResolution {
    Ok(Expr::Binary {
        left: Box::new(resolve_exists_expr(context, left)?),
        op: op.clone(),
        right: Box::new(resolve_exists_expr(context, right)?),
    })
}

fn resolve_is_null_exists_expr(
    context: &ExistsResolutionContext<'_>,
    expr: &Expr,
    negated: bool,
) -> ExprResolution {
    Ok(Expr::IsNull {
        expr: Box::new(resolve_exists_expr(context, expr)?),
        negated,
    })
}

fn resolve_in_list_exists_expr(
    context: &ExistsResolutionContext<'_>,
    expr: &Expr,
    values: &[Expr],
    negated: bool,
) -> ExprResolution {
    let expr = resolve_exists_expr(context, expr)?;
    let mut resolved_values = Vec::with_capacity(values.len());
    for value in values {
        resolved_values.push(resolve_exists_expr(context, value)?);
    }
    Ok(Expr::InList {
        expr: Box::new(expr),
        values: resolved_values,
        negated,
    })
}

fn resolve_not_exists_expr(context: &ExistsResolutionContext<'_>, expr: &Expr) -> ExprResolution {
    Ok(Expr::Not {
        expr: Box::new(resolve_exists_expr(context, expr)?),
    })
}

fn resolve_cast_exists_expr(
    context: &ExistsResolutionContext<'_>,
    expr: &Expr,
    data_type: &crate::types::DataType,
    source_type: Option<&crate::types::DataType>,
    identity: crate::sql::ast::CastIdentity,
) -> ExprResolution {
    Ok(Expr::Cast {
        expr: Box::new(resolve_exists_expr(context, expr)?),
        data_type: data_type.clone(),
        source_type: source_type.cloned(),
        identity,
    })
}

pub(in crate::executor::execution) fn build_exists_logical_plan(
    context: &ExistsResolutionContext<'_>,
    statement: &crate::sql::ast::ParsedStatement,
) -> Result<LogicalPlan, QueryError> {
    let (outer_fields, _field_memory) = exists_binding::outer_fields(context)?;
    build_exists_logical_plan_with_fields(context, statement, &outer_fields)
}

pub(in crate::executor::execution) fn statement_binding_context(
    cassie: &Cassie,
    session: Option<&CassieSession>,
) -> cassie_binder::BindingContext {
    let database = session
        .and_then(CassieSession::current_database)
        .unwrap_or(cassie.default_database.as_str())
        .to_string();
    let search_path = session.map_or_else(
        || vec![crate::catalog::DEFAULT_SCHEMA.to_string()],
        |session| cassie.binding_search_path(session),
    );
    let context = if cassie.database_catalog_enforced() {
        cassie_binder::BindingContext::scoped(database, search_path)
    } else {
        cassie_binder::BindingContext::unscoped(database, search_path)
    };
    context
        .with_unqualified_database(cassie.default_database.clone())
        .with_temporal_session(session.and_then(CassieSession::binding_temporal_session))
}

pub(in crate::executor::execution) fn exists_binding_context(
    context: &ExistsResolutionContext<'_>,
) -> cassie_binder::BindingContext {
    context.binding_context.map_or_else(
        || statement_binding_context(context.cassie, context.session),
        Clone::clone,
    )
}

pub(in crate::executor::execution) fn build_logical_plan(
    catalog: &crate::catalog::Catalog,
    statement: &crate::sql::ast::ParsedStatement,
) -> Result<LogicalPlan, QueryError> {
    let mut plan = crate::planner::logical::plan(&crate::sql::binder::BoundStatement {
        statement: statement.clone(),
        indexes: Vec::new(),
    })
    .map_err(|error| QueryError::General(error.to_string()))?;
    crate::planner::logical::rewrite_reserved_id_references(&mut plan, catalog);

    if plan.command.is_some() {
        return Err(QueryError::General(
            "CTE statements cannot include command statements".into(),
        ));
    }

    Ok(plan)
}

pub(in crate::executor::execution) fn build_logical_plan_in_session(
    cassie: &Cassie,
    session: Option<&CassieSession>,
    statement: &crate::sql::ast::ParsedStatement,
) -> Result<LogicalPlan, QueryError> {
    let context = statement_binding_context(cassie, session);
    build_logical_plan_in_context(cassie, &context, statement)
}

pub(in crate::executor::execution) fn build_logical_plan_in_context(
    cassie: &Cassie,
    context: &cassie_binder::BindingContext,
    statement: &crate::sql::ast::ParsedStatement,
) -> Result<LogicalPlan, QueryError> {
    let bound = crate::sql::binder::bind_with_context(statement.clone(), &cassie.catalog, context)
        .map_err(|error| {
            // These refusals keep their SQLSTATE.
            if matches!(error, cassie_runtime::CassieError::Unsupported(_))
                || crate::sql::binder::is_older_definition_refusal(&error)
            {
                QueryError::Cassie(error)
            } else {
                QueryError::General(error.to_string())
            }
        })?;
    let mut plan = crate::planner::logical::plan(&bound)
        .map_err(|error| QueryError::General(error.to_string()))?;
    crate::planner::logical::rewrite_reserved_id_references(&mut plan, &cassie.catalog);

    if plan.command.is_some() {
        return Err(QueryError::General(
            "CTE statements cannot include command statements".into(),
        ));
    }

    Ok(plan)
}
