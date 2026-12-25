//! The columns of the relations that a joined write reads: `UPDATE ... FROM`,
//! `DELETE ... USING` and `MERGE`.

use super::super::{column_list, identity_origin, wildcard, BindingContext, Catalog, HashMap};
use super::mutations::{
    collection_qualifier, found_relations, leaf_columns, listed_columns, push_leaf,
};
use crate::sql::ast::{CommonTableExpression, MutationSourceField, QuerySource};
use crate::sql::{projection_slot, ColumnIdentifierPath};
use crate::types::row_identity::is_row_identity_column;
use cassie_runtime::CassieError;

/// Lists the columns of each relation of a write's `source`. Binding it into
/// `bound` has spelled out what each `*` in a derived table stands for.
pub(super) fn source_leaves(
    (source, bound): (&QuerySource, Option<&QuerySource>),
    ctes: &[CommonTableExpression],
    (catalog, context): (&Catalog, &BindingContext),
    out: &mut Vec<MutationSourceField>,
) -> Result<(), CassieError> {
    let found = |source: &QuerySource| found_relations(source, ctes, (catalog, context));
    match source {
        QuerySource::Join { left, right, .. } => {
            let (bound_left, bound_right) = match bound {
                Some(QuerySource::Join { left, right, .. }) => {
                    (Some(left.as_ref()), Some(right.as_ref()))
                }
                _ => (None, None),
            };
            source_leaves((left, bound_left), ctes, (catalog, context), out)?;
            source_leaves((right, bound_right), ctes, (catalog, context), out)
        }
        QuerySource::Aliased {
            source: inner,
            alias,
            column_aliases,
        } => {
            if let Some(QuerySource::Aliased {
                source: derived,
                column_aliases: names,
                ..
            }) = bound
            {
                if matches!(**derived, QuerySource::Subquery { .. }) {
                    return push_derived(out, alias, ((inner, derived), names), ctes, catalog);
                }
            }
            let inner = found(inner)?;
            let columns = leaf_columns(&inner, ctes, catalog)?;
            let columns = if column_aliases.is_empty() {
                columns
            } else {
                listed_columns(&inner, columns, column_aliases, ctes, catalog)
            };
            push_leaf(out, alias, columns);
            Ok(())
        }
        QuerySource::Collection(name) => {
            let columns = leaf_columns(&found(source)?, ctes, catalog)?;
            push_leaf(out, &collection_qualifier(name, ctes), columns);
            Ok(())
        }
        QuerySource::Cte(name) | QuerySource::TableFunction { name, .. } => {
            let columns = leaf_columns(source, ctes, catalog)?;
            push_leaf(out, name, columns);
            Ok(())
        }
        QuerySource::Subquery { alias, .. } => {
            if let Some(derived @ QuerySource::Subquery { .. }) = bound {
                return push_derived(out, alias, ((source, derived), &[]), ctes, catalog);
            }
            let columns = leaf_columns(&found(source)?, ctes, catalog)?;
            push_leaf(out, alias, columns);
            Ok(())
        }
        QuerySource::TableSample { source, .. } => {
            let bound = match bound {
                Some(QuerySource::TableSample { source, .. }) => Some(source.as_ref()),
                _ => None,
            };
            source_leaves((source, bound), ctes, (catalog, context), out)
        }
        QuerySource::Values { .. } => Err(CassieError::Parse(
            "VALUES in FROM must have an alias".to_string(),
        )),
        QuerySource::SingleRow => Ok(()),
    }
}

/// Lists the columns of a derived table, given as written and as `bound`, under
/// the `names` of its bound column list. A hidden row identity is listed as
/// hidden: binding calls the one of a `relation.*` `id` and any other `_id`.
fn push_derived(
    out: &mut Vec<MutationSourceField>,
    alias: &str,
    ((written, bound), names): ((&QuerySource, &QuerySource), &[String]),
    ctes: &[CommonTableExpression],
    catalog: &Catalog,
) -> Result<(), CassieError> {
    let fields = wildcard::held_star_fields(bound, ctes, catalog, &HashMap::new(), &[])?;
    let starred = matches!(written, QuerySource::Subquery { select, .. }
        if column_list::has_star(&select.projection));
    let identities = if starred {
        identity_origin::bound_positions(bound, fields.len(), ctes, catalog)
    } else {
        Vec::new()
    };
    let columns = fields.into_iter().enumerate().map(|(index, field)| {
        let listed = names.get(index).cloned();
        let name = listed.unwrap_or_else(|| ColumnIdentifierPath::stored_field_key(&field.name));
        (name, field.data_type)
    });
    let start = out.len();
    push_leaf(out, alias, columns.collect());
    for (index, field) in out[start..].iter_mut().enumerate() {
        field.hidden = is_row_identity_column(&field.column)
            || (index >= names.len() && identities.contains(&index));
    }
    Ok(())
}

/// The columns among the `held` ones that a write can name, and the name that
/// reads each of them from the bound source, which has the hidden ones too.
pub(super) fn readable_columns(
    held: Vec<MutationSourceField>,
) -> (Vec<MutationSourceField>, Vec<String>) {
    let visible = held.iter().filter(|field| !field.hidden);
    let names = visible
        .map(|field| column_reference(field, &held))
        .collect();
    let fields = held.into_iter().filter(|field| !field.hidden).collect();
    (fields, names)
}

/// The name that reads `field`, one of the source columns `fields`. Columns of
/// one relation that share a name are told apart by their place.
pub(super) fn column_reference(
    field: &MutationSourceField,
    fields: &[MutationSourceField],
) -> String {
    let name = field.qualified_name();
    let alike = |other: &&MutationSourceField| {
        other.qualifier == field.qualifier && other.column == field.column
    };
    if fields.iter().filter(alike).nth(1).is_none() {
        return name;
    }
    let before = fields
        .iter()
        .take_while(|other| !std::ptr::eq(*other, field))
        .filter(alike)
        .count();
    projection_slot::encode(&name, before)
}
