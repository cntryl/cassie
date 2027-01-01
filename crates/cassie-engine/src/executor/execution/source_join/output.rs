use std::collections::HashSet;
use std::mem::size_of;
use std::sync::Arc;

use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::retained::{add, hash_table_bytes, mul};
use cassie_runtime::CassieError;

use super::{
    batch, check_timeout, retention, Batch, BatchRow, JoinResult, QueryError, SourceExecution,
    SourceExecutionEnv, Value,
};

#[cfg(test)]
thread_local! {
    static TEXT_CLOCKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static TEXT_KEYS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) fn finish_retained_join(
    env: &SourceExecutionEnv<'_>,
    joined: JoinResult,
) -> SourceExecution {
    let input = joined.row_count();
    env.controls.with_explain_phase(
        cassie_runtime::request::ExplainPhase::JoinRetainOutput,
        Some(input),
        || retain_output(env, joined),
    )
}

fn retain_output(env: &SourceExecutionEnv<'_>, joined: JoinResult) -> SourceExecution {
    check_timeout(env.controls)?;
    let (joined, diagnostic, switch_state) = joined.into_parts();
    if joined.is_empty() {
        drop(joined);
        check_timeout(env.controls)?;
        retention::publish(env, diagnostic, switch_state, 0);
        return Ok((Vec::new(), Vec::new()));
    }
    let from_operator = joined.is_from_operator();
    let (slots, mut memory, rows) = joined.into_parts();
    let row_count = rows.len();
    let batch_count = row_count.div_ceil(batch::DEFAULT_BATCH_SIZE);
    let new_backing = add(
        mul(row_count, size_of::<BatchRow>())?,
        mul(batch_count, size_of::<Batch>())?,
    )?;
    let lease_header = size_of::<QueryMemoryReservation>() + 2 * size_of::<usize>();
    memory.try_grow(add(new_backing, lease_header)?)?;
    let text_fields = controlled_text_fields(env, &rows, &mut memory)?;
    let mut batches = chunk_rows_exact(rows)?;
    // Chunking has retired the joined directory. The new batches own the payload and slots.
    drop(slots);
    let memory = Arc::new(memory);
    let mut attacher =
        from_operator.then(|| batch::LeaseAttacher::new(env.controls, Arc::clone(&memory)));
    for row in batches.iter_mut().flatten() {
        if let Some(attacher) = attacher.as_mut() {
            attacher.attach(row)?;
        }
        let owned = std::mem::replace(row, BatchRow::from_projected_values(Vec::new()));
        *row = owned.with_query_memory(Some(Arc::clone(&memory)));
    }
    check_timeout(env.controls)?;
    retention::publish(env, diagnostic, switch_state, row_count);
    Ok((batches, text_fields))
}

fn controlled_text_fields(
    env: &SourceExecutionEnv<'_>,
    rows: &[BatchRow],
    memory: &mut QueryMemoryReservation,
) -> Result<Vec<String>, QueryError> {
    let longest_name = rows
        .iter()
        .flat_map(BatchRow::entries)
        .filter(|(_, value)| matches!(value, Value::String(_) | Value::Json(_)))
        .map(|(name, _)| name.len())
        .max();
    let Some(longest_name) = longest_name else {
        return Ok(Vec::new());
    };
    let mut scratch = env
        .controls
        .reserve_query_memory(add(512, mul(longest_name, 32)?)?)?;
    let mut keys = HashSet::<String>::new();
    let mut fields = Vec::<String>::new();
    // The spellings so far, in the order of their columns. Rows repeat that
    // order, so the next one is almost always the one after the last match.
    let mut seen = Vec::<&str>::new();
    let mut next = 0;
    let mut table_bytes = 0;
    let mut key_heap = 0;
    for (lane, row) in rows.iter().enumerate() {
        if env.controls.deadline_due(lane) || env.controls.is_canceled() {
            #[cfg(test)]
            TEXT_CLOCKS.set(TEXT_CLOCKS.get() + 1);
            check_timeout(env.controls)?;
        }
        for (name, value) in row.entries() {
            if !matches!(value, Value::String(_) | Value::Json(_)) {
                continue;
            }
            let name = name.as_str();
            if let Some(found) = (next..seen.len())
                .chain(0..next)
                .find(|index| seen[*index] == name)
            {
                next = (found + 1) % seen.len();
                continue;
            }
            // Growing can hold the old list beside one of twice its size.
            scratch.try_grow(3 * size_of::<&str>())?;
            seen.try_reserve(1)
                .map_err(|error| allocation_error(&error))?;
            seen.push(name);
            next = 0;
            #[cfg(test)]
            TEXT_KEYS.set(TEXT_KEYS.get() + 1);
            let key = crate::sql::ColumnIdentifierPath::stored_row_lookup_key(name);
            if keys.contains(&key) {
                continue;
            }
            let next_table = hash_table_bytes::<String>(add(keys.len(), 1)?)?;
            let field_bytes = add(size_of::<String>(), name.len())?;
            // Rehashing can retain the old table while allocating its replacement. Its final
            // table charge already lives in `memory`; admit the old/new overlap separately.
            let _table_overlap = (keys.len() == keys.capacity())
                .then(|| env.controls.reserve_query_memory(table_bytes))
                .transpose()?;
            memory.try_grow(add(
                field_bytes,
                add(key.capacity(), next_table - table_bytes)?,
            )?)?;
            keys.try_reserve(1)
                .map_err(|error| allocation_error(&error))?;
            fields
                .try_reserve_exact(1)
                .map_err(|error| allocation_error(&error))?;
            table_bytes = next_table;
            key_heap = add(key_heap, key.capacity())?;
            keys.insert(key);
            fields.push(name.to_string());
        }
    }
    drop(keys);
    memory.shrink_to(memory.bytes() - add(table_bytes, key_heap)?);
    Ok(fields)
}

