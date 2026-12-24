//! Monotonic minimum-reader admission using the existing schema-family marker.
use super::Midge;
use crate::adapter::key_encoding;
use crate::adapter::{CassieError, Query};
use cntryl_midge::TransactionMode;
use std::sync::atomic::Ordering;

#[path = "storage_compatibility/frontier.rs"]
pub(super) mod frontier;

pub(super) const V020_LAYOUT_VERSION: &str = "cassie-midge-layout-v2-0.2.0";

const V020_INDEX_GENERATION_LAYOUT_VERSION: &str = "cassie-midge-layout-v3-0.2.0-index-generation";

const V050_COLUMNAR_LAYOUT_VERSION: &str = "cassie-midge-layout-v4-0.5.0-columnar";

const JSONB_INDEX_KEY_LAYOUT_VERSION: &str = "cassie-midge-layout-v5-jsonb-index-keys";

const DOMAIN_INDEX_KEY_LAYOUT_VERSION: &str = "cassie-midge-layout-v6-domain-index-keys";

const DATE_INDEX_KEY_LAYOUT_VERSION: &str = "cassie-midge-layout-v7-date-index-keys";

const TYPED_INDEX_KEY_REBUILD_LAYOUT_VERSION: &str =
    "cassie-midge-layout-v8-typed-index-keys-rebuilding";

const TYPED_INDEX_KEY_LAYOUT_VERSION: &str = "cassie-midge-layout-v8-typed-index-keys";

/// Ordered minimum-reader levels; a marker never moves to a lower level.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Compatibility {
    V1,
    V020,
    V020IndexGeneration,
    V050Columnar,
    JsonbIndexKeys,
    DomainIndexKeys,
    DateIndexKeys,
    TypedIndexKeyRebuild,
    TypedIndexKeys,
}

impl Compatibility {
    fn parse(marker: &[u8]) -> Option<Self> {
        match marker {
            value if value == key_encoding::LAYOUT_MARKER_VALUE => Some(Self::V1),
            value if value == V020_LAYOUT_VERSION.as_bytes() => Some(Self::V020),
            value if value == V020_INDEX_GENERATION_LAYOUT_VERSION.as_bytes() => {
                Some(Self::V020IndexGeneration)
            }
            value if value == V050_COLUMNAR_LAYOUT_VERSION.as_bytes() => Some(Self::V050Columnar),
            value if value == JSONB_INDEX_KEY_LAYOUT_VERSION.as_bytes() => {
                Some(Self::JsonbIndexKeys)
            }
            value if value == DOMAIN_INDEX_KEY_LAYOUT_VERSION.as_bytes() => {
                Some(Self::DomainIndexKeys)
            }
            value if value == DATE_INDEX_KEY_LAYOUT_VERSION.as_bytes() => Some(Self::DateIndexKeys),
            value if value == TYPED_INDEX_KEY_REBUILD_LAYOUT_VERSION.as_bytes() => {
                Some(Self::TypedIndexKeyRebuild)
            }
            value if value == TYPED_INDEX_KEY_LAYOUT_VERSION.as_bytes() => {
                Some(Self::TypedIndexKeys)
            }
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::V1 => key_encoding::LAYOUT_VERSION,
            Self::V020 => V020_LAYOUT_VERSION,
            Self::V020IndexGeneration => V020_INDEX_GENERATION_LAYOUT_VERSION,
            Self::V050Columnar => V050_COLUMNAR_LAYOUT_VERSION,
            Self::JsonbIndexKeys => JSONB_INDEX_KEY_LAYOUT_VERSION,
            Self::DomainIndexKeys => DOMAIN_INDEX_KEY_LAYOUT_VERSION,
            Self::DateIndexKeys => DATE_INDEX_KEY_LAYOUT_VERSION,
            Self::TypedIndexKeyRebuild => TYPED_INDEX_KEY_REBUILD_LAYOUT_VERSION,
            Self::TypedIndexKeys => TYPED_INDEX_KEY_LAYOUT_VERSION,
        }
    }
}

impl Midge {
    /// Whether data at layout `version` keys number domains by value.
    pub(in crate::adapter) fn keys_domains_by_number(version: &str) -> bool {
        Compatibility::parse(version.as_bytes()) >= Some(Compatibility::DomainIndexKeys)
    }

    /// Whether data at layout `version` keys dates of every year in time order.
    pub(in crate::adapter) fn keys_dates_by_time(version: &str) -> bool {
        Compatibility::parse(version.as_bytes()) >= Some(Compatibility::DateIndexKeys)
    }

    /// Whether data at layout `version` keys typed text by its stored form.
    pub(in crate::adapter) fn keys_typed_text_as_stored(version: &str) -> bool {
        Compatibility::parse(version.as_bytes()) >= Some(Compatibility::TypedIndexKeys)
    }

