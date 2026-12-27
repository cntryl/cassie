//! `pg_stat_activity` and `pg_stat_statements` (#2073).
//!
//! A role without administrator rights sees the statements of its own
//! sessions. Those of others are hidden here, before any filter or order.

use super::virtual_views_session_objects::text;
use super::VirtualRow;
use crate::app::session_activity::{BackendSnapshot, StatementKey, StatementTotals};
use crate::app::CassieSession;
use crate::catalog::object_identity::ObjectScope;
use crate::catalog::Catalog;
use crate::types::extended::ExtendedType;
use crate::types::typed::TypedValue;
use crate::types::{ColumnName, DataType, ObjectIdKind, Value};
use cassie_catalog::virtual_views::pg::database_oid;
use cassie_catalog::LookupScope;

const ACTIVITY: &str = "pg_catalog.pg_stat_activity";
const STATEMENTS: &str = "pg_catalog.pg_stat_statements";
const HIDDEN: &str = "<insufficient privilege>";

pub(super) fn schema_factory(name: &str) -> Option<super::virtual_views_schema::SchemaFactory> {
    match name {
        ACTIVITY => Some(activity_columns),
        STATEMENTS => Some(statement_columns),
        _ => None,
    }
}

fn activity_columns() -> Vec<(String, DataType)> {
    let time = || DataType::Extended(ExtendedType::TimestampTz { precision: None });
    named([
        ("datid", DataType::ObjectId(ObjectIdKind::Oid)),
        ("datname", DataType::Name),
        ("pid", DataType::Int),
        ("leader_pid", DataType::Int),
        ("usesysid", DataType::ObjectId(ObjectIdKind::Oid)),
        ("usename", DataType::Name),
        ("application_name", DataType::Text),
        ("client_addr", DataType::Extended(ExtendedType::Inet)),
        ("client_hostname", DataType::Text),
        ("client_port", DataType::Int),
        ("backend_start", time()),
        ("xact_start", time()),
        ("query_start", time()),
        ("state_change", time()),
        ("wait_event_type", DataType::Text),
        ("wait_event", DataType::Text),
        ("state", DataType::Text),
        ("backend_xid", DataType::BigInt),
        ("backend_xmin", DataType::BigInt),
        ("query_id", DataType::BigInt),
        ("query", DataType::Text),
        ("backend_type", DataType::Text),
    ])
}

fn statement_columns() -> Vec<(String, DataType)> {
    named([
        ("userid", DataType::ObjectId(ObjectIdKind::Oid)),
        ("dbid", DataType::ObjectId(ObjectIdKind::Oid)),
        ("toplevel", DataType::Boolean),
        ("queryid", DataType::BigInt),
        ("query", DataType::Text),
        ("calls", DataType::BigInt),
        ("total_exec_time", DataType::Float),
        ("min_exec_time", DataType::Float),
        ("max_exec_time", DataType::Float),
        ("mean_exec_time", DataType::Float),
        ("rows", DataType::BigInt),
    ])
}

fn named<const COLUMNS: usize>(columns: [(&str, DataType); COLUMNS]) -> Vec<(String, DataType)> {
    columns
        .into_iter()
        .map(|(name, data_type)| (name.to_owned(), data_type))
        .collect()
}

pub(super) fn rows(
    catalog: &Catalog,
    name: &str,
    current_database: Option<&str>,
    session: Option<&CassieSession>,
) -> Option<Vec<VirtualRow>> {
    if !matches!(name, ACTIVITY | STATEMENTS) {
        return None;
    }
    let Some((session, registry)) =
        session.and_then(|session| Some((session, session.backend().registry()?)))
    else {
        return Some(Vec::new());
    };
    let database = current_database.unwrap_or("postgres");
    let search_path = session.cached_search_path();
    let scope = ObjectScope::new(
        catalog,
        LookupScope {
            database,
            search_path: &search_path,
            enforce_database_scope: current_database.is_some(),
        },
    );
    let role = |user: &str| {
        scope
            .role_oid(user)
            .map_or(Value::Null, |oid| Value::Int64(i64::from(oid)))
    };
    let restricted = crate::app::session_is_unprivileged(catalog, session);
    let visible = |user: &str| !restricted || user == session.user;
    Some(if name == ACTIVITY {
        registry
            .snapshot()
            .into_iter()
            .filter(|backend| backend.activity.database.eq_ignore_ascii_case(database))
            .map(|backend| {
                let user = &backend.activity.user;
                activity_row(&backend, role(user), visible(user))
            })
            .collect()
    } else {
        registry
            .totals()
            .into_iter()
            .filter(|(key, _)| key.database.eq_ignore_ascii_case(database))
            .map(|(key, totals)| statement_row(&key, &totals, role(&key.user), visible(&key.user)))
            .collect()
    })
}

fn activity_row(backend: &BackendSnapshot, role: Value, visible: bool) -> VirtualRow {
    let activity = &backend.activity;
    let shown = |value: Value| if visible { value } else { Value::Null };
    let time = |micros: Option<i64>| {
        shown(micros.map_or(Value::Null, |micros| {
            Value::Typed(TypedValue::TimestampTz(micros))
        }))
    };
    let word = |value: Option<&str>| {
        shown(value.map_or(Value::Null, |value| Value::String(value.to_owned())))
    };
    let client = activity.client.and_then(|address| {
        crate::types::extended::network::parse_network(&address.to_string(), false).ok()
    });
    vec![
        column("datid", Value::Int64(database_oid(&activity.database))),
        text("datname", &activity.database),
        column("pid", Value::Int64(i64::from(backend.process_id))),
        column("leader_pid", Value::Null),
        column("usesysid", role),
        text("usename", &activity.user),
        text("application_name", &activity.application_name),
        column(
            "client_addr",
            shown(client.map_or(Value::Null, |address| {
                Value::Typed(TypedValue::Inet(address))
            })),
        ),
        column("client_hostname", Value::Null),
        column("client_port", Value::Null),
        column("backend_start", time(Some(activity.backend_start))),
        column("xact_start", time(activity.transaction_start)),
        column("query_start", time(activity.query_start)),
        column("state_change", time(Some(activity.state_change))),
        column("wait_event_type", word(backend.wait.map(|wait| wait.0))),
        column("wait_event", word(backend.wait.map(|wait| wait.1))),
        column("state", word(Some(activity.state.name()))),
        column("backend_xid", Value::Null),
        column("backend_xmin", Value::Null),
        column("query_id", Value::Null),
        text("query", if visible { &activity.query } else { HIDDEN }),
        column("backend_type", word(Some("client backend"))),
    ]
}

fn statement_row(
    key: &StatementKey,
    totals: &StatementTotals,
    role: Value,
    visible: bool,
) -> VirtualRow {
    let count = |value: u64| Value::Int64(i64::try_from(value).unwrap_or(i64::MAX));
    let calls = f64::from(u32::try_from(totals.calls).unwrap_or(u32::MAX));
    vec![
        column("userid", role),
        column("dbid", Value::Int64(database_oid(&key.database))),
        column("toplevel", Value::Bool(true)),
        column("queryid", Value::Null),
        text("query", if visible { &key.query } else { HIDDEN }),
        column("calls", count(totals.calls)),
        column("total_exec_time", Value::Float64(totals.total_ms)),
        column("min_exec_time", Value::Float64(totals.min_ms)),
        column("max_exec_time", Value::Float64(totals.max_ms)),
        column("mean_exec_time", Value::Float64(totals.total_ms / calls)),
        column("rows", count(totals.rows)),
    ]
}

fn column(name: &str, value: Value) -> (ColumnName, Value) {
    (name.to_owned().into(), value)
}
