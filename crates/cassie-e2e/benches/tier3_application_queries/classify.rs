//! Charges profiled call stacks to a phase, a component and a function.
//!
//! Each stack lists its innermost frame first. Two rule sets read it, and in
//! each the innermost matching frame decides:
//!
//! - the *phase* is the request's lifecycle step: parse, bind, plan,
//!   execute, the engine's session handling, the pgwire protocol, the client
//!   or the harness;
//! - the *component* is the kind of work: storage reads, row decoding, value
//!   comparison, name resolution, memory accounting and so on.
//!
//! A storage read inside the executor is phase `execute`, component
//! `storage`. A column-name lookup made while executing is phase `execute`,
//! component `name_resolution`, not parsing. Allocation and memory copies cut
//! across both and are counted by the innermost symbol.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

type Rules = &'static [(&'static str, &'static [&'static str])];

/// Lifecycle phases. A more specific prefix must come before a general one.
/// There is no catch-all: every stack passes through the harness or the
/// pgwire server, so only an explicit rule may claim statement handling.
const PHASES: Rules = &[
    ("harness", &["tier3_application_queries::"]),
    (
        "pgwire_client",
        &[
            "tokio_postgres::",
            "postgres_protocol::",
            "postgres_types::",
        ],
    ),
    (
        "parse",
        &[
            "cassie_sql::parser",
            "cassie_sql::lexer",
            "cassie_engine::sql::parser",
            "cassie_engine::sql::parse_analysis",
        ],
    ),
    ("bind", &["cassie_engine::sql::binder", "cassie_binder::"]),
    ("plan", &["cassie_engine::planner::", "cassie_planner::"]),
    // The session's scan cursor feeds the executor; it is execution work.
    (
        "execute",
        &[
            "cassie_engine::executor::",
            "cassie_executor::",
            "cassie_expressions::",
            "cassie_mutations::",
            "cassie_ddl::",
            "cassie_maintenance::",
            "cassie_engine::app::document_scans",
        ],
    ),
    // Runtime helpers are called from every phase and claim none.
    ("session", &["cassie_engine::app::"]),
    (
        "pgwire_protocol",
        &["cassie_server::pgwire", "cassie_server::transport"],
    ),
    (
        "async_io",
        &[
            "tokio::",
            "mio::",
            "std::sys::net",
            "std::net::",
            "socket2::",
        ],
    ),
];

/// Kinds of work. A more specific prefix must come before a general one.
const COMPONENTS: Rules = &[
    ("harness", &["tier3_application_queries::"]),
    (
        "pgwire_client",
        &[
            "tokio_postgres::",
            "postgres_protocol::",
            "postgres_types::",
        ],
    ),
    (
        "sql_parser",
        &[
            "cassie_sql::parser",
            "cassie_sql::lexer",
            "cassie_engine::sql::parser",
            "cassie_engine::sql::parse_analysis",
        ],
    ),
    (
        "name_resolution",
        &[
            "cassie_sql::column_identifier",
            "cassie_sql::identifier_text",
            "cassie_core::catalog",
            "cassie_engine::catalog::",
            "cassie_catalog::",
            "cassie_engine::sql::catalog_scope",
        ],
    ),
    (
        "function_registry",
        &["cassie_sql::registry", "cassie_engine::sql::functions"],
    ),
    ("sql_other", &["cassie_sql::"]),
    ("binder", &["cassie_engine::sql::", "cassie_binder::"]),
    ("planner", &["cassie_engine::planner::", "cassie_planner::"]),
    (
        "memory_accounting",
        &[
            "cassie_core::request",
            "cassie_engine::runtime::owned_memory",
            "cassie_engine::runtime::accounted",
        ],
    ),
    ("interrupt_checks", &["cassie_engine::runtime::controls"]),
    (
        "feedback",
        &[
            "cassie_engine::runtime::feedback",
            "cassie_engine::runtime::operator_feedback_state",
            "cassie_engine::app::query_feedback",
            "cassie_engine::app::feedback_pending",
        ],
    ),
    (
        "metrics",
        &[
            "cassie_engine::runtime::snapshots",
            "cassie_engine::runtime::snapshot_metrics",
            "cassie_engine::runtime::read_path_metrics",
            "cassie_engine::app::query_metrics",
        ],
    ),
    ("schema_cleanup", &["cassie_engine::app::schema_cleanup"]),
    ("scan_cursor", &["cassie_engine::app::document_scans"]),
    ("row_decode", &["cassie_storage::row_blob"]),
    (
        "storage",
        &[
            "cassie_storage::",
            "cassie_engine::midge::",
            "cntryl_midge",
            "cntryl_lexkey::",
        ],
    ),
    ("values", &["cassie_engine::types::", "cassie_core::types"]),
    (
        "executor",
        &[
            "cassie_engine::executor::",
            "cassie_executor::",
            "cassie_expressions::",
            "cassie_mutations::",
            "cassie_ddl::",
            "cassie_maintenance::",
        ],
    ),
    (
        "pgwire_protocol",
        &["cassie_server::pgwire", "cassie_server::transport"],
    ),
    ("runtime", &["cassie_runtime::"]),
    ("session", &["cassie"]),
    (
        "async_io",
        &[
            "tokio::",
            "mio::",
            "std::sys::net",
            "std::net::",
            "socket2::",
        ],
    ),
];

/// Innermost symbols that are allocator work, wherever they are called from.
const ALLOCATION: &[&str] = &[
    "malloc",
    "free",
    "realloc",
    "calloc",
    "cfree",
    "_int_malloc",
    "_int_free",
    "_int_realloc",
    "malloc_consolidate",
    "__rust_alloc",
    "__rust_dealloc",
    "__rust_realloc",
    "__rdl_",
    "alloc::alloc::",
    "alloc::raw_vec::",
];

