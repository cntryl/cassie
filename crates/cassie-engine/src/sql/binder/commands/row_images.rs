//! The rows before and after a write, which `RETURNING` names `old` and `new`.
use super::super::CollectionSchema;
use super::write_names::{relation_names, returning_has, table_names};
use crate::sql::ast::{IdentifierPath, QuerySource, ReturningAliases, SelectItem};
use cassie_runtime::CassieError;

/// Expand only explicit row-image stars. A bare star still lists the target and
/// the source in the order of the particular write.
pub(super) fn expand_stars(
    items: &mut Vec<SelectItem>,
    schema: &CollectionSchema,
    aliases: Option<&ReturningAliases>,
) {
    let Some(aliases) = aliases else { return };
    let mut expanded = Vec::with_capacity(items.len());
    for item in items.drain(..) {
        if let SelectItem::Column { name, .. } = &item {
            if let Some(qualifier) = name
                .strip_suffix(".*")
                .filter(|name| names_image(aliases, name))
            {
                expanded.extend(schema.fields.iter().map(|field| {
                    let column =
                        crate::sql::ColumnIdentifierPath::from_field_name(&field.name).lookup_key();
                    SelectItem::Column {
                        name: format!("{qualifier}.{column}"),
                        alias: Some(field.name.clone()),
                    }
                }));
                continue;
            }
        }
        expanded.push(item);
    }
    *items = expanded;
}

fn names_image(aliases: &ReturningAliases, qualifier: &str) -> bool {
    !qualifier.is_empty() && (qualifier == aliases.old || qualifier == aliases.new)
}

/// Finds out which rows `returning` can name. Without a `WITH` clause they are
/// `old` and `new`, as in `PostgreSQL`. A table or alias of the write keeps such a
/// name for itself: the name of that row is then empty, so that nothing reads it.
/// `aliases` stays `None` when both names are free and `returning` uses neither.
pub(in crate::sql::binder) fn infer(
    returning: &[SelectItem],
    aliases: &mut Option<ReturningAliases>,
    (table, alias): (&IdentifierPath, Option<&str>),
    source: Option<&QuerySource>,
) -> Result<(), CassieError> {
    let mut relations = alias.map_or_else(|| table_names(table), |alias| vec![alias.to_owned()]);
    if let Some(source) = source {
        relation_names(source, &mut relations);
    }
    let defaults = ReturningAliases::default();
    let mut names = aliases.clone().unwrap_or_default();
    if names.old == names.new {
        return Err(repeated(&names.old));
    }
    for (name, default) in [
        (&mut names.old, &defaults.old),
        (&mut names.new, &defaults.new),
    ] {
        let taken = relations.contains(name);
        if taken && name == default {
            name.clear();
        } else if taken {
            return Err(repeated(name));
        }
    }
    let taken = names.old.is_empty() || names.new.is_empty();
    if taken || aliases.is_some() || returning_has(returning, |name| reads_image(name, &names)) {
        *aliases = Some(names);
    }
    Ok(())
}

fn repeated(name: &str) -> CassieError {
    cassie_runtime::DiagnosticError::new(
        "42712",
        format!("table name \"{name}\" specified more than once"),
    )
    .into()
}

fn reads_image(name: &str, aliases: &ReturningAliases) -> bool {
    if let Some(qualifier) = name.strip_suffix(".*") {
        return names_image(aliases, qualifier);
    }
    crate::sql::ColumnIdentifierPath::parse(name).is_ok_and(|column| {
        let field = column.field_lookup_key();
        column
            .lookup_key()
            .strip_suffix(&format!(".{field}"))
            .is_some_and(|qualifier| names_image(aliases, qualifier))
    })
}