    pub(super) fn incompatible_layout_marker(value: &[u8]) -> CassieError {
        let version = String::from_utf8_lossy(value);
        let expected = String::from_utf8_lossy(key_encoding::LAYOUT_MARKER_VALUE);
        let upgraded = V020_LAYOUT_VERSION;
        CassieError::StorageBootstrap(format!(
            "incompatible Midge storage layout: found marker '{version}'; expected baseline marker '{expected}' or upgrade marker '{upgraded}'; preserve the data directory and use a compatible Cassie reader"
        ))
    }

    pub(super) fn missing_layout_marker(family: &str) -> CassieError {
        CassieError::StorageBootstrap(format!(
            "missing persisted Midge storage layout marker: family '{family}' already exists or contains records; expected baseline marker '{}'; preserve the data directory and restore a validated backup",
            key_encoding::LAYOUT_VERSION
        ))
    }

    pub(super) fn existing_unmarked_family(&self) -> Result<Option<String>, CassieError> {
        for family in self
            .engine
            .list_column_families()
            .map_err(CassieError::from)?
        {
            if !matches!(
                family.name(),
                crate::adapter::SCHEMA_FAMILY_NAME
                    | crate::adapter::TEMP_FAMILY_NAME
                    | crate::adapter::DEFAULT_FAMILY_NAME
            ) {
                return Ok(Some(family.name().to_owned()));
            }
            let read = self.begin_raw_adapter_tx(family.id(), TransactionMode::ReadOnly)?;
            let entries = read
                .scan(&Query::new().limit(1))
                .map_err(CassieError::from)?
                .try_collect()
                .map_err(CassieError::from)?;
            if !entries.is_empty() {
                return Ok(Some(family.name().to_owned()));
            }
        }
        Ok(None)
    }

    /// A new pinned expression contract requires a reader that understands it.
    /// Validate the record before calling; this fence precedes feature mutation.
    ///
    /// # Errors
    /// Returns an error if the requested definition version is unsupported or its reader fence cannot be persisted.
    pub fn require_definition_version(&self, version: u32) -> Result<(), CassieError> {
        cassie_sql::definition_guard::text_version(version)?;
        if version >= 1 {
            self.require_storage_layout_version(V020_LAYOUT_VERSION)?;
        }
        Ok(())
    }

    /// The same fence for an index. A reader that does not know version 2
    /// refuses the record itself.
    pub(in crate::adapter) fn require_index_definition_version(
        &self,
        version: u32,
    ) -> Result<(), CassieError> {
        cassie_sql::definition_guard::index_version(version)?;
        self.require_definition_version(version.min(1))
    }

    /// A column-authoritative table requires a reader that knows the `\x18` layout.
    /// Row tables never raise the level. Call before the publishing transaction.
    pub(crate) fn require_collection_storage_layout(
        &self,
        metadata: &crate::catalog::CollectionMeta,
    ) -> Result<(), CassieError> {
        if metadata.storage_mode.uses_column_store_storage() {
            self.require_columnar_storage_layout()?;
        }
        Ok(())
    }

    /// Raises the minimum reader to the column-authoritative layout.
    pub(crate) fn require_columnar_storage_layout(&self) -> Result<(), CassieError> {
        self.require_storage_layout_version(V050_COLUMNAR_LAYOUT_VERSION)
    }

    pub(in crate::adapter) fn require_jsonb_index_key_layout(&self) -> Result<(), CassieError> {
        self.require_storage_layout_version(JSONB_INDEX_KEY_LAYOUT_VERSION)
    }

    /// Domain columns over numbers key by value from this layout on.
    pub(in crate::adapter) fn require_domain_index_key_layout(&self) -> Result<(), CassieError> {
        self.require_storage_layout_version(DOMAIN_INDEX_KEY_LAYOUT_VERSION)
    }

    pub(in crate::adapter) fn has_domain_index_key_layout(&self) -> Result<bool, CassieError> {
        Ok(Self::keys_domains_by_number(self.storage_layout_version()?))
    }

    /// Dates and timestamps of every year key in time order from this layout on.
    pub(in crate::adapter) fn require_date_index_key_layout(&self) -> Result<(), CassieError> {
        self.require_storage_layout_version(DATE_INDEX_KEY_LAYOUT_VERSION)
    }

    pub(in crate::adapter) fn has_date_index_key_layout(&self) -> Result<bool, CassieError> {
        Ok(Self::keys_dates_by_time(self.storage_layout_version()?))
    }

    /// Typed text such as `timestamptz` and `interval` keys by its stored form
    /// from this layout on. While older keys still wait for their rebuild, the
    /// marker says so instead, and the next start repeats an interrupted rebuild.
    pub(in crate::adapter) fn require_typed_index_key_layout(&self) -> Result<(), CassieError> {
        if self.typed_keys_outdated.load(Ordering::Acquire) {
            return self.require_typed_index_key_rebuild();
        }
        self.require_storage_layout_version(TYPED_INDEX_KEY_LAYOUT_VERSION)
    }

    /// Keeps versions that do not know the typed key form from opening a store
    /// that is only partly rebuilt.
    pub(in crate::adapter) fn require_typed_index_key_rebuild(&self) -> Result<(), CassieError> {
        self.require_storage_layout_version(TYPED_INDEX_KEY_REBUILD_LAYOUT_VERSION)
    }

