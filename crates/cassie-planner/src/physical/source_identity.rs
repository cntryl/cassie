//! Physical collection identity independent of the visible relation namespace.
use cassie_sql::ast::QuerySource;

/// Alias wrappers preserve an otherwise admitted collection source.
/// CTEs, derived queries, joins and functions retain their own capability boundary.
#[must_use]
pub fn physical_collection<A: Clone + std::fmt::Debug>(source: &QuerySource<A>) -> Option<&str> {
    match source {
        QuerySource::Collection(name) => Some(name.as_str()),
        QuerySource::Aliased { source, .. } => physical_collection(source),
        _ => None,
    }
}
