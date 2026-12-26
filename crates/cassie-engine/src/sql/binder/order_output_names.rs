//! Names in `ORDER BY` and `DISTINCT ON` that mean output columns, read as
//! PostgreSQL reads them: the output first, then a column of the source. Such a
//! key is replaced with what the output reads, which then binds like any other
//! expression, and `DISTINCT ON` is matched with `ORDER BY` by those readings.

use super::super::order_positions::{
    alias_of, constant_key, is_constant, is_star, source_column, window_key,
};
use super::{
    namespaces, qualified_wildcard_namespace, Catalog, CteScope, Expr, Namespace, QuerySource,
    SelectItem, SelectStatement,
};
use crate::executor::sort::{alias_expr, key_expr};
use crate::sql::ast::{OrderExpr, OrderPosition, SortDirection};
use crate::sql::ColumnIdentifierPath;
use cassie_binder::aliases::{resolve_reference_with_outer, AliasResolutionError};
use cassie_runtime::CassieError;
use cassie_sql::window_rows::is_order_name;
use std::collections::HashSet;

/// The relations that the names of a key are read against.
struct Source<'a> {
    spaces: Vec<Namespace>,
    lateral_fields: &'a HashSet<String>,
}

impl Source<'_> {
    /// The column that `name` binds to, when it binds.
    fn bind(&self, name: &str) -> Option<String> {
        resolve_reference_with_outer(name, &self.spaces, false, self.lateral_fields).ok()
    }

    /// Whether several relations have the column `name`.
    fn shares(&self, name: &str) -> bool {
        matches!(
            resolve_reference_with_outer(name, &self.spaces, false, self.lateral_fields),
            Err(AliasResolutionError::AmbiguousColumn(_))
        )
    }

    /// How many relations have a column `name`, each of which a `*` returns.
    fn holders(&self, name: &str) -> usize {
        let Ok(path) = ColumnIdentifierPath::parse(name) else {
            return 0;
        };
        let field = path.field_lookup_key();
        self.spaces
            .iter()
            .filter(|space| space.fields.iter().any(|(visible, _)| *visible == field))
            .count()
    }

    /// Whether two readings of an output are the same.
    fn reads_the_same(&self, left: &Expr, right: &Expr) -> bool {
        match (left, right) {
            (Expr::Column(left), Expr::Column(right)) => {
                left == right
                    || self
                        .bind(left)
                        .is_some_and(|left| self.bind(right) == Some(left))
            }
            _ => left.structurally_eq(right),
        }
    }
}

/// What the outputs of one name read.
enum Reading {
    Expression(Expr),
    /// A window result, which no expression stands for.
    Window,
}

/// Replaces the keys of `select` that name outputs. Call this while its names
/// are as written. In `DISTINCT ON` every output name counts. A sort reads an
/// output name by itself, so in `ORDER BY` only a name that several relations
/// of a join have is replaced; a set operation orders its result.
///
/// # Errors
///
/// Returns that the name is ambiguous when outputs of it read different things,
/// and that a window result cannot be a key of `DISTINCT ON`.
pub(in crate::sql::binder) fn read_output_names(
    select: &mut SelectStatement,
    catalog: &Catalog,
    scope: &CteScope<'_>,
    lateral_fields: &HashSet<String>,
    set: bool,
) -> Result<(), CassieError> {
    if set {
        for order in &select.order {
            if order.position.is_some() {
                continue;
            }
            let Expr::Column(name) = &order.expr else {
                return Err(CassieError::Unsupported(
                    "ORDER BY on a set operation requires an output column name or position".into(),
                ));
            };
            if !is_bare(name) {
                let qualifier = name
                    .rsplit_once('.')
                    .map_or(name.as_str(), |(table, _)| table);
                return Err(cassie_runtime::DiagnosticError::new(
                    "42P01",
                    format!("missing FROM-clause entry for table \"{qualifier}\""),
                )
                .into());
            }
        }
    }
    let sorts_join = !set
        && matches!(select.source, QuerySource::Join { .. })
        && select.order.iter().any(|order| bare(&order.expr).is_some());
    let holds_names = select
        .projection
        .iter()
        .any(|item| alias_of(item).is_some_and(is_order_name));
    let sorts_star = !set
        && select.projection.iter().any(is_star)
        && select.order.iter().any(|order| bare(&order.expr).is_some());
    if !sorts_join
        && !sorts_star
        && !holds_names
        && !select.distinct_on.iter().any(|key| bare(key).is_some())
    {
        return Ok(());
    }
    let mut source = Source {
        spaces: Vec::new(),
        lateral_fields,
    };
    // A source whose columns cannot be listed is reported where it is bound.
    if namespaces(&select.source, catalog, scope, &mut source.spaces).is_err() {
        source.spaces.clear();
    }
    if sorts_star {
        refuse_names_shared_with_star(select, &source)?;
    }
    if sorts_join {
        read_shared_order_names(select, &source)?;
    }
    if holds_names {
        read_held_order_names(&mut select.projection, &source)?;
    }
    read_distinct_names(select, &source)
}

