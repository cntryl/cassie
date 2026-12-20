use cassie_sql::ast::{
    CommonTableExpression, CteQuery, Expr, QuerySource, QueryStatement, SelectItem, SelectStatement,
};
use cassie_sql::column_identifier::ColumnIdentifierPath;

use super::FunctionId;

/// Identifies a direct percentile-array output column exposed by a CTE or
/// subquery. General SQL array columns keep their existing private identity.
#[must_use]
pub fn percentile_function_for_column<A>(
    source: &QuerySource<A>,
    ctes: &[CommonTableExpression<A>],
    column_name: &str,
) -> Option<FunctionId> {
    match source {
        QuerySource::Cte(name) => {
            let cte = ctes.iter().find(|cte| cte.name == *name)?;
            let select = cte_select(cte)?;
            select
                .projection
                .iter()
                .enumerate()
                .find(|(index, item)| {
                    let output_name = cte
                        .aliases
                        .get(*index)
                        .cloned()
                        .or_else(|| projection_output_name(item));
                    output_name
                        .is_some_and(|output_name| same_column_name(&output_name, column_name))
                })
                .and_then(|(_, item)| direct_percentile_function(item))
        }
        QuerySource::Subquery { select, .. } => {
            projection_function_for_column(&select.projection, &[], column_name)
        }
        QuerySource::Aliased {
            source,
            column_aliases,
            ..
        } if !column_aliases.is_empty() => {
            let index = column_aliases
                .iter()
                .position(|alias| same_column_name(alias, column_name))?;
            direct_percentile_function_for_source_index(source, ctes, index)
        }
        QuerySource::Aliased { source, .. } => {
            percentile_function_for_column(source, ctes, column_name)
        }
        _ => None,
    }
}

fn direct_percentile_function_for_source_index<A>(
    source: &QuerySource<A>,
    ctes: &[CommonTableExpression<A>],
    index: usize,
) -> Option<FunctionId> {
    match source {
        QuerySource::Cte(name) => {
            let cte = ctes.iter().find(|cte| cte.name == *name)?;
            direct_percentile_function(cte_select(cte)?.projection.get(index)?)
        }
        QuerySource::Subquery { select, .. } => {
            direct_percentile_function(select.projection.get(index)?)
        }
        QuerySource::Aliased { source, .. } => {
            direct_percentile_function_for_source_index(source, ctes, index)
        }
        _ => None,
    }
}

fn projection_function_for_column<A>(
    projection: &[SelectItem<A>],
    aliases: &[String],
    column_name: &str,
) -> Option<FunctionId> {
    projection
        .iter()
        .enumerate()
        .find(|(index, item)| {
            let output_name = aliases
                .get(*index)
                .cloned()
                .or_else(|| projection_output_name(item));
            output_name.is_some_and(|output_name| same_column_name(&output_name, column_name))
        })
        .and_then(|(_, item)| direct_percentile_function(item))
}

fn cte_select<A>(cte: &CommonTableExpression<A>) -> Option<&SelectStatement<A>> {
    let statement = match &cte.query {
        CteQuery::Simple(statement) => statement,
        CteQuery::Recursive { base, .. } => base,
    };
    let QueryStatement::Select(select) = &statement.statement else {
        return None;
    };
    Some(select)
}

fn projection_output_name<A>(item: &SelectItem<A>) -> Option<String> {
    match item {
        SelectItem::Wildcard => None,
        SelectItem::Column { name, alias } => alias.clone().or_else(|| {
            ColumnIdentifierPath::parse(name)
                .ok()
                .map(|column| column.implicit_output_label())
        }),
        SelectItem::Function { function, alias } => {
            Some(alias.clone().unwrap_or_else(|| function.name.clone()))
        }
        SelectItem::Expr { expr, alias } => {
            Some(alias.clone().unwrap_or_else(|| expr.implicit_output_name()))
        }
        SelectItem::WindowFunction { function, alias } => {
            Some(alias.clone().unwrap_or_else(|| function.name.clone()))
        }
    }
}

fn direct_percentile_function<A>(item: &SelectItem<A>) -> Option<FunctionId> {
    let function = match item {
        SelectItem::Function { function, .. } => function,
        SelectItem::Expr {
            expr: Expr::Function(function),
            ..
        } => function,
        _ => return None,
    };
    let metadata = super::function(&function.name)?;
    matches!(
        metadata.id,
        FunctionId::PercentileCont | FunctionId::PercentileDisc
    )
    .then_some(metadata.id)
}

fn same_column_name(left: &str, right: &str) -> bool {
    ColumnIdentifierPath::from_field_name(left).field_lookup_key()
        == ColumnIdentifierPath::from_field_name(right).field_lookup_key()
}
