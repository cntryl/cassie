//! Index lifecycle commands keep their admitted output ahead of mutation.
use super::super::schema_creation::copy_jsonb_index_generation;
use super::{
    catalog, empty_command, refresh_table_cardinality_stats, schema_constraint_helpers,
    schema_foreign_keys, Cassie, QueryError,
};
use crate::catalog::CatalogQueryIndexes;
use crate::sql::ast::{
    AlterIndexOperation, AlterIndexStatement, DropIndexStatement, ReindexStatement, ReindexTarget,
};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::QueryResult;
use cassie_storage::adapter::error::CatalogObjectKind as StorageCatalogObjectKind;
use cassie_storage::StorageError;

pub(in crate::executor::execution) fn alter_index_storage_parameters(
    cassie: &Cassie,
    statement: &AlterIndexStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    if let AlterIndexOperation::Rename { new_name } = &statement.operation {
        return super::scalar_index_rename::rename(cassie, statement, new_name, controls);
    }
    let output = empty_command("ALTER INDEX", controls)?;
    if statement.collection.trim().is_empty() {
        if statement.if_exists {
            return Ok(output);
        }
        return Err(QueryError::General(
            "ALTER INDEX was not bound to an existing index".to_string(),
        ));
    }
    if cassie
        .midge
        .get_index(&statement.collection, &statement.name)
        .ok()
        .flatten()
        .is_some_and(|index| index.kind == catalog::IndexKind::FullText)
    {
        return alter_fulltext_index(cassie, statement, output);
    }
    let updated = cassie.midge.update_index_metadata(
        &statement.collection,
        &statement.name,
        |metadata| {
            if metadata.kind != catalog::IndexKind::Scalar
                || !metadata.access_method().eq_ignore_ascii_case("btree")
            {
                return Err(StorageError::Unsupported(
                    "ALTER INDEX storage parameters are supported only for scalar btree indexes"
                        .to_string(),
                ));
            }
            match &statement.operation {
                AlterIndexOperation::Rename { .. } => {
                    unreachable!("rename is dispatched separately")
                }
                AlterIndexOperation::Set(options) => {
                    metadata.options.extend(options.clone());
                }
                AlterIndexOperation::Reset(options) => {
                    for option in options {
                        metadata.options.remove(option);
                    }
                }
            }
            Ok(())
        },
        |updated| register_updated_index(cassie, statement, updated),
    );
    match updated {
        Ok(()) => Ok(output),
        Err(StorageError::CatalogObjectNotFound {
            kind: StorageCatalogObjectKind::Index,
            ..
        }) if statement.if_exists => Ok(output),
        Err(error) => Err(QueryError::General(error.to_string())),
    }
}

/// Storage reports an index under its canonical collection name (for example
/// `postgres.public.t`) while the catalog keys it by the relation spelling the
/// statement was bound to (`t`). Re-registering the storage spelling would add a
/// second catalog entry beside the original, so keep the catalog's spelling.
fn register_updated_index(
    cassie: &Cassie,
    statement: &AlterIndexStatement,
    mut updated: catalog::IndexMeta,
) {
    if let Some(existing) = cassie
        .catalog
        .get_index(&statement.collection, &statement.name)
    {
        updated.collection = existing.collection;
    }
    cassie.catalog.register_index(updated);
}

/// Full-text `ALTER INDEX` only changes analyzer options; the rebuild and the
/// generation switch live in `Midge::alter_fulltext_index_analyzer`.
fn alter_fulltext_index(
    cassie: &Cassie,
    statement: &AlterIndexStatement,
    output: QueryResult,
) -> Result<QueryResult, QueryError> {
    cassie
        .midge
        .alter_fulltext_index_analyzer(
            &statement.collection,
            &statement.name,
            |options| {
                match &statement.operation {
                    AlterIndexOperation::Set(values) => options.extend(values.clone()),
                    AlterIndexOperation::Reset(names) => {
                        for name in names {
                            options.remove(name);
                        }
                    }
                    AlterIndexOperation::Rename { .. } => {
                        unreachable!("rename is dispatched separately")
                    }
                }
                let requested: Vec<&String> = match &statement.operation {
                    AlterIndexOperation::Set(values) => values.keys().collect(),
                    AlterIndexOperation::Reset(names) => names.iter().collect(),
                    AlterIndexOperation::Rename { .. } => Vec::new(),
                };
                if let Some(key) = requested.into_iter().find(|key| {
                    !matches!(
                        key.as_str(),
                        "boost"
                            | "k1"
                            | "b"
                            | "analyzer"
                            | "case_folding"
                            | "stop_words"
                            | "stemming"
                            | "synonyms"
                            | "accent_folding"
                            | "tokenizer"
                            | "analyzer_version"
                    )
                }) {
                    return Err(StorageError::Unsupported(format!(
                        "unsupported fulltext index option '{key}'"
                    )));
                }
                Ok(())
            },
            |updated| register_updated_index(cassie, statement, updated),
        )
        .map_err(|error| QueryError::General(error.to_string()))?;
    Ok(output)
}