/// A name that a selected item gives and a `*` also returns must read the same
/// value in both.
fn refuse_names_shared_with_star(
    select: &SelectStatement,
    source: &Source<'_>,
) -> Result<(), CassieError> {
    for order in &select.order {
        let Some(name) = bare(&order.expr).filter(|_| order.position.is_none()) else {
            continue;
        };
        let key = ColumnIdentifierPath::reference_field_key(name);
        let selected = select.projection.iter().any(|item| {
            !is_star(item) && ColumnIdentifierPath::stored_field_key(&item.output_name()) == key
        });
        if selected {
            output_reading(&select.projection, source, name)?;
        }
    }
    Ok(())
}

/// The same for a query with window functions in expressions, whose derived
/// table holds the names of its `ORDER BY` as columns.
fn read_held_order_names(
    projection: &mut [SelectItem],
    source: &Source<'_>,
) -> Result<(), CassieError> {
    for index in 0..projection.len() {
        let SelectItem::Column {
            name,
            alias: Some(alias),
        } = &projection[index]
        else {
            continue;
        };
        if !is_order_name(alias) || !source.shares(name) {
            continue;
        }
        let read = output_reading(projection, source, name)?;
        if let (Some(Reading::Expression(Expr::Column(read))), SelectItem::Column { name, .. }) =
            (read, &mut projection[index])
        {
            *name = read;
        }
    }
    Ok(())
}

fn read_shared_order_names(
    select: &mut SelectStatement,
    source: &Source<'_>,
) -> Result<(), CassieError> {
    for order in &mut select.order {
        let Some(name) = bare(&order.expr).filter(|name| {
            source.shares(name)
                || source.spaces.iter().any(|space| {
                    space.fields.iter().any(|(visible, physical)| {
                        visible != physical
                            && *physical == ColumnIdentifierPath::reference_field_key(name)
                    })
                })
        }) else {
            continue;
        };
        let read = match output_reading(&select.projection, source, name)? {
            Some(Reading::Expression(read)) => read,
            Some(Reading::Window) => {
                // A sort on the result of a window must bypass the same-named
                // input columns even when both sides of a join supply them.
                if !select.projection.iter().any(is_star) {
                    let key = ColumnIdentifierPath::reference_field_key(name);
                    let at = select.projection.iter().position(|item| {
                        matches!(item, SelectItem::WindowFunction { .. })
                            && ColumnIdentifierPath::stored_field_key(&item.output_name()) == key
                    });
                    order.position = at.map(OrderPosition::Output);
                }
                continue;
            }
            None => continue,
        };
        // A bare column could be taken for another output of its name.
        let bound = match &read {
            Expr::Column(column) if is_bare(column) => source.bind(column),
            _ => None,
        };
        order.expr = bound.map_or(read, Expr::Column);
    }
    Ok(())
}

fn read_distinct_names(
    select: &mut SelectStatement,
    source: &Source<'_>,
) -> Result<(), CassieError> {
    for key in &mut select.distinct_on {
        let Some(name) = bare(key) else {
            continue;
        };
        let read = match output_reading(&select.projection, source, name)? {
            None => continue,
            Some(Reading::Window) => return Err(window_key()),
            Some(Reading::Expression(read)) => read,
        };
        // An output that reads the column of its own name leaves the key as written.
        if let Expr::Column(column) = &read {
            if source
                .bind(name)
                .is_some_and(|input| source.bind(column) == Some(input))
            {
                continue;
            }
        }
        *key = constant_key(read);
    }
    Ok(())
}

