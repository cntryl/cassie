//! SQL hash coverage constrained by the same native read snapshot as the statement.

use super::virtual_views_completion::View;
use super::{virtual_views_projections, VirtualRow};
use crate::catalog::{
    relation_belongs_to_database, ProjectionKind, ProjectionMeta, ProjectionVerificationState,
};
use cassie_runtime::CassieError;
use cassie_storage::adapter::{Midge, StoredHashState};

pub(super) fn rows(view: &View<'_>) -> Option<Result<Vec<VirtualRow>, CassieError>> {
    let build = virtual_views_projections::hash_observer_row_factory(view.name)?;
    if view
        .session
        .is_some_and(|session| crate::app::session_is_unprivileged(view.catalog, session))
    {
        return Some(Ok(Vec::new()));
    }

    let rows = view
        .catalog
        .list_projection_metadata()
        .into_iter()
        .filter(|metadata| {
            view.database
                .is_none_or(|database| relation_belongs_to_database(&metadata.collection, database))
        })
        .map(|mut metadata| {
            if metadata.kind == ProjectionKind::Collection
                && metadata.materialized.is_none()
                && view
                    .catalog
                    .collection_storage_id(&metadata.collection)
                    .is_some()
            {
                observe_hashes(view.midge, &mut metadata)?;
            }
            Ok(build(metadata))
        })
        .collect();
    Some(rows)
}

fn observe_hashes(midge: &Midge, metadata: &mut ProjectionMeta) -> Result<(), CassieError> {
    let hashes = &mut metadata.hashes;
    if [&hashes.rows, &hashes.ranges, &hashes.root]
        .into_iter()
        .all(|coverage| {
            coverage.state == ProjectionVerificationState::Incomplete && coverage.digest.is_none()
        })
    {
        return Ok(());
    }

    let (pending, root) = midge.root_hash_observation(&metadata.collection)?;
    // Coarse stale diagnostics can retain counts without a native root.
    let claimed_state = match hashes.root.state {
        ProjectionVerificationState::Current => Some(StoredHashState::Current),
        ProjectionVerificationState::Empty if hashes.root.digest.is_some() => {
            Some(StoredHashState::Empty)
        }
        _ => None,
    };
    let root_matches = claimed_state.is_none_or(|claimed| {
        root.is_some_and(|root| {
            root.state == claimed && Some(root.digest.as_str()) == hashes.root.digest.as_deref()
        })
    });
    if pending || !root_matches {
        for coverage in [&mut hashes.rows, &mut hashes.ranges, &mut hashes.root] {
            coverage.state = ProjectionVerificationState::Incomplete;
            coverage.digest = None;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::app::{Cassie, CassieSession};
    use crate::types::Value;
    use cassie_storage::adapter::{DocumentWriteBatchOptions, DocumentWriteOp, StoredHashState};

    fn read_projection_views(cassie: &Cassie, session: &CassieSession) -> [Vec<Vec<Value>>; 2] {
        [
            "SELECT row_state, range_state, root_state, root_digest FROM pg_catalog.pg_projection_hashes",
            "SELECT root_state FROM pg_catalog.pg_projection_operations",
        ]
        .map(|sql| {
            cassie
                .execute_sql(session, sql, Vec::new())
                .expect("read projection diagnostics")
                .rows()
                .to_vec()
        })
    }

    /// Refs #1630.
    #[test]
    fn should_hide_cached_projection_hashes_without_matching_native_authority() {
        // Arrange
        let cassie =
            Cassie::new_in_memory_with_config(crate::config::CassieRuntimeConfig::default())
                .expect("create memory Cassie");
        cassie.startup().expect("start Cassie");
        let session = cassie.create_session("root", None);
        for sql in [
            "CREATE TABLE view_pending_docs (title TEXT)",
            "INSERT INTO view_pending_docs (title) VALUES ('before')",
        ] {
            cassie
                .execute_sql(&session, sql, Vec::new())
                .expect("seed source");
        }
        let collection = cassie.midge.canonical_collection_name("view_pending_docs");
        let previous = cassie
            .midge
            .root_hash(&collection)
            .expect("read baseline hash")
            .expect("baseline root");
        let text = |value: &str| Value::String(value.to_owned());
        assert_eq!(
            read_projection_views(&cassie, &session),
            [
                vec![vec![
                    text("current"),
                    text("current"),
                    text("current"),
                    text(&previous.digest)
                ]],
                vec![vec![text("current")]],
            ],
        );
        let mut options =
            DocumentWriteBatchOptions::buffered(cassie.midge.write_options_buffered());
        options.refresh_after_commit = false;
        cassie
            .midge
            .apply_document_write_batch_with_options(
                &collection,
                vec![DocumentWriteOp::Put {
                    id: "after".to_owned(),
                    payload: serde_json::json!({"title": "after"}),
                }],
                &options,
            )
            .expect("commit rows without updating the engine catalog");

        // Act
        let pending = read_projection_views(&cassie, &session);
        cassie
            .midge
            .retry_maintenance_debt()
            .expect("repair durable debt");
        let new_root = cassie
            .midge
            .root_hash(&collection)
            .expect("read repaired hash")
            .expect("repaired root");
        let repaired_with_old_catalog = read_projection_views(&cassie, &session);

        // Assert
        assert_eq!(new_root.state, StoredHashState::Current);
        assert_ne!(new_root.digest, previous.digest);
        let cached = cassie
            .catalog
            .get_projection_metadata(&collection)
            .expect("cached projection");
        assert_eq!(
            cached.hashes.root.digest.as_deref(),
            Some(previous.digest.as_str())
        );
        let expected = [
            vec![vec![
                text("incomplete"),
                text("incomplete"),
                text("incomplete"),
                text(""),
            ]],
            vec![vec![text("incomplete")]],
        ];
        assert_eq!(pending, expected);
        assert_eq!(repaired_with_old_catalog, expected);
    }
}
