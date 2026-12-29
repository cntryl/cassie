#[derive(Debug, Clone)]
pub enum ClientMessage {
    Startup {
        user: String,
        database: Option<String>,
    },
    Password {
        user: String,
        password: String,
    },
    Query(String),
    Parse {
        name: String,
        query: String,
    },
    Bind {
        name: String,
        params: Vec<String>,
    },
    Describe(String),
    Execute {
        name: String,
        limit: Option<i64>,
    },
    Sync,
    Close(String),
    Unknown(String),
}

#[derive(Debug)]
pub enum ServerMessage {
    AuthenticationOk,
    AuthChallenge,
    ParseComplete,
    BindComplete,
    CloseComplete,
    RowDescription(Vec<RowDescriptionField>),
    DataRow(Vec<String>),
    CommandComplete(String),
    ReadyForQuery,
    ErrorResponse(String),
    SyncComplete,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct RowDescriptionField {
    pub name: String,
    pub data_type: String,
    pub type_oid: i64,
    pub typlen: i16,
    pub atttypmod: i32,
    pub format_code: i16,
    pub nullable: bool,
}

impl From<cassie_runtime::ColumnMeta> for RowDescriptionField {
    fn from(column: cassie_runtime::ColumnMeta) -> Self {
        Self {
            name: column.name,
            data_type: column.data_type,
            type_oid: column.type_oid,
            typlen: column.typlen,
            atttypmod: column.atttypmod,
            format_code: column.format_code,
            nullable: column.nullable,
        }
    }
}

#[derive(Debug, Clone)]
pub enum WireError {
    ParseError(String),
    BindError(String),
    NotAuthenticated,
    Unsupported(String),
}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WireError::ParseError(message) => write!(f, "parse error: {message}"),
            WireError::BindError(message) => write!(f, "bind error: {message}"),
            WireError::NotAuthenticated => write!(f, "not authenticated"),
            WireError::Unsupported(message) => write!(f, "unsupported: {message}"),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum ReadyState {
    Idle,
    InTransaction,
}

#[derive(Debug, Clone)]
pub struct PreparedStatement {
    pub id: u64,
    pub name: std::sync::Arc<str>,
    /// Shared with every portal bound from this statement, so Bind bumps a
    /// refcount instead of copying the text.
    pub query: std::sync::Arc<str>,
    /// `None` for an empty query string (only whitespace, comments or `;`),
    /// which PostgreSQL accepts and answers with `EmptyQueryResponse`.
    pub parsed: Option<std::sync::Arc<crate::sql::ast::ParsedStatement>>,
    pub sql_fingerprint: u64,
    pub parameter_count: usize,
    pub parameter_types: std::sync::Arc<Vec<i32>>,
    pub described: bool,
    pub(crate) memory: Option<std::sync::Arc<cassie_runtime::controls::QueryMemoryReservation>>,
}

#[derive(Debug)]
pub(crate) struct PreparedResultDescriptor {
    pub(crate) columns: Vec<cassie_runtime::ColumnMeta>,
    pub(crate) catalog_version: std::sync::atomic::AtomicU64,
    /// The context that `columns` were last derived in, when it is known to
    /// determine them.
    pub(crate) shape: parking_lot::Mutex<Option<crate::app::ResultShapeContext>>,
    pub(crate) _memory: cassie_runtime::controls::QueryMemoryReservation,
}

impl PreparedResultDescriptor {
    pub(crate) fn catalog_version(&self) -> u64 {
        self.catalog_version
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Records where a new derivation gave these same columns.
    pub(crate) fn confirm(&self, version: u64, shape: Option<crate::app::ResultShapeContext>) {
        self.catalog_version
            .store(version, std::sync::atomic::Ordering::Release);
        *self.shape.lock() = shape;
    }

    /// Whether a derivation in `shape` is known to give these columns.
    pub(crate) fn holds_in(&self, shape: Option<crate::app::ResultShapeContext>) -> bool {
        shape.is_some() && *self.shape.lock() == shape
    }
}

#[derive(Debug)]
pub struct Portal {
    pub name: String,
    pub statement_name: String,
    pub prepared_id: u64,
    pub params: Vec<crate::types::Value>,
    pub result_formats: Vec<i16>,
    /// Admission for the retained Bind fields, index names and decoded values.
    pub parameter_memory: Vec<cassie_runtime::controls::QueryMemoryReservation>,
    pub described: bool,
    pub suspended: Option<PortalSuspended>,
    /// Command tag reported when a portal that already ran to completion is
    /// executed again; the statement itself is never re-run.
    pub completed_command: Option<String>,
}

#[derive(Debug)]
pub struct PortalSuspended {
    /// The complete immutable payload remains owned while any page is retained.
    pub result: cassie_runtime::QueryResult,
    pub row_offset: usize,
    pub row_description_sent: bool,
    pub streaming: bool,
    pub rows_emitted: usize,
    pub cancellation: Option<cassie_runtime::controls::QueryCancellationHandle>,
    pub portal_memory: Option<cassie_runtime::controls::QueryMemoryReservation>,
}

impl ServerMessage {
    #[must_use]
    pub fn as_wire(&self) -> String {
        match self {
            ServerMessage::AuthenticationOk => "OK auth".to_string(),
            ServerMessage::AuthChallenge => "AUTH".to_string(),
            ServerMessage::ParseComplete => "PARSE_OK".to_string(),
            ServerMessage::BindComplete => "BIND_OK".to_string(),
            ServerMessage::CloseComplete => "CLOSE_OK".to_string(),
            ServerMessage::RowDescription(cols) => {
                let payload = serde_json::to_string(cols).unwrap_or_else(|_| "[]".to_string());
                format!("ROWDESC {payload}")
            }
            ServerMessage::DataRow(values) => format!("DATAROW {}", values.join("\t")),
            ServerMessage::CommandComplete(msg) => format!("DONE {msg}"),
            ServerMessage::ReadyForQuery => "READY_FOR_QUERY".to_string(),
            ServerMessage::ErrorResponse(msg) => format!("ERR {msg}"),
            ServerMessage::SyncComplete => "SYNC".to_string(),
        }
    }
}

#[must_use]
/// Encodes one newline-delimited text frame.
///
/// Test and benchmark harness only (`tests/pgwire_core.rs`); the served
/// path encodes binary frames in `pgwire::connection`.
pub fn encode(message: &ServerMessage) -> Vec<u8> {
    let mut out = Vec::new();
    let text = message.as_wire();
    out.extend_from_slice(text.as_bytes());
    out.push(b'\n');
    out
}

/// Decodes one newline-delimited text frame.
///
/// This is a line-oriented test and benchmark harness, not the live wire
/// path: the server speaks the binary protocol through
/// `pgwire::connection`, and `crates/cassie-e2e/benches/support/workloads/pgwire.rs` is the
/// only caller. Do not reach for it when implementing protocol behavior.
pub fn decode(line: &str) -> ClientMessage {
    let trimmed = line.trim_end();
    if trimmed.starts_with("STARTUP") {
        return decode_startup(trimmed);
    }
    if trimmed.starts_with("PASSWORD") {
        return decode_password(trimmed);
    }
    if trimmed.starts_with("PARSE") {
        let rest = trimmed.trim_start_matches("PARSE").trim();
        let (name, query) = if let Some((left, right)) = rest.split_once('|') {
            (left.to_string(), right.to_string())
        } else {
            let mut parts = rest.splitn(2, char::is_whitespace);
            let left = parts.next().unwrap_or("_pstmt_").trim().to_string();
            let right = parts.next().unwrap_or("").trim().to_string();
            if right.is_empty() {
                ("_pstmt_".to_string(), left)
            } else {
                (left, right)
            }
        };
        return ClientMessage::Parse { name, query };
    }
    if trimmed.starts_with("BIND") {
        let rest = trimmed.trim_start_matches("BIND").trim();
        let (name, params) = if let Some((head, tail)) = rest.split_once('|') {
            let mut values = Vec::new();
            let mut head_parts = head.split_whitespace();
            let name = head_parts.next().unwrap_or("_pstmt_").to_string();
            if let Some(first) = head_parts.next() {
                values.push(first.to_string());
            }
            for value in tail.split('|') {
                let trimmed = value.trim();
                if !trimmed.is_empty() {
                    values.push(trimmed.to_string());
                }
            }
            (name, values)
        } else {
            let mut split = rest.split_whitespace();
            let name = split.next().unwrap_or("_pstmt_").to_string();
            let params = split.map(std::string::ToString::to_string).collect();
            (name, params)
        };
        let name = if name.is_empty() {
            "_pstmt_".to_string()
        } else {
            name
        };
        let params = if params.is_empty() {
            Vec::new()
        } else {
            params
        };
        return ClientMessage::Bind { name, params };
    }
    if trimmed.starts_with("DESCRIBE") {
        let rest = trimmed.trim_start_matches("DESCRIBE").trim();
        let name = rest.split_whitespace().next().unwrap_or("_pstmt_");
        return ClientMessage::Describe(name.to_string());
    }
    if trimmed.starts_with("EXECUTE") {
        let rest = trimmed.trim_start_matches("EXECUTE").trim();
        let mut parts = rest.split_whitespace();
        let name = parts.next().unwrap_or("_pstmt_").to_string();
        let limit = parts.next().and_then(|raw| raw.parse::<i64>().ok());
        return ClientMessage::Execute { name, limit };
    }
    if trimmed.starts_with("CLOSE") {
        let name = trimmed
            .trim_start_matches("CLOSE")
            .split_whitespace()
            .next()
            .unwrap_or("_pstmt_");
        return ClientMessage::Close(name.to_string());
    }
    if trimmed == "SYNC" {
        return ClientMessage::Sync;
    }
    if trimmed.starts_with("QUERY") {
        return ClientMessage::Query(trimmed.trim_start_matches("QUERY").trim().to_string());
    }
    ClientMessage::Unknown(trimmed.to_string())
}

fn decode_startup(trimmed: &str) -> ClientMessage {
    let mut user = "root".to_string();
    let mut database = None;
    let parts: Vec<_> = trimmed.split_whitespace().collect();
    for part in parts.iter().skip(1) {
        if let Some((key, value)) = part.split_once('=') {
            match key.to_lowercase().as_str() {
                "user" => user = value.to_string(),
                "database" => database = Some(value.to_string()),
                _ => {}
            }
        }
    }
    ClientMessage::Startup { user, database }
}

fn decode_password(trimmed: &str) -> ClientMessage {
    let parts: Vec<_> = trimmed.split_whitespace().collect();
    let mut user = "root".to_string();
    let mut password = String::new();

    for part in parts.iter().skip(1) {
        if let Some((key, value)) = part.split_once('=') {
            match key.to_lowercase().as_str() {
                "user" => user = value.to_string(),
                "password" => password = value.to_string(),
                _ => {}
            }
        } else if parts.len() > 1 && password.is_empty() {
            password = part.to_string();
        }
    }

    ClientMessage::Password { user, password }
}
