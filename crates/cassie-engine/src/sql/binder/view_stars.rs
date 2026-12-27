//! The columns of a view over `*`. PostgreSQL fixes them when the view is created,
//! so its stored text names them. A `*` in a derived table or a `WITH` query stays:
//! what it adds later is not read by the names outside.
use super::aliases::namespaces;
use super::{BindingContext, Catalog, CteBinding, CteScope};
use crate::sql::ast::{QuerySource, QueryStatement, SelectItem, SelectStatement};
use crate::sql::ColumnIdentifierPath;
use crate::types::Schema;
use cassie_binder::aliases::Namespace;
use cassie_catalog::object_identity::quote_identifier;
use cassie_ddl::sql_text_tokens::{tokenize, Token};
use std::collections::{HashMap, HashSet};

/// `sql` with the columns of each outer `*` and `relation.*` written out. `None`
/// when there is none, or when the new text would not give the columns of `schema`.
pub(super) fn written_out(
    sql: &str,
    select: &SelectStatement,
    schema: &Schema,
    catalog: &Catalog,
    context: &BindingContext,
) -> Option<String> {
    let places = star_places(sql);
    if places.iter().all(Vec::is_empty) {
        return None;
    }
    let scope = query_scope(select, catalog, context)?;
    let mut branches = Vec::new();
    collect_branches(select, &mut branches);
    if branches.len() != places.len() {
        return None;
    }
    let mut replacements = Vec::new();
    for (branch, places) in branches.into_iter().zip(places) {
        let stars = branch.projection.iter().filter(|item| is_star(item));
        if stars.clone().count() != places.len() {
            return None;
        }
        for (star, place) in stars.zip(places) {
            replacements.push((place, columns(star, branch, catalog, &scope)?));
        }
    }
    let mut output = sql.to_owned();
    for (place, columns) in replacements.into_iter().rev() {
        output.replace_range(place, &columns);
    }
    gives(&output, schema, catalog, context).then_some(output)
}

fn is_star(item: &SelectItem) -> bool {
    match item {
        SelectItem::Wildcard => true,
        SelectItem::Column { name, .. } => ColumnIdentifierPath::is_qualified_wildcard(name),
        _ => false,
    }
}

fn collect_branches<'a>(select: &'a SelectStatement, branches: &mut Vec<&'a SelectStatement>) {
    branches.push(select);
    if let Some(set) = &select.set {
        collect_branches(&set.right, branches);
    }
}

/// The columns of the `WITH` queries, for the names that `select` reads.
fn query_scope(
    select: &SelectStatement,
    catalog: &Catalog,
    context: &BindingContext,
) -> Option<CteScope<'static>> {
    let functions = crate::catalog::function_resolution::functions_for_scope(
        &catalog.list_functions(),
        &context.database,
        &context.search_path,
        context.scopes_database_objects(),
    );
    let mut schemas = HashMap::new();
    let mut scope = CteScope::default();
    for cte in &select.ctes {
        let schema = super::inference::infer_cte_schema_with_parameters(
            cte,
            catalog,
            &schemas,
            &functions,
            &[],
        )
        .ok()?;
        scope.insert(
            cte.name.clone(),
            CteBinding {
                visible: schema
                    .fields
                    .iter()
                    .map(|field| field.name.clone())
                    .collect(),
                row_fields: schema.fields.clone(),
                identities: Vec::new(),
            },
        );
        schemas.insert(cte.name.clone(), schema);
    }
    Some(scope)
}

/// The relations of a query, each with its name as declared.
#[derive(Default)]
struct Relations {
    spaces: Vec<Namespace>,
    names: Vec<String>,
}

/// A column that a star stands for.
struct Listed {
    relation: String,
    column: String,
    /// Whether a `USING` join merged it with the column of its other side.
    is_key: bool,
}

/// The columns that `star` stands for in `select`, as SQL text.
fn columns(
    star: &SelectItem,
    select: &SelectStatement,
    catalog: &Catalog,
    scope: &CteScope<'_>,
) -> Option<String> {
    let mut relations = Relations::default();
    let mut listed = listed(&select.source, catalog, scope, &mut relations)?;
    let spaces = &relations.spaces;
    if let SelectItem::Column { name, .. } = star {
        let space = super::aliases::qualified_wildcard_namespace(name, spaces).ok()?;
        let index = spaces.iter().position(|other| std::ptr::eq(other, space))?;
        listed = space_columns(space, &relations.names[index])?;
    }
    let is_single = spaces.len() == 1;
    let written = listed.iter().map(|item| {
        let same = listed.iter().filter(|other| other.column == item.column);
        let column = quote_identifier(&item.column);
        if is_single || (item.is_key && same.count() == 1) {
            column
        } else {
            format!("{}.{column}", quote_identifier(&item.relation))
        }
    });
    let written = written.collect::<Vec<_>>();
    (!written.is_empty()).then(|| written.join(", "))
}

