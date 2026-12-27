//! Values that a statement reserves together for the column defaults of its
//! rows (#2049). One storage commit then serves up to [`BLOCK`] rows.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};

use cassie_runtime::CassieError;

use super::bulk_ingest::CopyIngestOptions;
use super::{Cassie, CassieSession};
use crate::catalog::{SequenceError, SequenceMeta};
use cassie_storage::adapter::Midge;

/// The most values that one commit reserves.
const BLOCK: usize = 64;

thread_local! {
    static CURRENT: RefCell<Option<Blocks>> = const { RefCell::new(None) };
}

struct Blocks {
    /// How many rows of the statement can still draw a value.
    rows: usize,
    by_sequence: HashMap<u64, Block>,
}

struct Block {
    values: VecDeque<i64>,
    /// The resets of sequences that storage had counted before the block.
    resets: u64,
}

/// The reservations of the statement that runs on this thread. What it does
/// not use is discarded, which leaves a gap.
pub(crate) struct SequenceBlocks(());

impl Drop for SequenceBlocks {
    fn drop(&mut self) {
        CURRENT.with(|current| current.borrow_mut().take());
    }
}

impl SequenceBlocks {
    /// Starts reserving for a statement in which each of `rows` rows draws the
    /// same defaults, unless an enclosing statement already does.
    pub(crate) fn start(rows: usize) -> Option<Self> {
        CURRENT.with(|current| {
            let mut current = current.borrow_mut();
            if current.is_some() || rows < 2 {
                return None;
            }
            *current = Some(Blocks {
                rows,
                by_sequence: HashMap::new(),
            });
            Some(Self(()))
        })
    }

    /// The same for the rows of a `COPY`. With a `DEFAULT` marker, the number of
    /// values is not known.
    pub(super) fn for_copy(rows: usize, options: &CopyIngestOptions<'_>) -> Option<Self> {
        Self::start(options.default_marker.map_or(rows, |_| 1))
    }

    /// Tells how many rows are left, the current one included.
    pub(crate) fn rows_left(rows: usize) {
        CURRENT.with(|current| {
            if let Some(blocks) = current.borrow_mut().as_mut() {
                blocks.rows = rows;
            }
        });
    }
}

/// The next value that the statement reserved from the sequence `identity`.
/// A reset of any sequence since then ends the reservation.
pub(crate) fn reserved_value(midge: &Midge, identity: u64) -> Option<i64> {
    CURRENT.with(|current| {
        let mut current = current.borrow_mut();
        let block = current.as_mut()?.by_sequence.get_mut(&identity)?;
        if block.resets != midge.sequence_resets() {
            block.values.clear();
        }
        block.values.pop_front()
    })
}

/// How many values the statement can use, with the one it needs now.
fn wanted() -> usize {
    CURRENT.with(|current| {
        current
            .borrow()
            .as_ref()
            .map_or(1, |blocks| blocks.rows.clamp(1, BLOCK))
    })
}

fn keep(identity: u64, resets: u64, values: VecDeque<i64>) {
    CURRENT.with(|current| {
        if let Some(blocks) = current.borrow_mut().as_mut() {
            blocks
                .by_sequence
                .insert(identity, Block { values, resets });
        }
    });
}

/// Up to `count` values. A sequence that runs out gives what it has left.
fn draw(metadata: &mut SequenceMeta, count: usize) -> Result<VecDeque<i64>, SequenceError> {
    let mut values = VecDeque::from([metadata.advance()?]);
    while values.len() < count {
        let Ok(value) = metadata.advance() else {
            break;
        };
        values.push_back(value);
    }
    Ok(values)
}

