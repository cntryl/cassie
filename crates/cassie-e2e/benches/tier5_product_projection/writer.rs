use cassie::app::{Cassie, CassieSession, SessionTransactionStatus};
use cassie_runtime::CassieError;

pub(super) const TABLE: &str = "product_projection_rows";

pub(super) fn apply(
    cassie: &Cassie,
    session: &CassieSession,
    id: i64,
    position: i64,
) -> Result<(), CassieError> {
    let email = format!("row-{id}-version-{position}");
    let row = format!("UPDATE {TABLE} SET email = '{email}' WHERE id = {id}");
    let checkpoint = format!("UPDATE product_projection_checkpoint SET position = {position}");
    let outcome = (|| {
        for statement in [
            "BEGIN",
            "SET LOCAL cassie.projection_write_mode = 'replayable'",
            row.as_str(),
            checkpoint.as_str(),
        ] {
            cassie.execute_sql(session, statement, Vec::new())?;
        }
        // COMMIT also returns its tag on an idle session, where it publishes nothing.
        if !session.is_transaction_active() {
            return Err(CassieError::Execution(
                "product projection requires an active transaction at COMMIT".to_owned(),
            ));
        }
        let committed = cassie.execute_sql(session, "COMMIT", Vec::new())?;
        if committed.command() != "COMMIT" {
            return Err(CassieError::Execution(format!(
                "product projection expected COMMIT, received {}",
                committed.command()
            )));
        }
        Ok(())
    })();
    if outcome.is_err() && session.transaction_status_snapshot() != SessionTransactionStatus::Idle {
        session.rollback_transaction();
    }
    outcome
}