/// Gives each bare name of the `ORDER BY` of a set operation the place of the
/// output column that it names, whatever columns the sources have. Call this
/// once the outputs have their names; `fields` are those of the sources.
///
/// # Errors
///
/// Returns that several outputs have the name or none has it.
pub(in crate::sql::binder) fn place_set_order_names(
    select: &mut SelectStatement,
) -> Result<(), CassieError> {
    // The places of the columns after a `*` are not those of their items.
    if select.projection.iter().any(is_star) {
        return Ok(());
    }
    for order in &mut select.order {
        let Some(name) = bare(&order.expr).filter(|_| order.position.is_none()) else {
            continue;
        };
        let key = ColumnIdentifierPath::reference_field_key(name);
        let mut places =
            select.projection.iter().enumerate().filter(|(_, item)| {
                ColumnIdentifierPath::stored_field_key(&item.output_name()) == key
            });
        match (places.next(), places.next()) {
            (Some((place, _)), None) => order.position = Some(OrderPosition::Output(place)),
            (Some(_), Some(_)) => return Err(CassieError::AmbiguousColumn(name.to_owned())),
            (None, _) => return Err(CassieError::UndefinedColumn(name.to_owned())),
        }
    }
    Ok(())
}

/// The name that `expr` is, when it is one without a qualifier.
fn bare(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::Column(name) if is_bare(name) => Some(name),
        _ => None,
    }
}

fn is_bare(name: &str) -> bool {
    ColumnIdentifierPath::parse(name).is_ok_and(|path| !path.is_qualified())
}

/// What the outputs named `name` read, when there are some and they all read
/// the same.
fn output_reading(
    projection: &[SelectItem],
    source: &Source<'_>,
    name: &str,
) -> Result<Option<Reading>, CassieError> {
    let ambiguous = || CassieError::AmbiguousColumn(name.to_owned());
    let key = ColumnIdentifierPath::reference_field_key(name);
    let mut found: Option<Expr> = None;
    for item in projection {
        let read = match item {
            SelectItem::Wildcard => match source.holders(name) {
                0 => continue,
                1 => Expr::Column(name.to_owned()),
                _ => return Err(ambiguous()),
            },
            SelectItem::Column { name: column, .. }
                if ColumnIdentifierPath::is_qualified_wildcard(column) =>
            {
                if !has_column(column, &source.spaces, name) {
                    continue;
                }
                let relation = column.strip_suffix(".*").unwrap_or(column);
                Expr::Column(format!("{relation}.{name}"))
            }
            _ if ColumnIdentifierPath::stored_field_key(&item.output_name()) != key => continue,
            SelectItem::Column { name: column, .. } => Expr::Column(column.clone()),
            SelectItem::Expr { expr, .. } => expr.clone(),
            SelectItem::Function { function, .. } => Expr::Function(Box::new(function.clone())),
            SelectItem::WindowFunction { .. } => return Ok(Some(Reading::Window)),
        };
        match &found {
            None => found = Some(read),
            Some(first) if source.reads_the_same(first, &read) => {}
            Some(_) => return Err(ambiguous()),
        }
    }
    Ok(found.map(Reading::Expression))
}

/// Whether the relation of the qualified `*` in `wildcard` has a column `name`.
fn has_column(wildcard: &str, spaces: &[Namespace], name: &str) -> bool {
    let Ok(path) = ColumnIdentifierPath::parse(name) else {
        return false;
    };
    let field = path.field_lookup_key();
    qualified_wildcard_namespace(wildcard, spaces)
        .is_ok_and(|space| space.fields.iter().any(|(visible, _)| *visible == field))
}

