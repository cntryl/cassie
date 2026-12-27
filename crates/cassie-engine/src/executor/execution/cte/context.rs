//! The existing independent CTE namespace with its own retained map reservation.
use std::ops::Deref;
use std::sync::Arc;

#[cfg(test)]
use super::retention_tests;
use super::{check_timeout, retention, CteRelation, HashMap, QueryError};
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, hash_table_bytes, mul};

pub(in crate::executor::execution) struct CteContext {
    /// Copies of the namespace share the rows, which nothing changes.
    relations: HashMap<String, Arc<CteRelation>>,
    memory: Option<QueryMemoryReservation>,
}

impl Deref for CteContext {
    type Target = HashMap<String, Arc<CteRelation>>;
    fn deref(&self) -> &Self::Target {
        &self.relations
    }
}

impl CteContext {
    pub(in crate::executor::execution) fn new() -> Self {
        Self {
            relations: HashMap::new(),
            memory: None,
        }
    }

    fn retained_bytes(&self) -> Result<usize, QueryError> {
        self.relations.keys().try_fold(
            hash_table_bytes::<(String, Arc<CteRelation>)>(self.relations.capacity())?,
            |bytes, name| Ok(add(bytes, name.capacity())?),
        )
    }

    pub(in crate::executor::execution) fn remove(
        &mut self,
        name: &str,
    ) -> Option<Arc<CteRelation>> {
        // Capacity persists after removal, so its owner stays in the context.
        self.relations.remove(name)
    }

    pub(in crate::executor::execution) fn insert(
        &mut self,
        name: &str,
        relation: impl Into<Arc<CteRelation>>,
        controls: &QueryExecutionControls,
    ) -> Result<Option<Arc<CteRelation>>, QueryError> {
        check_timeout(controls)?;
        let relation = relation.into();
        if let Some(held) = self.relations.get_mut(name) {
            // `HashMap::insert` makes room for one more entry before it looks
            // for the key, which would grow the map past its reservation.
            return Ok(Some(std::mem::replace(held, relation)));
        }
        let growing = self.relations.len() == self.relations.capacity();
        let slots = if growing {
            mul(self.relations.capacity().max(2), 2)?
        } else {
            0
        };
        let extra = add(
            name.len(),
            hash_table_bytes::<(String, Arc<CteRelation>)>(slots)?,
        )?;
        let memory = self.memory.get_or_insert(controls.reserve_query_memory(0)?);
        memory.try_grow(extra)?;
        if growing {
            self.relations
                .try_reserve(1)
                .map_err(|error| retention::allocation(&error))?;
        }
        #[cfg(test)]
        retention_tests::observe_key_copy(controls, name);
        let previous = self.relations.insert(name.to_owned(), relation);
        let bytes = self.retained_bytes()?;
        let memory = self.memory.as_mut().expect("map reservation admitted");
        memory.shrink_to(bytes);
        Ok(previous)
    }

    pub(in crate::executor::execution) fn copy(
        &self,
        controls: &QueryExecutionControls,
    ) -> Result<Self, QueryError> {
        check_timeout(controls)?;
        let memory = controls.reserve_query_memory(self.retained_bytes()?)?;
        let mut relations = HashMap::new();
        relations
            .try_reserve(self.relations.len())
            .map_err(|error| retention::allocation(&error))?;
        for (name, relation) in &self.relations {
            check_timeout(controls)?;
            relations.insert(name.clone(), Arc::clone(relation));
        }
        check_timeout(controls)?;
        Ok(Self {
            relations,
            memory: Some(memory),
        })
    }

    #[cfg(test)]
    pub(in crate::executor::execution) fn unleased(
        relations: HashMap<String, CteRelation>,
    ) -> Self {
        Self {
            relations: relations
                .into_iter()
                .map(|(name, relation)| (name, Arc::new(relation)))
                .collect(),
            memory: None,
        }
    }
}