fn chunk_rows_exact(rows: Vec<BatchRow>) -> Result<Vec<Batch>, QueryError> {
    let mut rows = rows.into_iter();
    let mut batches = Vec::new();
    batches
        .try_reserve_exact(rows.len().div_ceil(batch::DEFAULT_BATCH_SIZE))
        .map_err(|error| allocation_error(&error))?;
    while !rows.as_slice().is_empty() {
        let count = rows.len().min(batch::DEFAULT_BATCH_SIZE);
        let mut batch = Vec::new();
        batch
            .try_reserve_exact(count)
            .map_err(|error| allocation_error(&error))?;
        batch.extend(rows.by_ref().take(count));
        batches.push(batch);
    }
    Ok(batches)
}

fn allocation_error(error: &std::collections::TryReserveError) -> QueryError {
    CassieError::ResourceLimit(format!("unable to retain joined output: {error}")).into()
}

#[cfg(test)]
mod tests {
    use super::{controlled_text_fields, BatchRow, Value, TEXT_KEYS};
    use crate::app::Cassie;
    use crate::config::CassieRuntimeConfig;
    use crate::executor::execution::source::source_execution_env;
    use std::collections::HashMap;
    use std::time::Instant;

    /// Refs #1864
    #[test]
    fn should_discover_late_text_fields_without_reparsing_identical_labels() {
        // Arrange
        let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap();
        let controls = cassie.runtime.query_controls(Instant::now());
        let functions = HashMap::new();
        let env = source_execution_env(&cassie, None, &functions, &[], &controls);
        let mut memory = controls.reserve_query_memory(0).unwrap();
        let rows = [
            BatchRow::new(vec![("u.a".into(), Value::Null)]),
            BatchRow::new(vec![("u.a".into(), Value::String("late".into()))]),
            BatchRow::new(vec![("u.a".into(), Value::String("next".into()))]),
            BatchRow::new(vec![(r#"u."a""#.into(), Value::String("quoted".into()))]),
            BatchRow::new(vec![("u.a".into(), Value::String("again".into()))]),
            BatchRow::new(vec![("b".into(), Value::Json(serde_json::json!({"n": 1})))]),
            BatchRow::new(vec![("b".into(), Value::String("different".into()))]),
        ];
        TEXT_KEYS.take();

        // Act
        let fields = controlled_text_fields(&env, &rows, &mut memory).unwrap();

        // Assert
        assert_eq!(fields, ["u.a", "b"]);
        assert_eq!(TEXT_KEYS.take(), 3);
        assert_eq!(controls.current_query_memory_bytes(), memory.bytes());
    }

    /// Refs #2780.
    #[test]
    fn should_parse_each_of_several_text_names_once() {
        // Arrange
        let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap();
        let controls = cassie.runtime.query_controls(Instant::now());
        let functions = HashMap::new();
        let env = source_execution_env(&cassie, None, &functions, &[], &controls);
        let mut memory = controls.reserve_query_memory(0).unwrap();
        let rows = (0..50)
            .map(|row| {
                let text = |name: &str| (name.into(), Value::String("x".into()));
                let mut entries = vec![text("t.a"), text("t.b"), text("u.a")];
                if row % 2 == 1 {
                    entries.swap(0, 2);
                }
                BatchRow::new(entries)
            })
            .collect::<Vec<_>>();
        TEXT_KEYS.take();

        // Act
        let fields = controlled_text_fields(&env, &rows, &mut memory).unwrap();

        // Assert
        assert_eq!(fields, ["t.a", "t.b", "u.a"]);
        assert_eq!(TEXT_KEYS.take(), 3);
        assert_eq!(controls.current_query_memory_bytes(), memory.bytes());
    }

    /// Refs #1864
    #[test]
    fn should_poll_text_field_discovery_once_per_batch() {
        // Arrange
        let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default()).unwrap();
        let controls = cassie.runtime.query_controls(Instant::now());
        let functions = HashMap::new();
        let env = source_execution_env(&cassie, None, &functions, &[], &controls);
        let rows = (0..257)
            .map(|_| BatchRow::new(vec![("name".into(), Value::String("a".into()))]))
            .collect::<Vec<_>>();
        let mut memory = controls.reserve_query_memory(0).unwrap();
        super::TEXT_CLOCKS.set(0);

        // Act
        let fields = controlled_text_fields(&env, &rows, &mut memory).unwrap();

        // Assert
        assert_eq!(fields, ["name"]);
        assert_eq!(super::TEXT_CLOCKS.take(), 2);
        assert_eq!(controls.current_query_memory_bytes(), memory.bytes());
    }
}