pub(in crate::executor::execution) fn drop_index(
    cassie: &Cassie,
    statement: &DropIndexStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let output = empty_command("DROP INDEX", controls)?;
    drop_one_index(
        cassie,
        &statement.table,
        &statement.name,
        statement.if_exists,
    )?;
    for target in &statement.additional {
        drop_one_index(cassie, &target.table, &target.name, statement.if_exists)?;
    }
    Ok(output)
}

fn drop_one_index(
    cassie: &Cassie,
    table: &str,
    name: &str,
    if_exists: bool,
) -> Result<(), QueryError> {
    if table.trim().is_empty() {
        if if_exists {
            return Ok(());
        }
        return Err(QueryError::General(
            "DROP INDEX was not bound to an owning table".to_string(),
        ));
    }
    let index = cassie.catalog.get_index(table, name);

    if if_exists && index.is_none() {
        return Ok(());
    }

    if let Some(index) = index.as_ref() {
        schema_foreign_keys::reject_referenced_unique_index_drop(cassie, table, index)?;
        schema_constraint_helpers::reject_constraint_index_drop(cassie, table, &index.name)?;
        crate::executor::execution::property_graph_dependents::reject_unbacked_keys(
            cassie,
            table,
            &cassie.catalog.get_constraints(table),
            &[index.name.as_str()],
        )?;
    }

    if let Some(index) = index.as_ref() {
        // A repair that startup refused for the index has nothing left to report.
        let repair = if matches!(index.kind, catalog::IndexKind::Vector) {
            cassie.catalog.unregister_vector_index(table, &index.field);
            format!("ivfflat_repair:{}", index.field)
        } else {
            format!("time_series_repair:{}", index.name)
        };
        cassie
            .catalog
            .unregister_maintenance_debt(&index.collection, &repair);
    }
    cassie
        .midge
        .defer_drop_index(table, name, cassie.runtime.schema_epoch())
        .map_err(|error| QueryError::General(error.to_string()))?;
    cassie.catalog.unregister_index(table, name);
    refresh_table_cardinality_stats(cassie, table)
}

pub(in crate::executor::execution) fn reindex(
    cassie: &Cassie,
    statement: &ReindexStatement,
    controls: &QueryExecutionControls,
) -> Result<QueryResult, QueryError> {
    let output = empty_command("REINDEX", controls)?;
    match &statement.target {
        ReindexTarget::Index { collection, name } => {
            let index = cassie
                .midge
                .get_index(collection, name)
                .map_err(|error| QueryError::General(error.to_string()))?
                .ok_or_else(|| {
                    QueryError::General(format!("index '{name}' disappeared before REINDEX"))
                })?;
            if index.kind != catalog::IndexKind::Scalar {
                return Err(QueryError::General(
                    "REINDEX INDEX currently supports scalar indexes only".to_string(),
                ));
            }
            reindex_scalar(cassie, collection, &index)?;
        }
        ReindexTarget::Table { name } => {
            cassie
                .midge
                .with_collection_gates(std::slice::from_ref(name), || {
                    if !cassie.catalog.exists(name)
                        && !cassie.catalog.is_sql_materialized_view(name)
                    {
                        return Err(StorageError::CollectionNotFound(name.clone()));
                    }
                    let collection = cassie
                        .catalog
                        .materialized_view_output_collection(name)
                        .unwrap_or_else(|| name.clone());
                    if cassie
                        .catalog
                        .list_indexes(&collection)
                        .iter()
                        .any(|index| index.kind != catalog::IndexKind::Scalar)
                    {
                        return Err(StorageError::Unsupported(
                            "REINDEX TABLE currently supports scalar indexes only".to_string(),
                        ));
                    }
                    let storage_collection = cassie.midge.canonical_collection_name(&collection);
                    for index in cassie.midge.list_indexes()? {
                        if index.collection == storage_collection
                            && index.kind == catalog::IndexKind::Scalar
                        {
                            reindex_scalar(cassie, &collection, &index)?;
                        }
                    }
                    Ok::<_, StorageError>(())
                })
                .map_err(QueryError::from)?;
        }
    }
    Ok(output)
}

fn reindex_scalar(
    cassie: &Cassie,
    logical_collection: &str,
    index: &catalog::IndexMeta,
) -> Result<(), StorageError> {
    if index.is_outdated() {
        let logical = cassie.catalog.get_index(logical_collection, &index.name);
        return cassie
            .rebuild_outdated_index(logical.as_ref().unwrap_or(index))
            .map_err(|error| StorageError::EngineCallback(Box::new(error)));
    }
    cassie.midge.reindex_scalar_index_for_index(index)?;
    if index.unique
        && index.jsonb_key_version().is_none()
        && cassie.catalog.index_has_jsonb_keys(index)
    {
        let logical = cassie
            .catalog
            .list_indexes(logical_collection)
            .into_iter()
            .find(|candidate| candidate.name == index.name);
        if let (Some(mut logical), Some(rebuilt)) = (
            logical,
            cassie.midge.get_index(&index.collection, &index.name)?,
        ) {
            if rebuilt.storage_id() != index.storage_id() {
                copy_jsonb_index_generation(&mut logical, &rebuilt)?;
                cassie.catalog.register_index(logical);
            }
        }
    }
    Ok(())
}
