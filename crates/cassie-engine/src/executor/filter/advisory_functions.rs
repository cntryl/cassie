//! `pg_advisory_lock` and its variants. They return `void` or whether the lock
//! was taken or released; see [`crate::app::advisory_locks`].
use super::{CassieSession, QueryError, Value};
use crate::app::advisory_locks::{AdvisoryMode, AdvisoryName, AdvisoryRequest, AdvisoryScope};
use cassie_runtime::CassieError;

enum Call {
    Lock { scope: AdvisoryScope, wait: bool },
    Unlock,
    UnlockAll,
}

pub(super) fn evaluate(
    name: &str,
    args: &[Value],
    session: Option<&CassieSession>,
) -> Option<Result<Value, QueryError>> {
    let local = name.strip_prefix("pg_catalog.").unwrap_or(name);
    let (base, mode) = local
        .strip_suffix("_shared")
        .map_or((local, AdvisoryMode::Exclusive), |base| {
            (base, AdvisoryMode::Shared)
        });
    let lock = |scope, wait| Call::Lock { scope, wait };
    let call = match base {
        "pg_advisory_lock" => lock(AdvisoryScope::Session, true),
        "pg_try_advisory_lock" => lock(AdvisoryScope::Session, false),
        "pg_advisory_xact_lock" => lock(AdvisoryScope::Transaction, true),
        "pg_try_advisory_xact_lock" => lock(AdvisoryScope::Transaction, false),
        "pg_advisory_unlock" => Call::Unlock,
        "pg_advisory_unlock_all" => Call::UnlockAll,
        _ => return None,
    };
    let result = session
        .ok_or_else(|| CassieError::Execution(format!("{local} requires a session")))
        .and_then(|session| run(local, &call, mode, args, session));
    Some(result.map_err(QueryError::Cassie))
}

fn run(
    function: &str,
    call: &Call,
    mode: AdvisoryMode,
    args: &[Value],
    session: &CassieSession,
) -> Result<Value, CassieError> {
    // `void` is not NULL: it renders as an empty string, as in PostgreSQL.
    let void = || Value::String(String::new());
    if matches!(call, Call::UnlockAll) {
        session.unlock_all_advisory_locks();
        return Ok(void());
    }
    if args.iter().any(Value::is_null) {
        return Ok(Value::Null);
    }
    let name = lock_name(function, args)?;
    match *call {
        Call::Lock { scope, wait } => {
            let taken = session.take_advisory_lock(AdvisoryRequest { name, mode, scope }, wait)?;
            Ok(if wait { void() } else { Value::Bool(taken) })
        }
        Call::Unlock | Call::UnlockAll => Ok(Value::Bool(session.unlock_advisory_lock(name, mode))),
    }
}

fn lock_name(function: &str, args: &[Value]) -> Result<AdvisoryName, CassieError> {
    let int = |key: &i64| {
        i32::try_from(*key).map_err(|_| CassieError::Execution("integer out of range".into()))
    };
    match args {
        [Value::Int64(key)] => Ok(AdvisoryName::One(*key)),
        [Value::Int64(first), Value::Int64(second)] => {
            Ok(AdvisoryName::Two(int(first)?, int(second)?))
        }
        _ => Err(CassieError::Planner(format!(
            "{function} expects one BIGINT key or two INT keys"
        ))),
    }
}
