//! Lifecycle of tables mapped by property graphs (#1255).
//!
//! A graph stores no derived state, so the only thing a table change can break
//! is the definition itself: a mapped table, a referenced column, or the unique
//! key that makes a mapping's `KEY` an identity. Those changes are rejected
//! with `2BP01`. Renames are followed, keeping every identity.
//!
//! The rules take the graphs that already map the table, with the table's
//! canonical name, so they need no storage or session access.

use cassie_core::catalog::property_graph::{GraphKeyColumn, GraphLabelMeta, PropertyGraphMeta};
use cassie_core::catalog::scope::local_name;
use cassie_runtime::{CassieError, DiagnosticError};

const DEPENDENT_OBJECTS: &str = "2BP01";
const UNSUPPORTED: &str = "0A000";

/// Display names of the graphs that depend on something, for the error detail.
fn dependent_detail(graphs: &[PropertyGraphMeta]) -> String {
    let names = graphs
        .iter()
        .map(|graph| format!("property graph {}", local_name(&graph.name)))
        .collect::<Vec<_>>()
        .join(", ");
    format!("dependent objects: {names}")
}

/// The error for a change to `subject` that the `graphs` depend on.
#[must_use]
pub fn dependency_error(subject: &str, graphs: &[PropertyGraphMeta], cascade: bool) -> CassieError {
    let diagnostic = if cascade {
        DiagnosticError::new(
            UNSUPPORTED,
            format!("CASCADE cannot remove the property graphs that depend on {subject}"),
        )
    } else {
        DiagnosticError::new(
            DEPENDENT_OBJECTS,
            format!("cannot change {subject} because property graphs depend on it"),
        )
    };
    diagnostic.with_detail(dependent_detail(graphs)).into()
}

/// Whether a mapping of `table` reads `column` as a key, endpoint or property.
#[must_use]
pub fn references_column(graph: &PropertyGraphMeta, table: &str, column: &str) -> bool {
    let same = |candidate: &str| candidate.eq_ignore_ascii_case(column);
    let on_table = |candidate: &str| candidate.eq_ignore_ascii_case(table);
    let labelled = |labels: &[GraphLabelMeta]| {
        labels
            .iter()
            .flat_map(|label| &label.properties)
            .any(|property| same(&property.column))
    };
    graph.references_key_column(table, column)
        || graph
            .vertices
            .iter()
            .any(|vertex| on_table(&vertex.table) && labelled(&vertex.labels))
        || graph
            .edges
            .iter()
            .any(|edge| on_table(&edge.table) && labelled(&edge.labels))
}

/// The key tuples that mappings of `table` declare.
#[must_use]
pub fn mapped_keys<'graph>(
    graph: &'graph PropertyGraphMeta,
    table: &str,
) -> Vec<&'graph [GraphKeyColumn]> {
    graph
        .vertices
        .iter()
        .filter(|vertex| vertex.table.eq_ignore_ascii_case(table))
        .map(|vertex| vertex.key.as_slice())
        .chain(
            graph
                .edges
                .iter()
                .filter(|edge| edge.table.eq_ignore_ascii_case(table))
                .map(|edge| edge.key.as_slice()),
        )
        .collect()
}

/// Rejects dropping `canonical`, which the `graphs` map.
///
/// # Errors
///
/// Returns `2BP01`, or `0A000` when `cascade` would remove the graphs.
pub fn reject_table_drop(
    canonical: &str,
    graphs: &[PropertyGraphMeta],
    cascade: bool,
) -> Result<(), CassieError> {
    if graphs.is_empty() {
        return Ok(());
    }
    let subject = format!("table {}", local_name(canonical));
    Err(dependency_error(&subject, graphs, cascade))
}

/// Rejects dropping or retyping `column` of `canonical` when a mapping reads it.
///
/// # Errors
///
/// Returns `2BP01`, or `0A000` when `cascade` would remove the graphs.
pub fn reject_column_change(
    canonical: &str,
    column: &str,
    graphs: &[PropertyGraphMeta],
    cascade: bool,
) -> Result<(), CassieError> {
    let reading = graphs
        .iter()
        .filter(|graph| references_column(graph, canonical, column))
        .cloned()
        .collect::<Vec<_>>();
    if reading.is_empty() {
        return Ok(());
    }
    let subject = format!("column {column} of table {}", local_name(canonical));
    Err(dependency_error(&subject, &reading, cascade))
}

/// Rejects making the mapped key column `column` of `canonical` nullable.
///
/// # Errors
///
/// Returns `2BP01` when a mapped key includes `column`.
pub fn reject_key_nullable(
    canonical: &str,
    column: &str,
    graphs: &[PropertyGraphMeta],
) -> Result<(), CassieError> {
    let keyed = graphs
        .iter()
        .filter(|graph| {
            mapped_keys(graph, canonical).iter().any(|key| {
                key.iter()
                    .any(|part| part.name.eq_ignore_ascii_case(column))
            })
        })
        .cloned()
        .collect::<Vec<_>>();
    if keyed.is_empty() {
        return Ok(());
    }
    let subject = format!(
        "the NOT NULL constraint of key column {column} of table {}",
        local_name(canonical)
    );
    Err(dependency_error(&subject, &keyed, false))
}

/// Rejects a constraint or index removal that leaves a mapped key of `canonical`
/// unbacked. `key_backed` reports whether a key still has a non-partial unique
/// key on exactly its columns, all of them NOT NULL, after the removal.
///
/// # Errors
///
/// Returns `2BP01` when a mapped key is no longer backed.
pub fn reject_unbacked_keys(
    canonical: &str,
    graphs: &[PropertyGraphMeta],
    key_backed: impl Fn(&[GraphKeyColumn]) -> bool,
) -> Result<(), CassieError> {
    if graphs.is_empty() {
        return Ok(());
    }
    let unbacked = graphs
        .iter()
        .filter(|graph| {
            mapped_keys(graph, canonical)
                .iter()
                .any(|key| !key_backed(key))
        })
        .cloned()
        .collect::<Vec<_>>();
    if unbacked.is_empty() {
        return Ok(());
    }
    let subject = format!("the key of table {}", local_name(canonical));
    Err(dependency_error(&subject, &unbacked, false))
}

/// Applies `next` to `value`, reporting whether the value changed.
pub fn rewrite(value: &mut String, next: impl FnOnce(&str) -> Option<String>) -> bool {
    match next(value) {
        Some(next) if next != *value => {
            *value = next;
            true
        }
        _ => false,
    }
}

/// Repoints every mapped table of `graph` through `next`, reporting any change.
pub fn rewrite_tables(
    graph: &mut PropertyGraphMeta,
    mut next: impl FnMut(&str) -> Option<String>,
) -> bool {
    let mut changed = false;
    for vertex in &mut graph.vertices {
        changed |= rewrite(&mut vertex.table, &mut next);
    }
    for edge in &mut graph.edges {
        changed |= rewrite(&mut edge.table, &mut next);
    }
    changed
}
