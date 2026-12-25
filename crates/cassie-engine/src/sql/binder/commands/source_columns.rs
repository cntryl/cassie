//! The columns of the relations that a joined write reads: `UPDATE ... FROM`,
//! `DELETE ... USING` and `MERGE`.

use super::super::{column_list, identity_origin, wildcard, BindingContext, Catalog, HashMap};
use super::mutations::{
    collection_qualifier, found_relations, leaf_columns, listed_columns, push_leaf,
};
use crate::sql::ast::{CommonTableExpression, MutationSourceField, QuerySource};
use crate::sql::{projection_slot, ColumnIdentifierPath};
use crate::types::row_identity::{is_row_identity_column, ROW_IDENTITY_COLUMN};
use crate::types::DataType;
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
            let columns = match bound {
                Some(QuerySource::Aliased {
                    source: derived,
                    column_aliases: names,
                    ..
                }) if matches!(**derived, QuerySource::Subquery { .. }) => {
                    named_columns(derived_columns((inner, derived), ctes, catalog)?, names)
                }
                _ => {
                    let inner = found(inner)?;
                    let columns = leaf_columns(&inner, ctes, catalog)?;
                    if column_aliases.is_empty() {
                        columns
                    } else {
                        listed_columns(&inner, columns, column_aliases, ctes, catalog)
                    }
                }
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
            let columns = match bound {
                Some(derived @ QuerySource::Subquery { .. }) => {
                    named_columns(derived_columns((source, derived), ctes, catalog)?, &[])
                }
                _ => leaf_columns(&found(source)?, ctes, catalog)?,
            };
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

/// The columns of a derived table, given as written and as `bound`, with `_id`
/// for a hidden row identity. Binding calls the one of a `relation.*` `id`.
fn derived_columns(
    (written, bound): (&QuerySource, &QuerySource),
    ctes: &[CommonTableExpression],
    catalog: &Catalog,
) -> Result<Vec<(String, DataType)>, CassieError> {
    let mut fields = wildcard::held_star_fields(bound, ctes, catalog, &HashMap::new(), &[])?;
    let starred = matches!(written, QuerySource::Subquery { select, .. }
        if column_list::has_star(&select.projection));
    if starred {
        for index in identity_origin::bound_positions(bound, fields.len(), ctes, catalog) {
            fields[index].name = ROW_IDENTITY_COLUMN.to_owned();
        }
    }
    Ok(fields
        .into_iter()
        .map(|field| {
            (
                ColumnIdentifierPath::stored_field_key(&field.name),
                field.data_type,
            )
        })
        .collect())
}

/// The `columns` of a derived table under the `names` of its bound column list.
/// A hidden row identity, `_id` in both, is no column that a write can name.
fn named_columns(columns: Vec<(String, DataType)>, names: &[String]) -> Vec<(String, DataType)> {
    let mut names = names.iter();
    columns
        .into_iter()
        .map(|(column, data_type)| (names.next().cloned().unwrap_or(column), data_type))
        .filter(|(column, _)| !is_row_identity_column(column))
        .collect()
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