impl Cassie {
    /// `nextval` for the column default of a row, out of the block that the
    /// statement reserved, and out of a new one when that is used up.
    pub(super) fn draw_reserved_value(
        &self,
        session: Option<&CassieSession>,
        sequence: &str,
    ) -> Result<i64, CassieError> {
        let metadata = self.catalog.get_sequence(sequence);
        let Some(metadata) = metadata.filter(|metadata| metadata.object_id != 0) else {
            return self.advance_sequence(session, sequence, SequenceMeta::advance);
        };
        if let Some(session) = session {
            session.admit_sequence_projection_effect()?;
        }
        let identity = metadata.object_id;
        if let Some(value) = reserved_value(&self.midge, identity) {
            if let Some(session) = session {
                session.record_sequence_value(&metadata.name, identity, value, true)?;
            }
            return Ok(value);
        }
        let count = wanted();
        if count == 1 || self.midge.is_private_sequence(&metadata)? {
            return self.advance_sequence(session, sequence, SequenceMeta::advance);
        }
        self.midge.with_sequence_update_gate(sequence, || {
            let resets = self.midge.sequence_resets();
            let (mut values, updated) =
                self.midge.update_sequence_retrying(sequence, |metadata| {
                    draw(metadata, count).map_err(Into::into)
                })?;
            let value = values.pop_front().ok_or_else(|| {
                CassieError::Execution(format!("sequence '{sequence}' gave no value"))
            })?;
            let history = session.map_or(Ok(()), |session| {
                session.record_sequence_value(&updated.name, updated.object_id, value, true)
            });
            self.publication_catalog.update_sequence_cursor(&updated);
            if let Some(session) = session {
                session.mirror_published_sequence_cursor(&updated);
            }
            history?;
            keep(identity, resets, values);
            Ok(value)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Cassie, CassieSession};
    use super::{draw, SequenceBlocks, BLOCK};
    use crate::catalog::SequenceMeta;
    use crate::types::{DataType, Value};

    fn fixture(sql: &[&str]) -> (Cassie, CassieSession) {
        let cassie =
            Cassie::new_in_memory_with_config(crate::config::CassieRuntimeConfig::default())
                .expect("memory fixture");
        cassie.startup().expect("startup");
        let session = cassie.create_session("tester", None);
        for statement in sql {
            run(&cassie, &session, statement);
        }
        (cassie, session)
    }

    fn run(cassie: &Cassie, session: &CassieSession, sql: &str) -> Vec<Vec<Value>> {
        cassie
            .execute_sql(session, sql, vec![])
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
            .rows()
            .to_vec()
    }

    /// Refs #2049.
    #[test]
    fn should_reserve_no_more_values_than_rows_are_left() {
        // Arrange
        let (cassie, session) = fixture(&["CREATE TABLE g (id SERIAL, v INT)"]);

        // Act
        run(&cassie, &session, "INSERT INTO g (v) VALUES (1), (2), (3)");
        let after = run(
            &cassie,
            &session,
            "INSERT INTO g (v) VALUES (4) RETURNING id",
        );

        // Assert
        assert_eq!(after, [[Value::Int64(4)]]);
    }

    /// Refs #2049.
    #[test]
    fn should_discard_a_block_after_a_reset_to_the_same_value() {
        // Arrange
        let (cassie, session) = fixture(&["CREATE TABLE g (id SERIAL, v INT)"]);
        let sequence = "g_id_seq";
        let _blocks = SequenceBlocks::start(10).expect("no other statement");
        let first = cassie
            .draw_reserved_value(Some(&session), sequence)
            .expect("first");

        // Act
        let second = cassie
            .draw_reserved_value(Some(&session), sequence)
            .expect("second");
        run(&cassie, &session, "SELECT setval('g_id_seq', 10)");
        let after = cassie
            .draw_reserved_value(Some(&session), sequence)
            .expect("after the reset");

        // Assert
        assert_eq!([first, second, after], [1, 2, 11]);
    }

    /// Refs #2049.
    #[test]
    fn should_give_an_explicit_nextval_the_next_value_of_the_block() {
        // Arrange
        let (cassie, session) = fixture(&["CREATE TABLE g (id SERIAL, v INT)"]);
        let _blocks = SequenceBlocks::start(10).expect("no other statement");
        let first = cassie
            .draw_reserved_value(Some(&session), "g_id_seq")
            .expect("first");

        // Act
        let explicit = run(&cassie, &session, "SELECT nextval('g_id_seq')");
        let state = run(&cassie, &session, "SELECT currval('g_id_seq'), lastval()");

        // Assert
        assert_eq!(first, 1);
        assert_eq!(explicit, [[Value::Int64(2)]]);
        assert_eq!(state, [[Value::Int64(2), Value::Int64(2)]]);
    }

    /// Refs #2049.
    #[test]
    fn should_give_the_values_that_an_exhausted_sequence_has_left() {
        // Arrange
        let mut metadata = SequenceMeta::new("s", DataType::BigInt);
        metadata.max_value = 3;

        // Act
        let values = draw(&mut metadata, BLOCK).expect("values are left");
        let exhausted = draw(&mut metadata, BLOCK);

        // Assert
        assert_eq!(values, [1, 2, 3]);
        assert!(exhausted.is_err());
    }
}
