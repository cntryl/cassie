//! `DISCARD {ALL | PLANS | SEQUENCES | TEMP}`.
//!
//! `DISCARD ALL` closes cursors, resets every setting to its connection
//! default, deallocates SQL and protocol prepared statements and forgets the
//! session's sequence history. Cassie compiles plans per statement through a
//! settings-keyed cache, so `DISCARD PLANS` has nothing session-owned to drop,
//! and it has no session-scoped temporary relations for `DISCARD TEMP`.

use super::command_result;
use crate::app::{Cassie, CassieSession};
use crate::sql::ast::DiscardTarget;
use cassie_runtime::controls::QueryExecutionControls;
use cassie_runtime::CassieError;
use cassie_runtime::QueryResult;

impl Cassie {
    pub(super) fn execute_discard(
        session: &CassieSession,
        target: DiscardTarget,
        controls: &QueryExecutionControls,
    ) -> Result<QueryResult, CassieError> {
        let command = crate::sql::ast::SessionObjectStatement::Discard(target).command_name();
        if target == DiscardTarget::All {
            session.validate_discard_all_owner()?;
        }
        let output = command_result(command, controls)?;
        match target {
            DiscardTarget::All => {
                session.discard_all_owned_state()?;
                session.discard_temporary_tables();
            }
            DiscardTarget::Sequences => session.discard_sequence_values_for_operation()?,
            DiscardTarget::Temp => session.discard_temporary_tables(),
            DiscardTarget::Plans => {}
        }
        Ok(output)
    }
}
