//! The relations of one `FROM` whose names differ in case alone, such as `tw`
//! and `"TW"`. Column types are otherwise kept under lower-cased qualifiers,
//! where one of them would type the columns of the other.

use std::collections::{HashMap, HashSet};

use crate::catalog::{canonical_identifier_component, split_identifier_path, Catalog};
use crate::sql::ast::{CommonTableExpression, QuerySource};
use crate::sql::{ColumnIdentifierPath, FieldTypeMap};

/// A relation of the `FROM`, under each name that may qualify its columns: as
/// written and lower-cased.
struct Relation<'a> {
    source: &'a QuerySource,
    names: Vec<(String, String)>,
}

/// Keeps the columns of such relations in `fields` under their names as written
/// alone. A column whose type is not certain under a name has no entry, so a
/// parameter compared with it stays untyped.
pub(super) fn separate(
    sides: [&QuerySource; 2],
    ctes: &[CommonTableExpression],
    catalog: &Catalog,
    parameter_types: &[i32],
    fields: &mut FieldTypeMap,
) {
    let mut relations = Vec::new();
    for side in sides {
        collect(side, &mut relations);
    }
    let contested = contested(&relations);
    if contested.is_empty() {
        return;
    }

    // Each name as written with a column of it; `None` where two relations of
    // that name disagree.
    let mut own = HashMap::new();
    let mut unknown = HashSet::new();
    for relation in &relations {
        if relation
            .names
            .iter()
            .all(|(_, folded)| !contested.contains(folded))
        {
            continue;
        }
        let columns = super::source_field_type_map_with_parameters(
            relation.source,
            ctes,
            catalog,
            parameter_types,
        )
        .into_iter()
        .filter(|(column, _)| !column.contains('.'))
        .collect::<Vec<_>>();
        for (written, folded) in &relation.names {
            if !contested.contains(folded) {
                continue;
            }
            if columns.is_empty() {
                unknown.insert(folded.as_str());
            }
            for (column, data_type) in &columns {
                fields.remove(&format!("{folded}.{column}"));
                let entry = own
                    .entry((folded.as_str(), format!("{written}.{column}")))
                    .or_insert_with(|| Some(data_type.clone()));
                if entry.as_ref() != Some(data_type) {
                    *entry = None;
                }
            }
        }
    }
    for ((folded, column), data_type) in own {
        match data_type {
            Some(data_type) if !unknown.contains(folded) => fields.insert(column, data_type),
            _ => fields.remove(&column),
        };
    }
    // A relation without known columns leaves every column of its name unsure.
    for folded in unknown {
        let prefix = format!("{folded}.");
        fields.retain(|column, _| !column.starts_with(&prefix));
    }
}

/// The lower-cased names that more than one relation answers to.
fn contested(relations: &[Relation<'_>]) -> HashSet<String> {
    let mut seen = HashSet::new();
    let mut contested = HashSet::new();
    for relation in relations {
        for (_, folded) in &relation.names {
            if !seen.insert(folded) {
                contested.insert(folded.clone());
            }
        }
    }
    contested
}

fn collect<'a>(source: &'a QuerySource, relations: &mut Vec<Relation<'a>>) {
    let name = match source {
        QuerySource::Collection(path) => path.to_string(),
        QuerySource::Cte(name) => canonical_identifier_component(name),
        QuerySource::Aliased { alias, .. } | QuerySource::Subquery { alias, .. } => {
            ColumnIdentifierPath::parse(alias)
                .map_or_else(|_| alias.clone(), |path| path.namespace_key())
        }
        QuerySource::TableFunction { name, .. } => name.clone(),
        QuerySource::TableSample { source, .. } => return collect(source, relations),
        QuerySource::Join { left, right, .. } => {
            collect(left, relations);
            collect(right, relations);
            return;
        }
        QuerySource::Values { .. } | QuerySource::SingleRow => return,
    };
    let Ok(parts) = split_identifier_path(&name) else {
        return;
    };
    let names = (0..parts.len())
        .map(|start| {
            let spelled = |fold: bool| {
                parts[start..]
                    .iter()
                    .map(|part| {
                        if fold {
                            canonical_identifier_component(&part.to_ascii_lowercase())
                        } else {
                            canonical_identifier_component(part)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(".")
            };
            (spelled(false), spelled(true))
        })
        .collect();
    relations.push(Relation { source, names });
}
