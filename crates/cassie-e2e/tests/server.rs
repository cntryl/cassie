// server: one suite per subsystem; shared fixtures stay in support/.

use cassie_test_support::support_pgwire;
use cassie_test_support::support_sql;
use cassie_test_support::support_temp_dirs;

#[path = "support/adaptive_evidence.rs"]
mod support_adaptive_evidence;
#[path = "support/authentication_redaction.rs"]
mod support_authentication_redaction;
#[path = "support/metrics.rs"]
mod support_metrics;
#[path = "support/retrieval.rs"]
mod support_retrieval;
#[path = "support/retrieval_provider.rs"]
mod support_retrieval_provider;
#[path = "support/teardown_evidence.rs"]
mod support_teardown_evidence;
#[path = "support/tls.rs"]
mod support_tls;
#[path = "support/tls_rotation.rs"]
mod support_tls_rotation;

#[path = "rest/authentication/redaction.rs"]
mod authentication_redaction;
#[path = "server/issues/documentation_claims.rs"]
mod issues_documentation_claims;
#[path = "server/issues/rest.rs"]
mod issues_rest;
#[path = "metrics/adaptive/semantics/mod.rs"]
mod metrics_adaptive;
#[path = "metrics/capacity/semantics.rs"]
mod metrics_capacity;
#[path = "metrics/feedback/semantics/mod.rs"]
mod metrics_feedback;
#[path = "metrics/joins/semantics.rs"]
mod metrics_joins;
#[path = "metrics/plan/plan_pgwire.rs"]
mod metrics_plan_pgwire;
#[path = "metrics/read_paths/semantics.rs"]
mod metrics_read_paths;
#[path = "metrics/runtime/semantics.rs"]
mod metrics_runtime;
#[path = "metrics/runtime/runtime_projections.rs"]
mod metrics_runtime_projections;
#[path = "metrics/search/semantics.rs"]
mod metrics_search;
#[path = "rest/authentication/network_listener_authentication.rs"]
mod network_listener_authentication;
#[path = "rest/queries/semantics/mod.rs"]
mod rest;
#[path = "rest/databases/admin_databases.rs"]
mod rest_admin_databases;
#[path = "rest/queries/admin_query/mod.rs"]
mod rest_admin_query;
#[path = "rest/queries/admin_query_method_errors.rs"]
mod rest_admin_query_method_errors;
#[path = "rest/static_ui/admin_ui_static.rs"]
mod rest_admin_ui_static;
#[path = "rest/embeddings/semantics/mod.rs"]
mod rest_embeddings;
#[path = "rest/json/semantics.rs"]
mod rest_json_contract;
#[path = "rest/metrics/semantics.rs"]
mod rest_metrics;
#[path = "rest/sessions/semantics.rs"]
mod rest_sessions;
#[path = "rest/tls/rotation.rs"]
mod rest_tls_rotation;
#[path = "rest/transactions/errors.rs"]
mod transaction_errors;
#[path = "rest/queries/vector_memory_controls.rs"]
mod vector_memory_controls;
