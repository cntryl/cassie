use super::{Cassie, QueryError, QueryExecutionControls};
use crate::catalog::RetentionPolicyMeta;
use cassie_maintenance::retention::CollectionOwner as PolicyOwner;

/// The exact published owner whose write gates an operation will acquire.
pub(super) struct RetentionOwner {
    name: String,
    /// Live catalog spelling for SQL reads, writes, and publication.
    collection: String,
    storage_collection: String,
    relation_id: u64,
}

impl RetentionOwner {
    pub(super) fn capture(
        cassie: &Cassie,
        name: &str,
        controls: &QueryExecutionControls,
    ) -> Result<Option<Self>, QueryError> {
        controls.check_interruption()?;
        let name = cassie.midge.canonical_collection_name(name);
        let Some(policy) = cassie.catalog.get_retention_policy(&name) else {
            return Ok(None);
        };
        if policy.name != name {
            return Err(owner_changed(&name));
        }
        Self::for_collection(cassie, name, policy.collection, controls).map(Some)
    }

    pub(super) fn for_collection(
        cassie: &Cassie,
        name: String,
        collection: String,
        controls: &QueryExecutionControls,
    ) -> Result<Self, QueryError> {
        controls.check_interruption()?;
        let storage_collection = cassie.midge.canonical_collection_name(&collection);
        let Some(relation_id) = cassie
            .midge
            .current_row_schema_identity(&storage_collection)?
            .filter(|id| *id != 0)
        else {
            return Err(owner_changed(&name));
        };
        Ok(Self {
            name,
            collection,
            storage_collection,
            relation_id,
        })
    }

    pub(super) fn capture_required(
        cassie: &Cassie,
        name: &str,
        controls: &QueryExecutionControls,
    ) -> Result<Self, QueryError> {
        Self::capture(cassie, name, controls)?.ok_or_else(|| missing_policy(name))
    }

    pub(super) fn with_policy<T>(
        &self,
        cassie: &Cassie,
        controls: &QueryExecutionControls,
        apply: impl FnOnce(Option<RetentionPolicyMeta>) -> Result<T, QueryError>,
    ) -> Result<T, QueryError> {
        self.with_gates(cassie, controls, || apply(self.reload(cassie, controls)?))
    }

    pub(super) fn with_gates<T>(
        &self,
        cassie: &Cassie,
        controls: &QueryExecutionControls,
        apply: impl FnOnce() -> Result<T, QueryError>,
    ) -> Result<T, QueryError> {
        let collections = cassie.referential_write_collections(&self.collection);
        let storage_collections = collections
            .iter()
            .map(|collection| cassie.midge.canonical_collection_name(collection))
            .chain(std::iter::once(self.storage_collection.clone()))
            .filter(|storage| {
                !collections
                    .iter()
                    .any(|live| live.eq_ignore_ascii_case(storage))
            })
            .collect::<Vec<_>>();
        #[cfg(test)]
        let gate_checks = std::cell::Cell::new(0u8);
        #[cfg(test)]
        super::ownership_tests::reach(super::ownership_tests::Boundary::CapturedOwner);
        let check = || {
            #[cfg(test)]
            {
                use super::ownership_tests::{reach, Boundary};
                let check = gate_checks.get().saturating_add(1);
                gate_checks.set(check);
                match check {
                    2 => reach(Boundary::WaitingForGate),
                    3 => reach(Boundary::FirstCollectionGateAttempted),
                    _ => {}
                }
            }
            controls.check_interruption().map_err(QueryError::from)
        };
        cassie
            .midge
            .with_collection_write_gates_interruptible(&collections, check, || {
                // Application writers acquire the live collection gates first,
                // then the canonical storage gates during native publication.
                if storage_collections.is_empty() {
                    apply()
                } else {
                    cassie.midge.with_collection_write_gates_interruptible(
                        &storage_collections,
                        check,
                        apply,
                    )
                }
            })
    }

    pub(super) fn read_policy(
        &self,
        cassie: &Cassie,
        controls: &QueryExecutionControls,
    ) -> Result<Option<RetentionPolicyMeta>, QueryError> {
        Ok(cassie.midge.current_retention_policy(
            &self.name,
            &self.storage_collection,
            &controls.storage_request(),
        )?)
    }

    pub(super) fn verify_collection(&self, cassie: &Cassie) -> Result<(), QueryError> {
        let Some(collection) = cassie.catalog.get_collection(&self.collection) else {
            return Err(owner_changed(&self.name));
        };
        let Some(relation_id) = cassie
            .midge
            .current_row_schema_identity(&self.storage_collection)?
        else {
            return Err(owner_changed(&self.name));
        };
        let expected = PolicyOwner {
            policy_name: &self.name,
            policy_collection: &self.storage_collection,
            catalog_collection: &self.collection,
            relation_id: self.relation_id,
        };
        let current = PolicyOwner {
            policy_name: &self.name,
            policy_collection: &self.storage_collection,
            catalog_collection: &collection.name,
            relation_id,
        };
        if !expected.matches(current) {
            return Err(owner_changed(&self.name));
        }
        Ok(())
    }

    /// The caller holds the captured owner's write gates.
    pub(super) fn reload(
        &self,
        cassie: &Cassie,
        controls: &QueryExecutionControls,
    ) -> Result<Option<RetentionPolicyMeta>, QueryError> {
        let Some(mut policy) = self.read_policy(cassie, controls)? else {
            return Ok(None);
        };
        let expected = PolicyOwner {
            policy_name: &self.name,
            policy_collection: &self.storage_collection,
            catalog_collection: &self.collection,
            relation_id: self.relation_id,
        };
        let current = PolicyOwner {
            policy_name: &policy.name,
            policy_collection: &policy.collection,
            catalog_collection: &self.collection,
            relation_id: self.relation_id,
        };
        if !expected.matches(current) {
            return Err(owner_changed(&self.name));
        }
        self.verify_collection(cassie)?;
        policy.collection.clone_from(&self.collection);
        Ok(Some(policy))
    }
}

pub(super) fn missing_policy(name: &str) -> QueryError {
    QueryError::General(format!("retention policy '{name}' does not exist"))
}

fn owner_changed(name: &str) -> QueryError {
    QueryError::General(format!(
        "retention policy '{name}' changed collection owner, retry after a fresh lookup"
    ))
}