    pub(in crate::adapter) fn require_constraint_definitions<A>(
        &self,
        constraints: &[crate::catalog::FieldConstraint<A>],
    ) -> Result<(), CassieError> {
        cassie_sql::definition_guard::constraints(constraints)?;
        if constraints
            .iter()
            .any(|constraint| constraint.definition_semantics_version == 1)
        {
            self.require_definition_version(1)?;
        }
        Ok(())
    }

    pub(in crate::adapter) fn require_projection_definition(
        &self,
        metadata: &crate::catalog::ProjectionMeta,
    ) -> Result<(), CassieError> {
        if let Some(definition) = &metadata.materialized {
            cassie_sql::definition_guard::query(
                definition.definition_semantics_version,
                &definition.query,
            )?;
            self.require_definition_version(definition.definition_semantics_version)?;
        }
        Ok(())
    }

    pub(super) fn supports_storage_layout_marker(marker: &[u8]) -> bool {
        Compatibility::parse(marker).is_some()
    }

    #[must_use]
    pub fn supports_storage_layout_version(version: &str) -> bool {
        Self::supports_storage_layout_marker(version.as_bytes())
    }

    ///
    /// # Errors
    /// Returns an error if the storage layout is unavailable or its marker is invalid.
    pub fn storage_layout_version(&self) -> Result<&'static str, CassieError> {
        self.publication.ensure_recovered()?;
        let schema = self.ensure_families_ready()?.schema.id();
        let read = self
            .engine
            .begin_tx(schema, TransactionMode::ReadOnly)
            .map_err(CassieError::from)?;
        let marker = read
            .get(&key_encoding::layout_marker_key())
            .map_err(CassieError::from)?
            .ok_or_else(|| Self::missing_layout_marker(crate::adapter::SCHEMA_FAMILY_NAME))?;
        Compatibility::parse(&marker)
            .map(Compatibility::as_str)
            .ok_or_else(|| Self::incompatible_layout_marker(&marker))
    }

    /// Publishes and passively fences the minimum reader before feature writes.
    ///
    /// # Errors
    /// Returns an error if the requested layout is unsupported or its marker cannot be validated.
    pub fn require_storage_layout_version(&self, version: &str) -> Result<(), CassieError> {
        self.publication.ensure_recovered()?;
        let required = Compatibility::parse(version.as_bytes()).ok_or_else(|| {
            CassieError::Unsupported(format!("unsupported required storage layout '{version}'"))
        })?;
        let schema = self.ensure_families_ready()?.schema.id();
        #[cfg(test)]
        tests::before_marker_lock();
        let mut fenced = frontier::lock_interruptibly(&self.compatibility_gate)?;
        self.publication.ensure_recovered()?;
        if fenced.is_some_and(|level| level >= required) {
            return Ok(());
        }
        self.fence_storage_compatibility(schema, required, &mut fenced)
    }

    pub(super) fn fence_existing_storage_compatibility(
        &self,
        schema: cntryl_midge::ColumnFamilyId,
    ) -> Result<(), CassieError> {
        let mut fenced = frontier::lock_interruptibly(&self.compatibility_gate)?;
        self.fence_storage_compatibility(schema, Compatibility::V1, &mut fenced)
    }

    fn fence_storage_compatibility(
        &self,
        schema: cntryl_midge::ColumnFamilyId,
        required: Compatibility,
        fenced: &mut Option<Compatibility>,
    ) -> Result<(), CassieError> {
        self.publication.ensure_recovered()?;
        let mut transaction = self.begin_raw_adapter_tx(schema, TransactionMode::ReadWrite)?;
        let key = key_encoding::layout_marker_key();
        let marker = transaction
            .get(&key)
            .map_err(CassieError::from)?
            .ok_or_else(|| Self::missing_layout_marker(crate::adapter::SCHEMA_FAMILY_NAME))?;
        let current = Compatibility::parse(&marker)
            .ok_or_else(|| Self::incompatible_layout_marker(&marker))?;
        let target = required.max(current);
        if fenced.is_some_and(|level| level >= target) {
            return Ok(());
        }

        transaction
            .put(key, target.as_str().as_bytes().to_vec(), None)
            .map_err(CassieError::from)?;
        let sequence = transaction
            .commit_with_native_sequence(self.write_policy.compatibility_upgrade())
            .map_err(CassieError::from)?;
        if !self.compatibility_is_memory {
            let kind = match self.write_policy {
                super::super::storage_config::WritePolicy::Local => frontier::FrontierKind::Local,
                super::super::storage_config::WritePolicy::CloudBackground => {
                    frontier::FrontierKind::Cloud
                }
            };
            self.wait_for_wal_frontier(kind, sequence)?;
        }
        *fenced = Some(target);
        Ok(())
    }
}

#[cfg(test)]
#[path = "storage_compatibility/tests.rs"]
mod tests;
