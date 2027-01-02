//! The deletes of an explicit enforcement, committed in the batches of the
//! scheduled job.

use super::super::dml_referential_actions::{
    delete_existing_row, ChildRows, DeleteOutcome, ReferentialScope,
};
use super::scheduled::BATCH_ROWS;
use super::{check_timeout, Cassie, QueryError};
use crate::app::{StatementMutationBatch, TransactionRowChange};
use cassie_runtime::controls::QueryExecutionControls;

pub(super) struct Deletes<'a> {
    cassie: &'a Cassie,
    collection: &'a str,
    controls: &'a QueryExecutionControls,
    batch: StatementMutationBatch,
    children: ChildRows,
    /// The rows of the open batch.
    staged: usize,
    deleted: u64,
    restricted: u64,
}

impl<'a> Deletes<'a> {
    pub(super) fn new(
        cassie: &'a Cassie,
        collection: &'a str,
        controls: &'a QueryExecutionControls,
    ) -> Result<Self, QueryError> {
        Ok(Self {
            cassie,
            collection,
            controls,
            batch: cassie.new_statement_batch(None)?,
            children: ChildRows::default(),
            staged: 0,
            deleted: 0,
            restricted: 0,
        })
    }

    pub(super) fn delete(&mut self, row_id: &str) -> Result<(), QueryError> {
        check_timeout(self.controls)?;
        let session = self.batch.session();
        // The delete of an earlier row can have cascaded to this one.
        if session
            .document_change(self.collection, row_id)
            .is_some_and(|change| matches!(change, TransactionRowChange::Delete))
        {
            self.deleted += 1;
            return Ok(());
        }
        let Some(current) =
            self.cassie
                .get_document_for_session(Some(session), self.collection, row_id)?
        else {
            return Ok(());
        };
        let scope = ReferentialScope {
            cassie: self.cassie,
            session: Some(session),
            controls: self.controls,
            children: &self.children,
        };
        match delete_existing_row(&scope, self.collection, row_id, &current.payload)? {
            DeleteOutcome::Deleted(true) => self.deleted += 1,
            DeleteOutcome::Restricted(_) => self.restricted += 1,
            DeleteOutcome::Deleted(false) => {}
        }
        self.staged += 1;
        if self.staged == BATCH_ROWS {
            self.publish()?;
        }
        Ok(())
    }

    fn publish(&mut self) -> Result<(), QueryError> {
        #[cfg(test)]
        super::ownership_tests::reach(super::ownership_tests::Boundary::BeforeBatchPublication);
        let next = self.cassie.new_statement_batch(None)?;
        let batch = std::mem::replace(&mut self.batch, next);
        self.children = ChildRows::default();
        self.staged = 0;
        self.cassie
            .publish_statement_batch(None, batch, self.controls)?;
        Ok(())
    }

    /// Commits the last batch. Returns the deleted rows and those that a foreign
    /// key keeps.
    pub(super) fn finish(mut self) -> Result<(u64, u64), QueryError> {
        if self.staged > 0 {
            self.publish()?;
        }
        Ok((self.deleted, self.restricted))
    }
}