/// The columns of `source` in the order of `*`: the keys of a `USING` join, then
/// the other columns of its left and of its right side. Adds its relations to
/// `relations`.
fn listed(
    source: &QuerySource,
    catalog: &Catalog,
    scope: &CteScope<'_>,
    relations: &mut Relations,
) -> Option<Vec<Listed>> {
    let QuerySource::Join {
        left, right, using, ..
    } = source
    else {
        let start = relations.spaces.len();
        namespaces(source, catalog, scope, &mut relations.spaces).ok()?;
        let mut columns = Vec::new();
        for space in &relations.spaces[start..] {
            // The name of an alias is stored as declared, that of a table as written.
            let name = if is_aliased(source) {
                space.name.clone()
            } else {
                declared(&space.name)
            };
            columns.extend(space_columns(space, &name)?);
            relations.names.push(name);
        }
        return Some(columns);
    };
    let position = |item: &Listed| {
        using.names().position(|key| {
            ColumnIdentifierPath::parse(key).is_ok_and(|path| path.declared_name() == item.column)
        })
    };
    let (mut keys, others): (Vec<_>, Vec<_>) = listed(left, catalog, scope, relations)?
        .into_iter()
        .partition(|item| position(item).is_some());
    keys.sort_by_key(position);
    for key in &mut keys {
        key.is_key = true;
    }
    let right = listed(right, catalog, scope, relations)?;
    let right = right.into_iter().filter(|item| position(item).is_none());
    Some(keys.into_iter().chain(others).chain(right).collect())
}

fn is_aliased(source: &QuerySource) -> bool {
    match source {
        QuerySource::Aliased { .. } => true,
        QuerySource::TableSample { source, .. } => is_aliased(source),
        _ => false,
    }
}

fn declared(name: &str) -> String {
    ColumnIdentifierPath::parse(name).map_or_else(|_| name.to_owned(), |path| path.declared_name())
}

/// The columns of one relation without its row identity. `None` when two of them
/// have one name, which no reference can tell apart.
fn space_columns(space: &Namespace, relation: &str) -> Option<Vec<Listed>> {
    let mut seen = HashSet::new();
    let visible = space.fields.iter().enumerate();
    visible
        .filter(|(index, _)| !space.identities.contains(index))
        .map(|(_, (name, _))| {
            let column = declared(name);
            seen.insert(column.clone()).then(|| Listed {
                relation: relation.to_owned(),
                column,
                is_key: false,
            })
        })
        .collect()
}

/// Whether the view query `sql` has the columns of `schema`.
fn gives(sql: &str, schema: &Schema, catalog: &Catalog, context: &BindingContext) -> bool {
    let found = (|| {
        let mut parsed = crate::sql::parse_statement_in_catalog(catalog, context, sql).ok()?;
        super::outer_refs::qualify(&mut parsed.statement, catalog, context).ok()?;
        let QueryStatement::Select(select) = parsed.statement else {
            return None;
        };
        let bound = super::bind_select(*select, catalog, &CteScope::default(), context).ok()?;
        super::output_names::relation_schema(&bound, catalog, context).ok()
    })();
    found.is_some_and(|found| {
        found.fields.len() == schema.fields.len()
            && found
                .fields
                .iter()
                .zip(&schema.fields)
                .all(|(found, field)| {
                    found.name == field.name && found.data_type == field.data_type
                })
    })
}

/// The places of each `*` and `relation.*` that is an item of its own, for each
/// outer `SELECT` of `sql`.
fn star_places(sql: &str) -> Vec<Vec<std::ops::Range<usize>>> {
    let mut places: Vec<Vec<std::ops::Range<usize>>> = Vec::new();
    let mut depth = 0_usize;
    let mut item: Vec<Token> = Vec::new();
    let mut is_list = false;
    let mut previous: Option<Token> = None;
    for token in tokenize(sql) {
        let is_outer = depth == 0;
        if token.is_punct(sql, b'(') || token.is_punct(sql, b'[') {
            depth += 1;
        } else if token.is_punct(sql, b')') || token.is_punct(sql, b']') {
            depth = depth.saturating_sub(1);
            if depth == 0 && is_list && is_distinct_on(sql, &item) {
                item.clear();
                previous = Some(token);
                continue;
            }
        } else if is_outer && token.is_keyword(sql, "select") {
            places.push(Vec::new());
            item.clear();
            is_list = true;
            previous = Some(token);
            continue;
        }
        if is_list && is_outer {
            let ends_list = ends_list(sql, token)
                && !previous.is_some_and(|previous| {
                    token.is_keyword(sql, "from") && previous.is_keyword(sql, "distinct")
                });
            if ends_list || token.is_punct(sql, b',') {
                push_star(sql, &item, &mut places);
                item.clear();
                is_list = !ends_list;
                previous = Some(token);
                continue;
            }
        }
        if is_list {
            item.push(token);
        }
        previous = Some(token);
    }
    if is_list {
        push_star(sql, &item, &mut places);
    }
    places
}

fn is_distinct_on(sql: &str, item: &[Token]) -> bool {
    matches!(item, [distinct, on, ..]
        if distinct.is_keyword(sql, "distinct") && on.is_keyword(sql, "on"))
}

fn ends_list(sql: &str, token: Token) -> bool {
    [
        "from",
        "where",
        "group",
        "having",
        "window",
        "order",
        "limit",
        "offset",
        "fetch",
        "for",
        "union",
        "intersect",
        "except",
    ]
    .iter()
    .any(|keyword| token.is_keyword(sql, keyword))
}

fn push_star(sql: &str, item: &[Token], places: &mut [Vec<std::ops::Range<usize>>]) {
    let item = match item {
        [quantifier, rest @ ..]
            if quantifier.is_keyword(sql, "distinct") || quantifier.is_keyword(sql, "all") =>
        {
            rest
        }
        item => item,
    };
    let is_star = match item {
        [star] => star.is_punct(sql, b'*'),
        [relation @ .., dot, star] => {
            star.is_punct(sql, b'*')
                && dot.is_punct(sql, b'.')
                && relation
                    .iter()
                    .all(|token| token.is_punct(sql, b'.') || token.identifier(sql).is_some())
        }
        [] => false,
    };
    if let (true, Some(places), [first, .., last] | [first @ last]) =
        (is_star, places.last_mut(), item)
    {
        places.push(first.start..last.end);
    }
}