const COPY: &[&str] = &[
    "memcpy",
    "memmove",
    "__memcpy",
    "__memmove",
    "memset",
    "__memset",
];

/// Drops the `::h<hash>` suffix that legacy symbol mangling appends.
pub(super) fn clean(name: &str) -> String {
    match name.rsplit_once("::h") {
        Some((path, hash)) if hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()) => {
            path.to_owned()
        }
        _ => name.to_owned(),
    }
}

/// A path without generic-impl brackets: `<a::B as c::D>::f` reads as `a::B as c::D>::f`.
fn path(name: &str) -> &str {
    name.trim_start_matches('<')
}

fn first_match(stack: &[String], rules: Rules) -> Option<&'static str> {
    stack.iter().find_map(|frame| {
        let frame = path(frame);
        rules
            .iter()
            .find(|(_, prefixes)| prefixes.iter().any(|prefix| frame.starts_with(prefix)))
            .map(|(name, _)| *name)
    })
}

/// The lifecycle phase of one stack, innermost frame first.
pub(super) fn phase(stack: &[String]) -> &'static str {
    first_match(stack, PHASES).unwrap_or("other")
}

/// The kind of work of one stack, innermost frame first.
pub(super) fn component(stack: &[String]) -> &'static str {
    first_match(stack, COMPONENTS).unwrap_or("other")
}

/// The innermost Cassie function of one stack: the deepest place Cassie code
/// spent the sample, itself or in the library code it called.
pub(super) fn cassie_function(stack: &[String]) -> Option<&str> {
    stack
        .iter()
        .map(String::as_str)
        .find(|frame| path(frame).starts_with("cassie"))
}

fn innermost_is(stack: &[String], names: &[&str]) -> bool {
    stack
        .first()
        .is_some_and(|leaf| names.iter().any(|name| path(leaf).starts_with(name)))
}

/// Sample counts by phase and component, by innermost Cassie function and
/// by innermost symbol, plus the cross-cutting allocation and copy counts.
pub(super) struct Summary {
    pub(super) total: u64,
    pub(super) phases: BTreeMap<&'static str, BTreeMap<&'static str, u64>>,
    pub(super) functions: Vec<(String, u64)>,
    pub(super) leaves: Vec<(String, u64)>,
    pub(super) allocation: u64,
    pub(super) copy: u64,
}

pub(super) fn summarize(stacks: &[(Vec<String>, u64)], top: usize) -> Summary {
    let mut summary = Summary {
        total: 0,
        phases: BTreeMap::new(),
        functions: Vec::new(),
        leaves: Vec::new(),
        allocation: 0,
        copy: 0,
    };
    let mut functions = HashMap::<&str, u64>::new();
    let mut leaves = HashMap::<&str, u64>::new();
    for (stack, count) in stacks {
        summary.total += count;
        *summary
            .phases
            .entry(phase(stack))
            .or_default()
            .entry(component(stack))
            .or_default() += count;
        *functions
            .entry(cassie_function(stack).unwrap_or("(no cassie frame)"))
            .or_default() += count;
        *leaves
            .entry(stack.first().map_or("(empty)", String::as_str))
            .or_default() += count;
        if innermost_is(stack, ALLOCATION) {
            summary.allocation += count;
        }
        if innermost_is(stack, COPY) {
            summary.copy += count;
        }
    }
    summary.functions = ranked(functions, top);
    summary.leaves = ranked(leaves, top);
    summary
}

fn ranked(counts: HashMap<&str, u64>, top: usize) -> Vec<(String, u64)> {
    let mut ranked = counts
        .into_iter()
        .map(|(name, count)| (name.to_owned(), count))
        .collect::<Vec<_>>();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(top);
    ranked
}

/// The path to classify a frame by. A symbol the compiler kept is already
/// qualified; an inlined frame carries only its short name, so its module
/// comes from its source file: a workspace crate, a registry crate or the
/// standard library.
pub(super) fn qualify(name: &str, file: Option<&Path>) -> String {
    let qualified = name.starts_with('<')
        || name
            .split('<')
            .next()
            .is_some_and(|head| head.contains("::"));
    match file.and_then(module_of) {
        Some(module) if !qualified => format!("{module}::{name}"),
        _ => name.to_owned(),
    }
}

fn module_of(file: &Path) -> Option<String> {
    let parts = file
        .iter()
        .map(|part| part.to_str())
        .collect::<Option<Vec<_>>>()?;
    let (krate, rest) = if let Some(at) = parts.iter().rposition(|part| *part == "crates") {
        let krate = *parts.get(at + 1)?;
        match parts.get(at + 2..)? {
            ["benches", ..] => return Some("tier3_application_queries".to_owned()),
            ["src", rest @ ..] => (krate.to_owned(), rest),
            _ => return None,
        }
    } else if let Some(at) = parts.iter().position(|part| *part == "library") {
        (parts.get(at + 1)?.to_string(), parts.get(at + 3..)?)
    } else {
        let at = parts
            .iter()
            .position(|part| *part == "registry" || *part == "git")?;
        let package = parts.get(at + 3)?;
        let src = parts.get(at + 4..)?;
        let krate = package
            .rsplit_once('-')
            .map_or(*package, |(name, _version)| name);
        (
            krate.to_owned(),
            src.strip_prefix(&["src"][..]).unwrap_or(src),
        )
    };
    let mut module = vec![krate.replace('-', "_")];
    for part in rest {
        let part = part.strip_suffix(".rs").unwrap_or(part);
        if !matches!(part, "lib" | "mod" | "main") {
            module.push(part.to_owned());
        }
    }
    Some(module.join("::"))
}
