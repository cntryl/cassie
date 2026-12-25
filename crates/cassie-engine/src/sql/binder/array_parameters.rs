//! A write discovers the columns of its source before the final parameter pass.
//! Carry the supplied types of projected parameters and array elements so that
//! this first pass can distinguish a typed array from an array of unknowns.

use crate::sql::ast::{
    CastIdentity, CommonTableExpression, CteQuery, Expr, FunctionCall, InsertConflictAction,
    InsertSource, MergeAction, ParsedStatement, QuerySource, QueryStatement, SelectItem,
    SelectStatement, ARRAY_CONSTRUCTOR_FUNCTION,
};

pub(in crate::sql::binder) fn carry(statement: &mut ParsedStatement, oids: &[i32]) {
    if oids.is_empty() {
        return;
    }
    match &mut statement.statement {
        QueryStatement::Select(select) => {
            for cte in &mut select.ctes {
                if let CteQuery::Simple(body) = &mut cte.query {
                    carry(body, oids);
                }
            }
        }
        QueryStatement::Explain(explain) => carry(&mut explain.statement, oids),
        write if super::writes::needed(write) => bind_write(write, oids),
        _ => {}
    }
}

fn bind_write(write: &mut QueryStatement, oids: &[i32]) {
    cassie_sql::with_reads::for_each_write_query_mut(write, &mut |_, select| {
        projection(select, oids);
    });
    match write {
        QueryStatement::Insert(insert) => {
            definitions(&mut insert.ctes, oids);
            if let InsertSource::Values(rows) = &mut insert.source {
                for value in rows.iter_mut().flatten() {
                    expression(value, oids);
                }
            }
            if let Some(conflict) = &mut insert.on_conflict {
                if let InsertConflictAction::DoUpdate { assignments, .. } = &mut conflict.action {
                    for (_, value) in assignments {
                        expression(value, oids);
                    }
                }
            }
            returning(&mut insert.returning, oids);
        }
        QueryStatement::Update(update) => {
            definitions(&mut update.ctes, oids);
            if let Some(from) = &mut update.from {
                source(&mut from.source, oids);
            }
            for (_, value) in &mut update.assignments {
                expression(value, oids);
            }
            returning(&mut update.returning, oids);
        }
        QueryStatement::Delete(delete) => {
            definitions(&mut delete.ctes, oids);
            if let Some(using) = &mut delete.using {
                source(&mut using.source, oids);
            }
            returning(&mut delete.returning, oids);
        }
        QueryStatement::Merge(merge) => {
            definitions(&mut merge.ctes, oids);
            source(&mut merge.source.source, oids);
            for clause in &mut merge.clauses {
                match &mut clause.action {
                    MergeAction::Update { assignments, .. } => {
                        for (_, value) in assignments {
                            expression(value, oids);
                        }
                    }
                    MergeAction::Insert { values, .. } => {
                        for value in values.iter_mut().flatten() {
                            expression(value, oids);
                        }
                    }
                    MergeAction::Delete | MergeAction::DoNothing => {}
                }
            }
            returning(&mut merge.returning, oids);
        }
        _ => {}
    }
}

fn definitions(ctes: &mut [CommonTableExpression], oids: &[i32]) {
    for cte in ctes {
        match &mut cte.query {
            CteQuery::Simple(body) => definition(body, oids),
            CteQuery::Recursive {
                base, recursive, ..
            } => {
                definition(base, oids);
                definition(recursive, oids);
            }
        }
    }
}

fn definition(body: &mut ParsedStatement, oids: &[i32]) {
    if let QueryStatement::Select(select) = &mut body.statement {
        projection(select, oids);
    } else {
        carry(body, oids);
    }
}

fn projection(select: &mut SelectStatement, oids: &[i32]) {
    definitions(&mut select.ctes, oids);
    source(&mut select.source, oids);
    for item in &mut select.projection {
        if let SelectItem::Expr { expr, alias } = item {
            if parameter(expr, oids) && alias.is_none() {
                *alias = Some("?column?".to_owned());
            }
        }
    }
    returning(&mut select.projection, oids);
    if let Some(set) = &mut select.set {
        projection(&mut set.right, oids);
    }
}

fn source(source: &mut QuerySource, oids: &[i32]) {
    match source {
        QuerySource::Subquery { select, .. } => projection(select, oids),
        QuerySource::Aliased { source, .. } | QuerySource::TableSample { source, .. } => {
            self::source(source, oids);
        }
        QuerySource::Join { left, right, .. } => {
            self::source(left, oids);
            self::source(right, oids);
        }
        _ => {}
    }
}

fn returning(items: &mut [SelectItem], oids: &[i32]) {
    for item in items {
        match item {
            SelectItem::Expr { expr, .. } => expression(expr, oids),
            SelectItem::Function { function, .. } => arguments(function, oids),
            _ => {}
        }
    }
}

fn arguments(function: &mut FunctionCall, oids: &[i32]) {
    if function
        .name
        .eq_ignore_ascii_case(ARRAY_CONSTRUCTOR_FUNCTION)
    {
        for argument in &mut function.args {
            parameter(argument, oids);
        }
    }
    for argument in function.expressions_mut() {
        expression(argument, oids);
    }
}

fn expression(expr: &mut Expr, oids: &[i32]) {
    match expr {
        Expr::Function(function) => arguments(function, oids),
        Expr::Subquery(subquery) => {
            if let QueryStatement::Select(select) = &mut subquery.query.statement {
                projection(select, oids);
            }
        }
        _ => {
            let _ = expr.try_visit_children_mut(|child| {
                expression(child, oids);
                Ok::<_, std::convert::Infallible>(())
            });
        }
    }
}

fn parameter(expr: &mut Expr, oids: &[i32]) -> bool {
    let Expr::Param(index) = expr else {
        return false;
    };
    let Some(data_type) = oids
        .get(*index)
        .and_then(|oid| super::super::inference::data_type_for_parameter_oid(*oid))
    else {
        return false;
    };
    *expr = Expr::Cast {
        expr: Box::new(std::mem::replace(expr, Expr::Null)),
        data_type,
        source_type: None,
        identity: CastIdentity::Carried,
    };
    true
}
