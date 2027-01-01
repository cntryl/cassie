use super::{catalog, primary_key_indexes, Cassie, FieldSchema, QueryError, Schema};
use crate::catalog::CatalogQueryIndexes;
use crate::catalog::{
    DefaultSequenceOwnership, FieldConstraint, IndexKind, IndexMeta, NotNullOwnership,
};
use crate::sql::ast::{CreateIndexStatement, CreateTableStatement};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_runtime::CatalogObjectKind;
use cassie_runtime::QueryResult;
use std::collections::HashSet;

#[cfg(test)]
thread_local! {
    static CHECKPOINT_DDL_STAGE_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn install_checkpoint_ddl_stage_hook(hook: impl FnOnce() + 'static) {
    CHECKPOINT_DDL_STAGE_HOOK.with(|slot| {
        assert!(slot.borrow().is_none());
        *slot.borrow_mut() = Some(Box::new(hook));
    });
}

#[cfg(test)]
fn after_checkpoint_ddl_storage_staged() {
    let hook = CHECKPOINT_DDL_STAGE_HOOK.with(|slot| slot.borrow_mut().take());
    if let Some(hook) = hook {
        hook();
    }
}

#[derive(Clone, Copy, Default)]
struct TableLikeCopyOptions {
    defaults: TableLikeCopyState,
    constraints: TableLikeCopyState,
    identity: TableLikeCopyState,
    generated: TableLikeCopyState,
    indexes: TableLikeCopyState,
    comments: TableLikeCopyState,
    storage: TableLikeCopyState,
    compression: TableLikeCopyState,
}

#[derive(Clone, Copy, Default)]
enum TableLikeCopyState {
    #[default]
    Excluded,
    Included,
}

impl TableLikeCopyState {
    const fn from_enabled(enabled: bool) -> Self {
        if enabled {
            Self::Included
        } else {
            Self::Excluded
        }
    }

    const fn is_included(self) -> bool {
        matches!(self, Self::Included)
    }
}

impl TableLikeCopyOptions {
    fn set(&mut self, feature: crate::sql::ast::CreateTableLikeFeature, enabled: bool) {
        use crate::sql::ast::CreateTableLikeFeature;

        match feature {
            CreateTableLikeFeature::All => {
                let state = TableLikeCopyState::from_enabled(enabled);
                self.defaults = state;
                self.constraints = state;
                self.identity = state;
                self.generated = state;
                self.indexes = state;
                self.comments = state;
                self.storage = state;
                self.compression = state;
            }
            CreateTableLikeFeature::Defaults => {
                self.defaults = TableLikeCopyState::from_enabled(enabled);
            }
            CreateTableLikeFeature::Constraints => {
                self.constraints = TableLikeCopyState::from_enabled(enabled);
            }
            CreateTableLikeFeature::Identity => {
                self.identity = TableLikeCopyState::from_enabled(enabled);
            }
            CreateTableLikeFeature::Indexes => {
                self.indexes = TableLikeCopyState::from_enabled(enabled);
            }
            CreateTableLikeFeature::Comments => {
                self.comments = TableLikeCopyState::from_enabled(enabled);
            }
            CreateTableLikeFeature::Storage => {
                self.storage = TableLikeCopyState::from_enabled(enabled);
            }
            CreateTableLikeFeature::Compression => {
                self.compression = TableLikeCopyState::from_enabled(enabled);
            }
            CreateTableLikeFeature::Generated => {
                self.generated = TableLikeCopyState::from_enabled(enabled);
            }
            // Cassie has no extended statistics, so there are none to copy.
            CreateTableLikeFeature::Statistics => {}
        }
    }
}

pub(super) struct CreationOutcome {
    pub(super) result: QueryResult,
    pub(super) created: bool,
}

impl CreationOutcome {
    pub(super) fn created(result: QueryResult) -> Self {
        Self {
            result,
            created: true,
        }
    }

    pub(super) fn unchanged(
        command: &str,
        controls: &QueryExecutionControls,
    ) -> Result<Self, QueryError> {
        Ok(Self {
            result: super::command_output::empty(command, controls)?,
            created: false,
        })
    }
}

pub(super) fn create_table(
    cassie: &Cassie,
    statement: &CreateTableStatement,
    controls: &QueryExecutionControls,
) -> Result<CreationOutcome, QueryError> {
    let table = statement.table.to_string();
    let mut gated_collections = vec![table.clone()];
    if let Some(like) = statement.like.as_ref() {
        gated_collections.push(like.source.to_string());
    }
    cassie.midge.with_collection_gates(&gated_collections, || {
        create_table_gated(cassie, statement, &table, controls)
    })
}

fn initial_table_indexes(
    table: &str,
    constraints: &[FieldConstraint],
    additional_like_indexes: Vec<IndexMeta>,
) -> Vec<IndexMeta> {
    let mut initial_indexes = primary_key_indexes(table, constraints);
    initial_indexes.extend(catalog::composite_primary_key_indexes(table, constraints));
    initial_indexes.extend(catalog::unique_constraint_indexes(table, constraints));
    initial_indexes.extend(additional_like_indexes);
    initial_indexes
}

fn assign_index_catalog_oid(cassie: &Cassie, index: &mut IndexMeta) -> Result<(), QueryError> {
    if index.catalog_oid().is_none() {
        let oid = catalog::object_identity::normal_oid(cassie.midge.allocate_object_id()?)
            .ok_or_else(|| CassieError::Execution("index catalog OID space exhausted".into()))?;
        index.set_catalog_oid_if_missing(oid);
    }
    Ok(())
}

/// Reuses an installed index's identity when constraint DDL republishes it.
pub(super) fn preserve_or_assign_index_catalog_oid(
    cassie: &Cassie,
    index: &mut IndexMeta,
) -> Result<(), QueryError> {
    if cassie
        .catalog
        .get_index(&index.collection, &index.name)
        .is_some()
    {
        if let Some(stored) = cassie.midge.get_index(&index.collection, &index.name)? {
            if let Some(oid) = stored.catalog_oid() {
                index.set_catalog_oid_if_missing(oid);
            }
            // Keep an installed, uncollided legacy identity unassigned on disk.
            return Ok(());
        }
    }
    assign_index_catalog_oid(cassie, index)
}

/// Preserves planner-visible names and annotations while copying the new
/// JSONB generation identity from the owning storage record.
pub(super) fn copy_jsonb_index_generation(
    index: &mut IndexMeta,
    stored: &IndexMeta,
) -> Result<(), cassie_storage::StorageError> {
    if stored.jsonb_key_version() == Some("1") {
        let (Some(relation), Some(generation)) = (stored.relation_id(), stored.storage_id()) else {
            return Err(cassie_storage::StorageError::Parse(format!(
                "JSONB index '{}' has no published physical identity",
                stored.name,
            )));
        };
        index.set_storage_ids(relation, generation);
        index
            .set_reservation_generation(generation)
            .map_err(cassie_storage::StorageError::Parse)?;
        index.use_exact_jsonb_keys();
    }
    Ok(())
}

pub(super) fn refresh_jsonb_index_generation(
    cassie: &Cassie,
    index: &mut IndexMeta,
) -> Result<(), QueryError> {
    if index.unique && cassie.catalog.index_has_jsonb_keys(index) {
        if let Some(stored) = cassie.midge.get_index(&index.collection, &index.name)? {
            copy_jsonb_index_generation(index, &stored)?;
        }
    }
    Ok(())
}

/// Persists the indexes of a new table. A retry after a failed publication
/// completes the journal the earlier attempt prepared rather than reusing its
/// index name.
fn persist_initial_indexes(
    cassie: &Cassie,
    indexes: &mut [catalog::IndexMeta],
) -> Result<(), QueryError> {
    // The table exists by now. Its indexes are built to the end, so that no
    // deadline or cancel request leaves a unique constraint without one.
    let _completion = crate::midge::adapter::PublicationControlScope::terminal_completion();
    for index in indexes {
        let recovered = cassie
            .midge
            .recover_prepared_index_with_held_collection_gate(&index.collection, &index.name)
            .map_err(|error| QueryError::General(error.to_string()))?;
        preserve_or_assign_index_catalog_oid(cassie, index)?;
        if !recovered {
            cassie
                .midge
                .put_index_with_held_collection_gate(index)
                .map_err(QueryError::from)?;
        }
    }
    Ok(())
}

fn create_table_gated(
    cassie: &Cassie,
    statement: &CreateTableStatement,
    table: &str,
    controls: &QueryExecutionControls,
) -> Result<CreationOutcome, QueryError> {
    if statement.if_not_exists
        && (cassie.catalog.relation_exists(table) || cassie.catalog.composite_type_exists(table))
    {
        return CreationOutcome::unchanged("CREATE TABLE", controls);
    }
    if cassie.catalog.relation_exists(table) {
        return Err(CassieError::CatalogObjectAlreadyExists {
            kind: CatalogObjectKind::Relation,
            name: table.to_string(),
        }
        .into());
    }

    let (fields, constraints, schema) = prepare_table_definition(cassie, statement, table)?;
    let additional_like_indexes = statement
        .like
        .as_ref()
        .map(|like| copy_table_like_indexes(cassie, table, like, &constraints))
        .transpose()?
        .unwrap_or_default();
    let mut collection_meta =
        catalog::CollectionMeta::new_with_storage_mode(table, None, statement.storage_mode);
    let table_sequences = prepare_table_sequences(cassie, statement, fields)?;
    let mut initial_indexes = initial_table_indexes(table, &constraints, additional_like_indexes);
    let copied_comments = prepare_like_column_comments(cassie, statement)?;
    let mut published_comments = Vec::new();
    let output = super::command_output::empty("CREATE TABLE", controls)?;
    if statement.like.is_some() {
        for index in &mut initial_indexes {
            assign_index_catalog_oid(cassie, index)?;
        }
        let Some((storage_id, comments)) = cassie
            .midge
            .create_collection_with_meta_constraints_sequences_and_indexes_if_absent(
                table,
                &schema,
                &collection_meta,
                &constraints,
                &table_sequences,
                (&initial_indexes, &copied_comments),
            )
            .map_err(QueryError::from)?
        else {
            if statement.if_not_exists {
                return CreationOutcome::unchanged("CREATE TABLE", controls);
            }
            return Err(CassieError::CatalogObjectAlreadyExists {
                kind: CatalogObjectKind::Relation,
                name: table.to_string(),
            }
            .into());
        };
        collection_meta.storage_id = storage_id;
        published_comments = comments;
    } else {
        collection_meta.storage_id = cassie
            .midge
            .create_collection_with_meta(table, &schema, &collection_meta)
            .map_err(QueryError::from)?;
        cassie
            .midge
            .save_constraints(table, constraints.as_slice())
            .map_err(|error| QueryError::General(error.to_string()))?;
    }
    restore_created_row_type_ids(cassie, table, &mut collection_meta)?;
    if statement.like.is_none() {
        persist_initial_indexes(cassie, &mut initial_indexes)?;
    }
    if statement.like.is_some() {
        super::sequence_command::register_created_sequences(cassie, table_sequences);
    } else {
        super::sequence_command::persist_created_sequences(cassie, table_sequences)?;
    }
    #[cfg(test)]
    after_checkpoint_ddl_storage_staged();
    cassie.catalog.register_collection_meta_with_constraints(
        collection_meta,
        schema
            .fields
            .into_iter()
            .map(|field| (field.name, field.data_type))
            .collect(),
        constraints,
    );
    for mut index in initial_indexes {
        refresh_jsonb_index_generation(cassie, &mut index)?;
        cassie.catalog.register_index(index);
    }
    for comment in published_comments {
        cassie
            .metadata_write_catalog
            .register_object_comment(comment);
    }
    if statement.like.is_none() {
        super::schema_command::refresh_table_cardinality_stats(cassie, table)?;
    }
    Ok(CreationOutcome::created(output))
}

fn restore_created_row_type_ids(
    cassie: &Cassie,
    table: &str,
    collection_meta: &mut catalog::CollectionMeta,
) -> Result<(), QueryError> {
    // Creation paths return only the storage identity; the allocator-backed
    // row-type identities were persisted with the metadata.
    if let Some(stored) = cassie
        .midge
        .collection_metadata(table)
        .map_err(QueryError::from)?
    {
        collection_meta.row_type_object_id = stored.row_type_object_id;
        collection_meta.row_array_object_id = stored.row_array_object_id;
    }
    Ok(())
}

fn prepare_like_column_comments(
    cassie: &Cassie,
    statement: &CreateTableStatement,
) -> Result<Vec<(String, String)>, QueryError> {
    statement
        .like
        .as_ref()
        .filter(|like| table_like_copy_options(like).comments.is_included())
        .map(|like| {
            super::table_like_comments::prepare_column_comments(cassie, like.source.as_ref())
        })
        .transpose()
        .map(Option::unwrap_or_default)
}

fn prepare_table_definition(
    cassie: &Cassie,
    statement: &CreateTableStatement,
    table: &str,
) -> Result<
    (
        Vec<crate::sql::ast::FieldDefinition>,
        Vec<FieldConstraint>,
        Schema,
    ),
    QueryError,
> {
    let fields = if let Some(like) = statement.like.as_ref() {
        copy_table_like_fields(cassie, table, like)?
    } else {
        statement.fields.clone()
    };
    let mut constraints = fields
        .iter()
        .flat_map(|field| field.constraints.iter().cloned())
        .collect::<Vec<_>>();
    super::schema_command::constraint_names::merge_repeated_primary_key(table, &mut constraints);
    super::schema_command::constraint_names::name_created_keys(cassie, table, &mut constraints)?;
    super::schema_command::schema_constraint_helpers::name_constraints(
        table,
        &[],
        &mut constraints,
    )?;
    super::schema_command::schema_constraint_helpers::reject_constraint_relation_name_collisions(
        cassie,
        table,
        &[],
        &constraints,
        &std::collections::BTreeSet::new(),
    )?;
    super::schema_command::schema_constraint_helpers::assign_constraint_identities(
        cassie,
        table,
        &[],
        &mut constraints,
    )?;
    let schema = Schema {
        fields: fields
            .iter()
            .map(|field| FieldSchema {
                name: field.name.clone(),
                data_type: field.data_type.clone(),
                nullable: statement.like.is_none()
                    || !field
                        .constraints
                        .iter()
                        .any(|constraint| constraint.not_null || constraint.primary_key),
            })
            .collect(),
    };
    Ok((fields, constraints, schema))
}

fn prepare_table_sequences(
    cassie: &Cassie,
    statement: &CreateTableStatement,
    fields: Vec<crate::sql::ast::FieldDefinition>,
) -> Result<Vec<crate::catalog::SequenceMeta>, QueryError> {
    let mut sequence_statement = statement.clone();
    sequence_statement.fields = fields;
    let sequences =
        super::sequence_command::prepare_create_table_sequences(cassie, &sequence_statement)?;
    if statement.like.is_some() {
        super::sequence_command::prepare_created_sequences(cassie, sequences)
    } else {
        Ok(sequences)
    }
}

fn copy_table_like_fields(
    cassie: &Cassie,
    table: &str,
    like: &crate::sql::ast::CreateTableLikeClause,
) -> Result<Vec<crate::sql::ast::FieldDefinition>, QueryError> {
    let source = like.source.to_string();
    let source_schema =
        cassie
            .catalog
            .get_schema(&source)
            .ok_or_else(|| CassieError::CatalogObjectNotFound {
                kind: CatalogObjectKind::Relation,
                name: source.clone(),
            })?;
    let source_constraints = cassie.catalog.get_constraints(&source);
    let options = table_like_copy_options(like);

    let primary_key_name = if options.indexes.is_included()
        && source_constraints
            .iter()
            .any(|constraint| constraint.primary_key)
    {
        table_like_primary_key_name(cassie, table)
    } else {
        String::new()
    };

    let mut fields = source_schema
        .fields
        .into_iter()
        .map(|field| {
            copy_table_like_field(
                table,
                field,
                &source_constraints,
                options,
                &primary_key_name,
            )
        })
        .collect::<Vec<_>>();
    let copied = fields.iter_mut().flat_map(|field| &mut field.constraints);
    for constraint in copied.filter(|copied| copied.default_sequence_owned.is_owned()) {
        let Some(sequence) = constraint.default_sequence.as_mut() else {
            continue;
        };
        *sequence =
            catalog::free_sequence_name(&cassie.catalog, sequence, &cassie.default_database)?;
        constraint.default_expression = Some(catalog::canonical_nextval_expression(sequence));
    }
    Ok(fields)
}

/// Copies `STORAGE` and `COMPRESSION` metadata, never an invalid combination
/// for the column's type.
fn copy_like_storage<'a>(
    copied_constraint: &mut FieldConstraint,
    field: &cassie_catalog::FieldMeta,
    field_constraints: &(impl Iterator<Item = &'a FieldConstraint> + Clone),
    options: TableLikeCopyOptions,
) {
    if options.storage.is_included() {
        copied_constraint.storage = field_constraints.clone().find_map(|source| source.storage);
    }
    if options.compression.is_included() {
        copied_constraint.compression = field_constraints
            .clone()
            .find_map(|source| source.compression);
    }
    if crate::catalog::column_storage::validate_column_storage(
        &field.data_type,
        copied_constraint.storage,
        copied_constraint.compression,
    )
    .is_err()
    {
        copied_constraint.storage = None;
        copied_constraint.compression = None;
    }
}

fn copy_table_like_field(
    table: &str,
    field: cassie_catalog::FieldMeta,
    source_constraints: &[FieldConstraint],
    options: TableLikeCopyOptions,
    primary_key_name: &str,
) -> crate::sql::ast::FieldDefinition {
    let field_key = crate::sql::ColumnIdentifierPath::stored_field_key(&field.name);
    let matches_field = |constraint: &&FieldConstraint| {
        crate::sql::ColumnIdentifierPath::stored_field_key(&constraint.field) == field_key
    };
    let field_constraints = source_constraints.iter().filter(matches_field);
    let not_null = field_constraints
        .clone()
        .any(|constraint| constraint.not_null || constraint.primary_key);
    let source_identity = field_constraints
        .clone()
        .find(|constraint| constraint.identity.is_some());
    let source_default = if options.defaults.is_included() {
        field_constraints.clone().find(|constraint| {
            constraint.default_value.is_some() || constraint.default_expression.is_some()
        })
    } else {
        None
    }
    .filter(|_| source_identity.is_none());

    let mut copied_constraint = FieldConstraint::new(field.name.clone());
    if not_null {
        copied_constraint.not_null = true;
        copied_constraint.not_null_ownership = NotNullOwnership::Explicit;
    }
    if let Some(source_default) = source_default {
        copied_constraint
            .default_value
            .clone_from(&source_default.default_value);
        copied_constraint.definition_semantics_version =
            source_default.definition_semantics_version;
        copied_constraint
            .default_expression
            .clone_from(&source_default.default_expression);
        // A sequence-backed default keeps referencing the source's sequence,
        // which the copy shares rather than owns, as in PostgreSQL.
        copied_constraint
            .default_sequence
            .clone_from(&source_default.default_sequence);
    }
    copy_like_storage(&mut copied_constraint, &field, &field_constraints, options);
    let copies = options.generated.is_included();
    let mut generated = field_constraints.clone().filter(|_| copies);
    if let Some(source) = generated.find(|constraint| constraint.generated.is_some()) {
        copied_constraint.generated.clone_from(&source.generated);
        copied_constraint.definition_semantics_version = source.definition_semantics_version;
    }
    if options.identity.is_included() {
        if let Some(source_identity) = source_identity {
            copied_constraint.identity = source_identity.identity;
            copied_constraint
                .identity_options
                .clone_from(&source_identity.identity_options);
            copied_constraint.not_null = true;
            copied_constraint.not_null_ownership =
                copied_constraint.not_null_ownership.with_explicit();
            let sequence = crate::catalog::serial_sequence_name(table, &field.name);
            copied_constraint.default_sequence = Some(sequence.clone());
            copied_constraint.default_sequence_owned = DefaultSequenceOwnership::owned();
            copied_constraint.default_expression =
                Some(crate::catalog::canonical_nextval_expression(&sequence));
        }
    }
    let mut constraints = if copied_constraint.not_null
        || copied_constraint.default_value.is_some()
        || copied_constraint.default_expression.is_some()
        || copied_constraint.default_sequence.is_some()
        || copied_constraint.generated.is_some()
        || copied_constraint.storage.is_some()
        || copied_constraint.compression.is_some()
    {
        vec![copied_constraint]
    } else {
        Vec::new()
    };
    if options.constraints.is_included() {
        constraints.extend(
            field_constraints
                .clone()
                .filter(|constraint| constraint.check.is_some())
                .map(copy_table_like_check_constraint),
        );
    }
    if options.indexes.is_included() {
        constraints.extend(
            field_constraints
                .filter(|constraint| constraint.primary_key || constraint.unique)
                .map(|constraint| {
                    copy_table_like_key_constraint(
                        table,
                        constraint,
                        source_constraints,
                        primary_key_name,
                    )
                }),
        );
    }
    crate::sql::ast::FieldDefinition {
        name: field.name,
        data_type: field.data_type,
        constraints,
    }
}

fn table_like_copy_options(like: &crate::sql::ast::CreateTableLikeClause) -> TableLikeCopyOptions {
    let mut options = TableLikeCopyOptions::default();
    for option in &like.options {
        match option {
            crate::sql::ast::CreateTableLikeOption::Including(feature) => {
                options.set(*feature, true);
            }
            crate::sql::ast::CreateTableLikeOption::Excluding(feature) => {
                options.set(*feature, false);
            }
        }
    }
    options
}

fn table_like_primary_key_name(cassie: &Cassie, target: &str) -> String {
    let occupied = cassie
        .catalog
        .logical_indexes_snapshot()
        .iter()
        .map(|index| {
            let scoped =
                table_like_scoped_index_name(&index.collection, &catalog::local_name(&index.name));
            cassie.midge.canonical_collection_name(&scoped)
        })
        .collect::<HashSet<_>>();
    let base = format!("{}_pkey", catalog::local_name(target));
    let mut collision = 0_u64;
    loop {
        let name = if collision == 0 {
            base.clone()
        } else {
            format!("{base}{collision}")
        };
        let scoped = table_like_scoped_index_name(target, &name);
        if !occupied.contains(&cassie.midge.canonical_collection_name(&scoped))
            && !cassie.catalog.relation_exists(&scoped)
        {
            return name;
        }
        collision = collision.saturating_add(1);
    }
}

fn table_like_scoped_index_name(owner: &str, local: &str) -> String {
    let path =
        crate::sql::ast::IdentifierPath::parse(owner).expect("catalog owner is a valid name");
    let mut parts = path.values().map(str::to_owned).collect::<Vec<_>>();
    *parts.last_mut().expect("owner has a local component") = local.to_string();
    crate::sql::ast::IdentifierPath::from_values(parts).into_string()
}

fn copy_table_like_key_constraint(
    target: &str,
    source: &FieldConstraint,
    source_constraints: &[FieldConstraint],
    primary_key_name: &str,
) -> FieldConstraint {
    let mut copied = FieldConstraint::new(source.field.clone());
    copied.definition_semantics_version = source.definition_semantics_version.min(1);
    copied.primary_key = source.primary_key;
    copied.primary_key_ordinal = source.primary_key_ordinal;
    if source.primary_key {
        copied.primary_key_name = Some(primary_key_name.to_string());
    }
    copied.unique = source.unique;
    copied.unique_ordinal = source.unique_ordinal;
    copied.unique_null_policy = source.unique_null_policy;
    copied
        .constraint_index_include_fields
        .clone_from(&source.constraint_index_include_fields);
    copied.constraint_index_options = source.constraint_index_options.clone();

    if let Some(source_name) = &source.unique_name {
        let members = source_constraints
            .iter()
            .filter(|constraint| {
                constraint.unique
                    && constraint
                        .unique_name
                        .as_ref()
                        .is_some_and(|name| name.eq_ignore_ascii_case(source_name))
            })
            .collect::<Vec<_>>();
        if members.len() > 1 {
            let mut ordered = members;
            ordered.sort_by_key(|constraint| constraint.unique_ordinal.unwrap_or(u32::MAX));
            let columns = ordered
                .iter()
                .map(|constraint| constraint.field.as_str())
                .collect::<Vec<_>>()
                .join("_");
            copied.unique_name = Some(format!(
                "{}_{columns}_key",
                crate::catalog::local_name(target)
            ));
        }
    }
    copied
}

fn copy_table_like_check_constraint(source: &FieldConstraint) -> FieldConstraint {
    let mut copied = FieldConstraint::new(source.field.clone());
    copied.definition_semantics_version = source.definition_semantics_version.min(1);
    copied.check_name.clone_from(&source.check_name);
    copied.check.clone_from(&source.check);
    copied
}

fn copy_table_like_indexes(
    cassie: &Cassie,
    target: &str,
    like: &crate::sql::ast::CreateTableLikeClause,
    target_constraints: &[FieldConstraint],
) -> Result<Vec<IndexMeta>, QueryError> {
    if !table_like_copy_options(like).indexes.is_included() {
        return Ok(Vec::new());
    }

    let source = like.source.to_string();
    let source_constraints = cassie.catalog.get_constraints(&source);
    let mut constraint_index_names = primary_key_indexes(&source, &source_constraints)
        .into_iter()
        .chain(catalog::composite_primary_key_indexes(
            &source,
            &source_constraints,
        ))
        .chain(catalog::unique_constraint_indexes(
            &source,
            &source_constraints,
        ))
        .map(|index| index.name.to_ascii_lowercase())
        .collect::<HashSet<_>>();
    constraint_index_names.extend(
        source_constraints
            .iter()
            .filter_map(|constraint| constraint.constraint_index_name.as_deref())
            .map(str::to_ascii_lowercase),
    );
    let mut reserved_names = cassie
        .catalog
        .all_indexes_snapshot()
        .into_iter()
        .map(|index| index.name.to_ascii_lowercase())
        .collect::<HashSet<_>>();
    reserved_names.extend(
        primary_key_indexes(target, target_constraints)
            .into_iter()
            .chain(catalog::composite_primary_key_indexes(
                target,
                target_constraints,
            ))
            .chain(catalog::unique_constraint_indexes(
                target,
                target_constraints,
            ))
            .map(|index| index.name.to_ascii_lowercase()),
    );

    let mut copies = Vec::new();
    for index in cassie.catalog.list_indexes(&source) {
        if !constraint_index_names.remove(&index.name.to_ascii_lowercase()) {
            if !matches!(
                index.kind,
                IndexKind::Scalar | IndexKind::FullText | IndexKind::TimeSeries
            ) {
                return Err(CassieError::Unsupported(format!(
                    "CREATE TABLE LIKE INCLUDING INDEXES cannot copy index '{}' with access method '{}'",
                    index.name,
                    index.access_method()
                ))
                .into());
            }
            let name = table_like_index_name(target, &index, &mut reserved_names);
            let index = cassie.current_index_definition(&index)?;
            copies.push(index.clone_for_relation(target, &name));
        }
    }
    Ok(copies)
}

fn table_like_index_name(
    target: &str,
    index: &IndexMeta,
    reserved_names: &mut HashSet<String>,
) -> String {
    let fields = if index.fields.is_empty() {
        vec!["expression".to_string()]
    } else {
        index.fields.clone()
    };
    let base = format!(
        "{}_{}_idx",
        crate::catalog::local_name(target),
        fields.join("_")
    );
    let mut collision = 0_usize;
    loop {
        let suffix = if collision == 0 {
            String::new()
        } else {
            format!("_{collision}")
        };
        let prefix_limit = 63_usize.saturating_sub(suffix.len());
        let mut prefix_end = base.len().min(prefix_limit);
        while !base.is_char_boundary(prefix_end) {
            prefix_end -= 1;
        }
        let local_name = format!("{}{suffix}", &base[..prefix_end]);
        let candidate = crate::catalog::derive_scoped_name(target, |_| local_name);
        if reserved_names.insert(candidate.to_ascii_lowercase()) {
            return candidate;
        }
        collision = collision.saturating_add(1);
    }
}

/// The table that holds the rows which an index on `table` covers.
fn indexed_storage_table(cassie: &Cassie, table: &str) -> Result<String, QueryError> {
    cassie
        .catalog
        .materialized_view_output_collection(table)
        .or_else(|| (!cassie.catalog.is_sql_materialized_view(table)).then(|| table.to_owned()))
        .ok_or_else(|| {
            QueryError::Cassie(
                cassie_runtime::DiagnosticError::new(
                    "55000",
                    format!("materialized view '{table}' has not been populated"),
                )
                .into(),
            )
        })
}

pub(super) fn create_index(
    cassie: &Cassie,
    session: Option<&crate::app::CassieSession>,
    statement: &CreateIndexStatement,
    controls: &QueryExecutionControls,
) -> Result<CreationOutcome, QueryError> {
    let logical_table = statement.table.to_string();
    let storage_table = indexed_storage_table(cassie, &logical_table)?;
    if cassie.catalog.index_relation_name_occupied(
        &statement.name,
        &cassie.default_database,
        false,
        Some(controls),
    )? {
        if statement.if_not_exists {
            return CreationOutcome::unchanged("CREATE INDEX", controls);
        }
        return Err(CassieError::from(cassie_runtime::DiagnosticError::new(
            "42P07",
            format!(
                "relation \"{}\" already exists",
                crate::catalog::local_name(&statement.name)
            ),
        ))
        .into());
    }

    super::schema_row_reads::record(cassie, session, [storage_table.as_str()])?;
    let is_column_store = cassie
        .catalog
        .collection_storage_mode(&storage_table)
        .is_some_and(crate::catalog::collections::CollectionStorageMode::uses_column_store_storage);
    if is_column_store && matches!(statement.kind, catalog::IndexKind::Column) {
        return Err(CassieError::from(cassie_runtime::DiagnosticError::new(
            "0A000",
            "column indexes are not supported on column-store tables".to_string(),
        ))
        .into());
    }
    let mut metadata = catalog::IndexMeta {
        definition_semantics_version: 1,
        collection: storage_table.clone(),
        name: statement.name.clone(),
        field: statement.fields.first().cloned().unwrap_or_default(),
        fields: statement.fields.clone(),
        expressions: statement
            .expressions
            .iter()
            .filter_map(|expression| serde_json::to_string(expression).ok())
            .collect(),
        include_fields: statement.include_fields.clone(),
        predicate: statement
            .predicate
            .as_ref()
            .and_then(|predicate| serde_json::to_string(predicate).ok()),
        kind: statement.kind,
        unique: statement.unique,
        options: statement.options.clone(),
    };
    metadata.definition_semantics_version = metadata.current_definition_version();
    // The index's `pg_class.oid` comes from the common identity allocator, so
    // it never collides with another object and survives rename and restart.
    if let Some(existing) = cassie.midge.reinstate_staged_scalar_index(&metadata)? {
        metadata = existing;
    } else {
        cassie
            .midge
            .release_staged_index_name(&storage_table, &metadata.name)?;
        let oid = catalog::object_identity::normal_oid(cassie.midge.allocate_object_id()?);
        if let Some(oid) = oid {
            metadata.set_catalog_oid_if_missing(oid);
        }
    }
    let output = super::command_output::empty("CREATE INDEX", controls)?;
    if matches!(statement.kind, catalog::IndexKind::Vector) {
        let vector = super::vector_index_command::vector_index_metadata(cassie, statement)?;
        cassie.put_vector_index_with_backfill(&vector, Some(&metadata))?;
    } else {
        cassie.midge.put_index(&metadata)?;
        refresh_jsonb_index_generation(cassie, &mut metadata)?;
        cassie.catalog.register_index(metadata);
    }
    if logical_table != storage_table {
        if let Some(session) = session {
            session.retain_private_materialized_output(
                &cassie.midge,
                &cassie.default_database,
                &logical_table,
                &storage_table,
                controls,
            )?;
        }
    }
    super::schema_command::refresh_table_cardinality_stats(cassie, &storage_table)?;
    Ok(CreationOutcome::created(output))
}
