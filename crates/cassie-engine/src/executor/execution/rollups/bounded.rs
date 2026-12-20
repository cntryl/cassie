//! The registered hourly `RowStore` rollup can fold a complete source in place.

use super::{
    aggregate_exec, scan, Batch, Cassie, DataType, Expr, FunctionCall, FunctionMeta, HashMap,
    LogicalPlan, QueryError, QuerySource, RollupMeta, SelectItem, Value,
};
use crate::catalog::collections::CollectionStorageMode;
use crate::sql::ColumnIdentifierPath;
use cassie_catalog::CollectionSchema;
use cassie_runtime::controls::QueryExecutionControls;

pub(super) fn try_aggregate(
    cassie: &Cassie,
    meta: &RollupMeta,
    plan: &LogicalPlan,
    user_functions: &HashMap<String, FunctionMeta>,
    controls: &QueryExecutionControls,
) -> Result<Option<Vec<Batch>>, QueryError> {
    let Some((count, sum, amount_column)) = eligible(cassie, meta, plan, user_functions) else {
        return Ok(None);
    };
    let context = aggregate_exec::AggregateExecutionContext {
        plan,
        params: &[],
        parameter_type_oids: &[],
        search_context: None,
        user_functions,
        session: None,
        controls,
        #[cfg(test)]
        after_partition_row: None,
    };
    let mut fold = Ok(Some(aggregate_exec::IntegerRollupGroups::new(
        &context, count, sum,
    )?));
    let lookup_bytes = scan::identifier_scratch_bytes(amount_column.len(), None)?;
    #[cfg(test)]
    let mut seen = 0;
    scan::visit_complete_full_rows(cassie, &plan.collection, controls, |row| {
        let Ok(Some(groups)) = &mut fold else {
            return Ok(());
        };
        let lookup_memory = match controls.reserve_query_memory(lookup_bytes) {
            Ok(memory) => memory,
            Err(error) => {
                fold = Err(error.into());
                return Ok(());
            }
        };
        let value = row.get(amount_column);
        drop(lookup_memory);
        let amount = match value {
            Some(Value::Int64(amount)) => Some(*amount),
            Some(Value::Null) | None => None,
            // A historical carrier outside the fixed integer fold still uses
            // the original evaluator after the source has been validated.
            _ => {
                fold = Ok(None);
                return Ok(());
            }
        };
        let transition = {
            #[cfg(test)]
            let _pressure = {
                let pressure = super::bounded_tests::before_fold(seen, controls);
                seen += 1;
                pressure
            };
            groups.push(row, amount)
        };
        if let Err(error) = transition {
            // The old evaluator read the full source before folding. Drop the
            // failed group state and finish validation so a late read error wins.
            fold = Err(error);
        }
        Ok(())
    })?;
    fold?
        .map(aggregate_exec::IntegerRollupGroups::finish)
        .transpose()
}

fn eligible<'a>(
    cassie: &Cassie,
    meta: &RollupMeta,
    plan: &'a LogicalPlan,
    user_functions: &HashMap<String, FunctionMeta>,
) -> Option<(&'a FunctionCall, &'a FunctionCall, &'a str)> {
    if plan.filter.is_some()
        || meta.origin.is_some()
        || !matches!(plan.source, QuerySource::Collection(_))
        || cassie.catalog.collection_storage_mode(&plan.collection)
            != Some(CollectionStorageMode::RowStore)
    {
        return None;
    }
    let [Expr::Function(bucket), Expr::Column(group)] = plan.group_by.as_slice() else {
        return None;
    };
    let [Expr::StringLiteral(width), Expr::Column(timestamp)] = bucket.args.as_slice() else {
        return None;
    };
    if width != "1 hour" || !plain_builtin(bucket, "time_bucket", user_functions) {
        return None;
    }
    let [_, _, SelectItem::Function {
        function: first, ..
    }, SelectItem::Function {
        function: second, ..
    }] = plan.projection.as_slice()
    else {
        return None;
    };
    let (count, sum) = if first.name.eq_ignore_ascii_case("count") {
        (first, second)
    } else {
        (second, first)
    };
    if !plain_builtin(count, "count", user_functions)
        || !matches!(count.args.as_slice(), [Expr::Column(star)] if star == "*")
        || !plain_builtin(sum, "sum", user_functions)
    {
        return None;
    }
    let [Expr::Column(amount)] = sum.args.as_slice() else {
        return None;
    };
    cassie
        .catalog
        .inspect_collection_schema(&plan.collection, |schema| {
            declares_direct(schema, timestamp, &DataType::Timestamp)
                && declares_direct(schema, group, &DataType::Text)
                && declares_direct(schema, amount, &DataType::Int)
        })
        .filter(|selected| *selected)
        .map(|_| (count, sum, amount.as_str()))
}

fn plain_builtin(
    function: &FunctionCall,
    expected: &str,
    user_functions: &HashMap<String, FunctionMeta>,
) -> bool {
    function.name.eq_ignore_ascii_case(expected)
        && !function.has_modifiers()
        && !user_functions.contains_key(&function.name)
        && !user_functions.contains_key(expected)
}

fn declares_direct(schema: &CollectionSchema, column: &str, expected: &DataType) -> bool {
    ColumnIdentifierPath::parse(column).is_ok_and(|path| {
        !path.is_qualified()
            && schema.fields.iter().any(|field| {
                path.matches_field_name(&field.name)
                    && field.domain.is_none()
                    && &field.data_type == expected
            })
    })
}
