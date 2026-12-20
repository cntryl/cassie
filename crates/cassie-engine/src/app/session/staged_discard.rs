//! Discarding a dropped or truncated relation's staged row changes.

use super::{CassieSession, SessionTransactionStatus};
use cassie_runtime::CassieError;

impl CassieSession {
    /// Savepoints retain their original rows after the active relation changes.
    pub(crate) fn discard_staged_writes_for_relation(
        &self,
        collection: &str,
    ) -> Result<(), CassieError> {
        let mut transaction = self.transaction.lock();
        self.ensure_operation_current_locked(&transaction)?;
        if transaction.status != SessionTransactionStatus::InTransaction {
            return Ok(());
        }
        let controls = super::write_memory::controls();
        let writes = super::write_memory::without_collection(
            &transaction.writes,
            collection,
            controls.as_ref(),
        )?;
        let intents = transaction
            .conflict_intents
            .without_collection(collection, controls.as_ref())?;
        transaction.writes = writes;
        transaction.conflict_intents = intents;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::CassieSession;
    use crate::app::Cassie;
    use crate::config::{CassieRuntimeConfig, CassieRuntimeLimits};
    use crate::midge::adapter::PublicationControlScope;
    use cassie_runtime::controls::QueryExecutionControls;
    use cassie_runtime::CassieError;
    use std::sync::Arc;
    use std::time::Instant;

    #[test]
    fn should_keep_both_transaction_roots_when_filtered_intents_do_not_fit() {
        // Arrange
        let cassie = Cassie::new_in_memory_with_config(CassieRuntimeConfig::default())
            .expect("memory fixture");
        cassie.startup().expect("startup");
        let session: CassieSession = cassie.create_session("tester", None);
        for sql in [
            "CREATE TABLE discard_a (id INT PRIMARY KEY)",
            "CREATE TABLE discard_b (id INT PRIMARY KEY)",
            "BEGIN",
            "INSERT INTO discard_a VALUES (1) ON CONFLICT (id) DO NOTHING",
            "INSERT INTO discard_b VALUES (2) ON CONFLICT (id) DO NOTHING",
            "SAVEPOINT retained",
        ] {
            cassie.execute_sql(&session, sql, vec![]).expect("setup");
        }
        let collection = session
            .transaction_write_collections()
            .into_iter()
            .find(|name| crate::catalog::name_matches(name, "discard_a"))
            .expect("first collection");
        let original = session.transaction_write_snapshot();
        let controls = |budget| {
            QueryExecutionControls::from_limits(
                &CassieRuntimeLimits {
                    query_memory_budget_bytes: budget,
                    ..CassieRuntimeLimits::default()
                },
                Instant::now(),
            )
        };
        let ample = controls(8192);
        let row_candidate =
            super::super::write_memory::without_collection(&original, &collection, Some(&ample))
                .expect("size of replacement row directory");
        let row_peak = ample.peak_query_memory_bytes();
        drop(row_candidate);
        let tight = controls(row_peak);
        let intent_count = session.transaction_conflict_intents().len();

        // Act
        let rejected = {
            let _scope = PublicationControlScope::enter(Some(&tight));
            session.discard_staged_writes_for_relation(&collection)
        };

        // Assert
        assert!(matches!(rejected, Err(CassieError::ResourceLimit(_))));
        assert!(Arc::ptr_eq(
            &original,
            &session.transaction_write_snapshot()
        ));
        assert_eq!(session.transaction_conflict_intents().len(), intent_count);
        assert_eq!(intent_count, 2);
        assert_eq!(tight.peak_query_memory_bytes(), row_peak);
        assert_eq!(tight.current_query_memory_bytes(), 0);
    }
}