/// Checks `DISTINCT ON` against `ORDER BY` as PostgreSQL does, by what each
/// item reads, once the names are bound over a source that has the columns
/// `fields`. The items of `ORDER BY` that are keys come before the others, and
/// keys that it leaves out are allowed only when it lists no other item. Those
/// are added to it, so that the rows come out in the order of the keys.
///
/// # Errors
///
/// Returns that the keys do not match the leading `ORDER BY` expressions.
pub(in crate::sql::binder) fn order_by_distinct_keys(
    select: &mut SelectStatement,
    fields: &HashSet<String>,
) -> Result<(), CassieError> {
    if select.distinct && select.distinct_on.is_empty() {
        validate_distinct_order(select)?;
    }
    let mut keys: Vec<&Expr> = Vec::new();
    for key in &select.distinct_on {
        if !keys.iter().any(|known| same_key(known, key)) {
            keys.push(key);
        }
    }
    let mut unlisted = vec![true; keys.len()];
    let mut other = false;
    for order in &select.order {
        let read = key_expr(order, &select.projection);
        // A column of the result that is read by its place is no key.
        if read.is_none() && order.position.is_some() {
            other = true;
            continue;
        }
        let read = read.as_ref().unwrap_or(&order.expr);
        match keys.iter().position(|key| same_key(key, read)) {
            Some(at) if other && unlisted[at] => return Err(unmatched()),
            Some(at) => unlisted[at] = false,
            None => other = true,
        }
    }
    if other && unlisted.contains(&true) {
        return Err(unmatched());
    }
    let mut added = Vec::new();
    for (key, unlisted) in keys.into_iter().zip(unlisted) {
        if unlisted && !is_constant(key) {
            added.push(sort_key(key, &select.projection, fields)?);
        }
    }
    select.order.append(&mut added);
    Ok(())
}

/// Every plain DISTINCT sort key must itself be projected. Resolve aliases
/// first so that a name alone can refer to an output expression.
fn validate_distinct_order(select: &SelectStatement) -> Result<(), CassieError> {
    for order in &select.order {
        if order.position.is_some() || alias_expr(&order.expr, &select.projection).is_some() {
            continue;
        }
        let projected = select.projection.iter().any(|item| match item {
            SelectItem::Column { name, .. } => same_key(&Expr::Column(name.clone()), &order.expr),
            SelectItem::Expr { expr, .. } => expr.structurally_eq(&order.expr),
            SelectItem::Function { function, .. } => matches!(&order.expr, Expr::Function(call)
                if function.structurally_eq(call)),
            SelectItem::Wildcard => matches!(order.expr, Expr::Column(_)),
            SelectItem::WindowFunction { .. } => false,
        });
        if !projected {
            return Err(cassie_runtime::DiagnosticError::new(
                "42P10",
                "for SELECT DISTINCT, ORDER BY expressions must appear in select list",
            )
            .into());
        }
    }
    Ok(())
}

/// The ascending `ORDER BY` item that sorts by what `key` reads.
fn sort_key(
    key: &Expr,
    projection: &[SelectItem],
    fields: &HashSet<String>,
) -> Result<OrderExpr, CassieError> {
    let reads_key =
        |name: &Expr| alias_expr(name, projection).is_some_and(|read| same_key(&read, key));
    let expr = match key {
        // A name that an output takes from the column is read through an output
        // of that column, or from the source behind its relation.
        Expr::Column(name) if alias_expr(key, projection).is_some() && !reads_key(key) => {
            let alias = projection
                .iter()
                .filter_map(alias_of)
                .map(|alias| Expr::Column(ColumnIdentifierPath::stored_field_key(alias)))
                .find(reads_key);
            match alias {
                Some(alias) => alias,
                None => source_column(name, projection, projection.len(), fields)?,
            }
        }
        _ => key.clone(),
    };
    Ok(OrderExpr {
        expr,
        direction: SortDirection::Asc,
        nulls: None,
        position: None,
    })
}

/// Whether a key and an item of `ORDER BY` read the same. Their names have
/// passed binding, so a bare name stands for the one column of that name.
fn same_key(key: &Expr, read: &Expr) -> bool {
    if is_constant(key) || is_constant(read) {
        return is_constant(key) && is_constant(read);
    }
    match (key, read) {
        (Expr::Column(key), Expr::Column(read)) => {
            key == read || qualifies(key, read) || qualifies(read, key)
        }
        _ => format!("{key:?}") == format!("{read:?}"),
    }
}

/// Whether `qualified` is the column `name` behind a qualifier.
fn qualifies(qualified: &str, name: &str) -> bool {
    is_bare(name)
        && qualified
            .rsplit_once('.')
            .is_some_and(|(_, field)| field == name)
}

fn unmatched() -> CassieError {
    cassie_runtime::DiagnosticError::new(
        "42P10",
        "SELECT DISTINCT ON expressions must match initial ORDER BY expressions",
    )
    .into()
}
