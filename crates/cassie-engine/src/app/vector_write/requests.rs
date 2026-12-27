//! Requests the embeddings of a statement in batches, while it holds no lock.
//!
//! A statement runs once to find the texts that need an embedding. Its rows get
//! a placeholder and are never published. The statement then gives its write
//! gates back, asks the provider for all texts together and runs again. A text
//! that another session changed in the meantime is found by the new run.

use std::cell::RefCell;
use std::collections::HashMap;

use cassie_runtime::controls::{QueryExecutionControls, QueryMemoryReservation};
use cassie_runtime::CassieError;

use crate::app::Cassie;
use crate::embeddings::{Embedding, VectorIndexRecord};

/// How often a statement runs to find texts. After that it requests the
/// missing embeddings under its write gates, so that it ends although other
/// sessions keep changing its texts.
const COLLECTING_RUNS: u32 = 4;

thread_local! {
    static CURRENT: RefCell<Option<Requests>> = const { RefCell::new(None) };
}

#[derive(Default)]
struct Requests {
    runs: u32,
    missing: Vec<String>,
    ready: HashMap<String, Embedding>,
    /// The values that each sequence gave to the statement, in their order.
    drawn: HashMap<String, Vec<i64>>,
    /// How many of them the current run has used.
    used: HashMap<String, usize>,
}

/// What a row stores for a source text.
pub(super) enum Lookup {
    Ready(Embedding),
    /// The text is requested after this run, which must not publish.
    Requested,
    /// The caller asks the provider itself.
    Direct,
}

/// The requests of the statement that runs on this thread.
pub(crate) struct EmbeddingRequests {
    /// The memory of the texts and embeddings that are kept until the end.
    memory: RefCell<Vec<QueryMemoryReservation>>,
}

impl Drop for EmbeddingRequests {
    fn drop(&mut self) {
        CURRENT.with(|current| current.borrow_mut().take());
    }
}

impl EmbeddingRequests {
    /// Starts collecting, unless an enclosing statement already does.
    pub(crate) fn start() -> Option<Self> {
        CURRENT.with(|current| {
            let mut current = current.borrow_mut();
            if current.is_some() {
                return None;
            }
            *current = Some(Requests::default());
            Some(Self {
                memory: RefCell::default(),
            })
        })
    }

    /// Starts collecting when a write to `table` can need an embedding.
    pub(crate) fn for_write(cassie: &Cassie, table: &str) -> Option<Self> {
        if let Some(needs_embeddings) = cassie.held_write_gates(table) {
            return needs_embeddings.then(Self::start).flatten();
        }
        cassie
            .referential_write_collections(table)
            .iter()
            .flat_map(|collection| cassie.catalog.list_vector_indexes(collection))
            .any(|index| index.source_field != index.field)
            .then(Self::start)
            .flatten()
    }

    /// Requests the texts that the last run found. Returns whether the
    /// statement has to run again.
    pub(crate) fn request_missing(
        &self,
        cassie: &Cassie,
        controls: Option<&QueryExecutionControls>,
    ) -> Result<bool, CassieError> {
        let missing = with_current(|requests| std::mem::take(&mut requests.missing));
        let missing = missing.unwrap_or_default();
        if missing.is_empty() {
            return Ok(false);
        }
        let memory = controls
            .map(|controls| {
                controls.check_interruption()?;
                let texts = missing.iter().map(String::len).sum::<usize>();
                let values = cassie.embedding_provider.dimensions() * size_of::<f32>();
                controls.reserve_query_memory(
                    texts.saturating_add(missing.len().saturating_mul(values)),
                )
            })
            .transpose()?;
        self.memory.borrow_mut().extend(memory);
        let embeddings = cassie.request_embeddings(&missing, controls)?;
        with_current(|requests| {
            requests.runs += 1;
            requests.ready.extend(missing.into_iter().zip(embeddings));
            requests.used.clear();
        });
        Ok(true)
    }
}

/// Runs `statement`, a write to `table`, again after each request for the
/// embeddings that it needs.
pub(crate) fn with_embedding_requests<T, E: From<CassieError>>(
    cassie: &Cassie,
    table: &str,
    controls: Option<&QueryExecutionControls>,
    mut statement: impl FnMut() -> Result<T, E>,
) -> Result<T, E> {
    let Some(requests) = EmbeddingRequests::for_write(cassie, table) else {
        return statement();
    };
    loop {
        let result = statement();
        if result.is_ok() || !requests.request_missing(cassie, controls)? {
            return result;
        }
    }
}

/// Refuses to publish rows that still have a placeholder.
pub(crate) fn ensure_embeddings_are_ready() -> Result<(), CassieError> {
    if with_current(|requests| requests.missing.is_empty()).unwrap_or(true) {
        return Ok(());
    }
    Err(CassieError::Execution(
        "the embeddings of the statement were not requested yet".to_owned(),
    ))
}

/// The value that an earlier run of the statement drew from `sequence` at this
/// point. The new run uses it again, so that a request leaves no gap.
pub(crate) fn redrawn_sequence_value(sequence: &str) -> Option<i64> {
    with_current(|requests| {
        let used = requests.used.entry(sequence.to_owned()).or_default();
        let value = requests.drawn.get(sequence)?.get(*used).copied()?;
        *used += 1;
        Some(value)
    })
    .flatten()
}

/// Remembers a value that `sequence` gave to the statement.
pub(crate) fn remember_sequence_value(sequence: &str, value: i64) {
    with_current(|requests| {
        let drawn = requests.drawn.entry(sequence.to_owned()).or_default();
        drawn.push(value);
        requests.used.insert(sequence.to_owned(), drawn.len());
    });
}

pub(super) fn look_up(source: &str) -> Lookup {
    with_current(|requests| {
        if let Some(embedding) = requests.ready.get(source) {
            Lookup::Ready(embedding.clone())
        } else if requests.runs < COLLECTING_RUNS {
            requests.missing.push(source.to_owned());
            Lookup::Requested
        } else {
            Lookup::Direct
        }
    })
    .unwrap_or(Lookup::Direct)
}

/// A vector that every check of the column accepts.
pub(super) fn placeholder(index: &VectorIndexRecord) -> Embedding {
    let mut values = vec![0.0; index.metadata.dimensions];
    if let Some(first) = values.first_mut() {
        *first = 1.0;
    }
    Embedding { values }
}

fn with_current<T>(run: impl FnOnce(&mut Requests) -> T) -> Option<T> {
    CURRENT.with(|current| current.borrow_mut().as_mut().map(run))
}
