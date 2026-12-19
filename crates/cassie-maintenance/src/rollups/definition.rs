//! Definition-level checks for stored rollups.

use cassie_catalog::catalog::RollupMeta;

/// Rejects a stored rollup whose definition format this build cannot maintain.
///
/// # Errors
///
/// Returns a message asking the operator to drop and recreate the rollup when
/// its stored version differs from [`RollupMeta::CURRENT_VERSION`].
pub fn ensure_current_format(meta: &RollupMeta) -> Result<(), String> {
    if meta.version != RollupMeta::CURRENT_VERSION {
        return Err(format!(
            "rollup '{}' uses unsupported definition version {}; drop and recreate it",
            meta.name, meta.version
        ));
    }
    Ok(())
}

/// Reports whether two stored rollup definitions are identical in every field
/// that determines the output rows.
#[must_use]
pub fn same_definition(left: &RollupMeta, right: &RollupMeta) -> bool {
    left.name == right.name
        && left.source_collection == right.source_collection
        && left.output_collection == right.output_collection
        && left.timestamp_field == right.timestamp_field
        && left.bucket_width == right.bucket_width
        && left.origin == right.origin
        && left.bucket_expr == right.bucket_expr
        && left.group_keys == right.group_keys
        && left.aggregates == right.aggregates
        && left.filter_expr == right.filter_expr
        && left.version == right.version
        && left.output_key_format == right.output_key_format
}
