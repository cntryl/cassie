//! Serial GROUP BY starts output rows with the existing owned grouping values.
use super::super::GroupValues;
use super::BatchRow;
#[cfg(test)]
use super::{super::AggregateSpec, mul, CollectionAggregate, Value};
use super::{add, OutputRow, QueryError};
#[cfg(test)]
use crate::types::ColumnName;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::controls::QueryMemoryReservation;

impl OutputRow {
    #[cfg(test)]
    pub(in crate::executor::execution::aggregate_exec) fn new(
        values: Vec<(ColumnName, Value)>,
        specs: &[AggregateSpec],
        controls: &QueryExecutionControls,
    ) -> Result<Self, QueryError> {
        let memory = row_memory(&values, specs, controls)?;
        Ok(Self {
            values,
            memory,
            controls: controls.clone(),
        })
    }

    pub(in crate::executor::execution::aggregate_exec) fn new_owned(
        keys: GroupValues,
        controls: &QueryExecutionControls,
    ) -> Result<Self, QueryError> {
        let mut output = Self {
            values: keys.values,
            memory: Some(keys.memory),
            controls: controls.clone(),
        };
        output
            .memory
            .as_mut()
            .expect("group output owner")
            .try_grow(
                std::mem::size_of::<QueryMemoryReservation>() + 2 * std::mem::size_of::<usize>(),
            )?;
        Ok(output)
    }

    pub(in crate::executor::execution::aggregate_exec) fn finish_owned(
        mut self,
    ) -> Result<BatchRow, QueryError> {
        let name_bytes = self
            .values
            .iter()
            .try_fold(0, |bytes, (name, _)| add(bytes, name.len()))?;
        self.memory.as_mut().expect("group output owner").try_grow(
            cassie_runtime::memory::retained::lookup_bytes(self.values.len(), name_bytes)?,
        )?;
        Ok(self.finish())
    }
}

#[cfg(test)]
fn row_memory(
    values: &Vec<(ColumnName, Value)>,
    specs: &[AggregateSpec],
    controls: &QueryExecutionControls,
) -> Result<Option<QueryMemoryReservation>, QueryError> {
    let json = specs.iter().any(|spec| {
        crate::sql::functions::function(&spec.function.name).is_some_and(|metadata| {
            matches!(
                metadata.id,
                crate::sql::functions::FunctionId::CollectionAggregate(
                    CollectionAggregate::Json { .. } | CollectionAggregate::JsonObject { .. }
                )
            )
        })
    });
    if !json {
        return Ok(None);
    }
    let mut bytes = add(
        mul(
            values.capacity(),
            std::mem::size_of::<(ColumnName, Value)>(),
        )?,
        add(
            std::mem::size_of::<BatchRow>(),
            add(
                std::mem::size_of::<QueryMemoryReservation>(),
                2 * std::mem::size_of::<usize>(),
            )?,
        )?,
    )?;
    for (name, value) in values {
        bytes = add(
            bytes,
            add(
                ColumnName::text_bytes(name.len()),
                cassie_runtime::memory::retained::value_clone_bytes(value)?,
            )?,
        )?;
    }
    controls
        .reserve_query_memory(bytes)
        .map(Some)
        .map_err(Into::into)
}
