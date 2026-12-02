//! Monotonic minimum-reader admission using the existing schema-family marker.
use super::Midge;
use crate::adapter::key_encoding;
use crate::adapter::CassieError;
use cntryl_midge::TransactionMode;

#[path = "storage_compatibility/frontier.rs"]
mod frontier;

pub(super) const V020_LAYOUT_VERSION: &str = "cassie-midge-layout-v2-0.2.0";

const V020_INDEX_GENERATION_LAYOUT_VERSION: &str = "cassie-midge-layout-v3-0.2.0-index-generation";

const V050_COLUMNAR_LAYOUT_VERSION: &str = "cassie-midge-layout-v4-0.5.0-columnar";

/// Ordered minimum-reader levels; a marker never moves to a lower level.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Compatibility {
    V1,
    V020,
    V020IndexGeneration,
    V050Columnar,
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
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::V1 => key_encoding::LAYOUT_VERSION,
            Self::V020 => V020_LAYOUT_VERSION,
            Self::V020IndexGeneration => V020_INDEX_GENERATION_LAYOUT_VERSION,
            Self::V050Columnar => V050_COLUMNAR_LAYOUT_VERSION,
        }
    }
}

impl Midge {
    /// A new pinned expression contract requires a reader that understands it.
    /// Validate the record before calling; this fence precedes feature mutation.
    ///
    /// # Errors
    /// Returns an error if the requested definition version is unsupported or its reader fence cannot be persisted.
    pub fn require_definition_version(&self, version: u32) -> Result<(), CassieError> {
        cassie_sql::definition_guard::version(version)?;
        if version == 1 {
            self.require_storage_layout_version(V020_LAYOUT_VERSION)?;
        }
        Ok(())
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
        let mut fenced = self.compatibility_gate.lock();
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
        let mut fenced = self.compatibility_gate.lock();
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
        if target == Compatibility::V1 || fenced.is_some_and(|level| level >= target) {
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
            frontier::wait_for_frontier(
                kind,
                sequence,
                std::time::Duration::from_secs(30),
                || {
                    self.publication.ensure_recovered()?;
                    let frontiers = self.engine.metrics().get_durability_frontiers();
                    Ok((
                        frontiers.wal_local_durable_seq,
                        frontiers.wal_cloud_durable_seq,
                    ))
                },
            )?;
        }
        *fenced = Some(target);
        Ok(())
    }
}

#[cfg(test)]
#[path = "storage_compatibility/tests.rs"]
mod tests;
