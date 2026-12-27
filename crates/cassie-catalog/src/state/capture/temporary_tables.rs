//! Publication of a change that touches only the temporary tables of its session.
//!
//! No other session reads or changes them, so whatever was published since the
//! transaction began leaves the change valid. COMMIT checks the permanent tables
//! that the transaction wrote to by itself.

use cassie_core::catalog::scope::{is_temporary_schema, relation_schema_name, DatabaseMeta};

use super::rebase::{independent_row_type, publication_guards, visit_changed};
use super::CatalogReadGuards;
use crate::snapshot::{
    matches_map, name_may_belong_to, sequence_definition_exact_eq, ExactMetadataEq,
    SnapshotControls,
};
use crate::state::CatalogState;

/// Reports whether the staged change concerns only temporary tables and can be
/// published over the live catalog.
///
/// # Errors
/// Returns the caller's interruption or accounting error.
#[doc(hidden)]
pub fn can_rebase_temporary_tables<A, C>(
    live_state: &CatalogState<A>,
    base_state: &CatalogState<A>,
    staged_state: &CatalogState<A>,
    owner: &DatabaseMeta,
    controls: &C,
) -> Result<bool, C::Error>
where
    A: Clone,
    C: SnapshotControls<ExpressionAttachment = A>,
{
    let (live, base, staged) = publication_guards(live_state, base_state, staged_state, controls)?;
    Ok(
        base.changes_only_temporary_tables(&staged, owner, controls)?
            && staged.new_index_identities_are_free(&base, &live, &owner.name, controls)?,
    )
}

fn is_temporary(relation: &str) -> bool {
    is_temporary_schema(&relation_schema_name(relation))
}

impl<A: Clone> CatalogReadGuards<'_, A> {
    fn changes_only_temporary_tables<C>(
        &self,
        staged: &Self,
        owner: &DatabaseMeta,
        controls: &C,
    ) -> Result<bool, C::Error>
    where
        C: SnapshotControls<ExpressionAttachment = A>,
    {
        let database = owner.name.as_str();
        let relation = |name: &str| name_may_belong_to(name, database, false);
        macro_rules! temporary {
            ($field:ident, $include:expr, $equal:path, $visit:expr) => {
                if !visit_changed(
                    &self.$field,
                    &staged.$field,
                    $include,
                    $equal,
                    controls,
                    $visit,
                )? {
                    return Ok(false);
                }
            };
            ($field:ident) => {
                temporary!(
                    $field,
                    |key, _| relation(key),
                    ExactMetadataEq::exact_eq,
                    |key, _| Ok(is_temporary(key))
                );
            };
        }
        if !self.matches_untracked_dependencies(staged, owner, controls)? {
            return Ok(false);
        }
        temporary!(collections);
        temporary!(cardinality);
        temporary!(projections);
        temporary!(
            schemas,
            |key, _| relation(key),
            ExactMetadataEq::exact_eq,
            |key, schema| Ok(is_temporary(key) && independent_row_type(schema, controls)?)
        );
        temporary!(
            indexes,
            |_, value| relation(&value.collection),
            ExactMetadataEq::exact_eq,
            |_, index| Ok(is_temporary(&index.collection))
        );
        temporary!(
            constraints,
            |key, _| relation(key),
            ExactMetadataEq::exact_eq,
            |key, constraints| {
                let mut sequences = constraints
                    .iter()
                    .filter_map(|constraint| constraint.default_sequence.as_deref());
                Ok(is_temporary(key) && sequences.all(is_temporary))
            }
        );
        temporary!(
            sequences,
            |key, _| relation(key),
            sequence_definition_exact_eq,
            |key, _| Ok(is_temporary(key))
        );
        Ok(matches_map(
            &self.namespaces,
            &staged.namespaces,
            |key, _| name_may_belong_to(key, database, true),
            ExactMetadataEq::exact_eq,
            controls,
        )? && matches_map(
            &self.object_comments,
            &staged.object_comments,
            |_, value| value.address.database.eq_ignore_ascii_case(database),
            ExactMetadataEq::exact_eq,
            controls,
        )?)
    }
}
