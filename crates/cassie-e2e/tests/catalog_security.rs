// catalog_security: one suite per subsystem; shared fixtures stay in support/.

use cassie_test_support::support_bind_planning;
use cassie_test_support::support_bytea_input_errors;
use cassie_test_support::support_parameter_occurrence_wire;
use cassie_test_support::support_pgwire;
use cassie_test_support::support_sql;
use cassie_test_support::support_sql_fixture;
use cassie_test_support::support_sql_script;
use cassie_test_support::support_temp_dirs;
use cassie_test_support::support_type_metadata_contract;
use cassie_test_support::support_waiting_sessions;

#[path = "support/backend_sessions.rs"]
mod support_backend_sessions;
#[path = "support/catalog.rs"]
mod support_catalog;
#[path = "support/catalog_directory.rs"]
mod support_catalog_directory;
#[path = "support/catalog_policy.rs"]
mod support_catalog_policy;
#[path = "support/catalog_read_model_wire.rs"]
mod support_catalog_read_model_wire;
#[path = "support/data_dir.rs"]
mod support_data_dir;
#[path = "support/executor.rs"]
mod support_executor;
#[path = "support/options_execution.rs"]
mod support_options_execution;
#[path = "support/options_wire.rs"]
mod support_options_wire;
#[path = "support/runtime_information_wire.rs"]
mod support_runtime_information_wire;
#[path = "support/values_casts.rs"]
mod support_values_casts;
#[path = "support/wire_queries.rs"]
mod support_wire_queries;

#[path = "catalog_security/ddl/add_column_backfill_failure.rs"]
mod add_column_backfill_failure;
#[path = "catalog_security/security/auth.rs"]
mod auth;
#[path = "catalog_security/security/bootstrap_credential_rotation.rs"]
mod bootstrap_credential_rotation;
#[path = "catalog_security/security/authorization/call_authorization.rs"]
mod call_authorization;
#[path = "pgwire_extended/catalogs/current_query.rs"]
mod catalog_current_query;
#[path = "pgwire_extended/catalogs/current_query_arity.rs"]
mod catalog_current_query_arity;
#[path = "pgwire_extended/catalogs/current_query_lifecycle.rs"]
mod catalog_current_query_lifecycle;
#[path = "pgwire_extended/catalogs/current_query_parameters.rs"]
mod catalog_current_query_parameters;
#[path = "pgwire_extended/catalogs/current_query_simple.rs"]
mod catalog_current_query_simple;
#[path = "pgwire_extended/catalogs/datum_errors.rs"]
mod catalog_datum_errors;
#[path = "pgwire_extended/catalogs/datum_nested.rs"]
mod catalog_datum_nested;
#[path = "pgwire_extended/catalogs/datum_parameters.rs"]
mod catalog_datum_parameters;
#[path = "pgwire_extended/catalogs/datum_sizes_0.rs"]
mod catalog_datum_sizes_0;
#[path = "pgwire_extended/catalogs/datum_sizes_1.rs"]
mod catalog_datum_sizes_1;
#[path = "pgwire_extended/catalogs/datum_sizes_2.rs"]
mod catalog_datum_sizes_2;
#[path = "pgwire_extended/catalogs/datum_sizes_3.rs"]
mod catalog_datum_sizes_3;
#[path = "catalog_security/catalogs/catalog_empty_registries.rs"]
mod catalog_empty_registries;
#[path = "pgwire_extended/catalogs/empty_registries_a.rs"]
mod catalog_empty_registries_a;
#[path = "pgwire_extended/catalogs/empty_registries_b.rs"]
mod catalog_empty_registries_b;
#[path = "catalog_security/catalogs/catalog_introspection.rs"]
mod catalog_introspection;
#[path = "catalog_security/catalogs/catalog_introspection_foreign_keys.rs"]
mod catalog_introspection_foreign_keys;
#[path = "catalog_security/catalogs/catalog_introspection_pgadmin.rs"]
mod catalog_introspection_pgadmin;
#[path = "catalog_security/catalogs/catalog_missing_object_sqlstates.rs"]
mod catalog_missing_object_sqlstates;
#[path = "pgwire_extended/catalogs/options_0.rs"]
mod catalog_options_0;
#[path = "pgwire_extended/catalogs/options_1.rs"]
mod catalog_options_1;
#[path = "pgwire_extended/catalogs/options_errors.rs"]
mod catalog_options_errors;
#[path = "pgwire_extended/catalogs/options_escaping.rs"]
mod catalog_options_escaping;
#[path = "catalog_security/catalogs/options_execution.rs"]
mod catalog_options_execution;
#[path = "pgwire_extended/catalogs/options_parameters.rs"]
mod catalog_options_parameters;
#[path = "pgwire_extended/catalogs/options_signatures.rs"]
mod catalog_options_signatures;
#[path = "catalog_security/catalogs/catalog_orm_metadata.rs"]
mod catalog_orm_metadata;
#[path = "catalog_security/catalogs/session_information.rs"]
mod catalog_probes;
#[path = "catalog_security/catalogs/catalog_read_models.rs"]
mod catalog_read_models;
#[path = "pgwire_extended/catalogs/runtime_modules.rs"]
mod catalog_runtime_modules;
#[path = "pgwire_extended/catalogs/runtime_parameters.rs"]
mod catalog_runtime_parameters;
#[path = "catalog_security/catalogs/runtime_profile.rs"]
mod catalog_runtime_profile;
#[path = "pgwire_extended/catalogs/runtime_scalars_0.rs"]
mod catalog_runtime_scalars_0;
#[path = "pgwire_extended/catalogs/runtime_scalars_1.rs"]
mod catalog_runtime_scalars_1;
#[path = "pgwire_extended/catalogs/runtime_signatures.rs"]
mod catalog_runtime_signatures;
#[path = "pgwire_extended/catalogs/scalar_0.rs"]
mod catalog_scalar_0;
#[path = "pgwire_extended/catalogs/scalar_1.rs"]
mod catalog_scalar_1;
#[path = "pgwire_extended/catalogs/scalar_2.rs"]
mod catalog_scalar_2;
#[path = "pgwire_extended/catalogs/scalar_3.rs"]
mod catalog_scalar_3;
#[path = "pgwire_extended/catalogs/scalar_4.rs"]
mod catalog_scalar_4;
#[path = "pgwire_extended/catalogs/scalar_errors.rs"]
mod catalog_scalar_errors;
#[path = "catalog_security/catalogs/sizes/scalar_execution.rs"]
mod catalog_scalar_execution;
#[path = "pgwire_extended/catalogs/scalar_parameters.rs"]
mod catalog_scalar_parameters;
#[path = "pgwire_extended/catalogs/scalar_pending.rs"]
mod catalog_scalar_pending;
#[path = "pgwire_extended/catalogs/scalar_precedence.rs"]
mod catalog_scalar_precedence;
#[path = "pgwire_extended/catalogs/scalar_signatures.rs"]
mod catalog_scalar_signatures;
#[path = "pgwire_extended/catalogs/unavailable_virtual_view.rs"]
mod catalog_unavailable_virtual_view;
#[path = "catalog_security/catalogs/backend_statistics.rs"]
mod catalogs_backend_statistics;
#[path = "catalog_security/catalogs/locations.rs"]
mod catalogs_locations;
#[path = "catalog_security/catalogs/runtime_capabilities.rs"]
mod catalogs_runtime_capabilities;
#[path = "catalog_security/catalogs/server_files.rs"]
mod catalogs_server_files;
#[path = "catalog_security/catalogs/server_signaling.rs"]
mod catalogs_server_signaling;
#[path = "catalog_security/catalogs/session_identity.rs"]
mod catalogs_session_identity;
#[path = "catalog_security/catalogs/settings.rs"]
mod catalogs_settings;
#[path = "catalog_security/catalogs/columnar_catalog_identity.rs"]
mod columnar_catalog_identity;
#[path = "catalog_security/databases/database_churn_memory.rs"]
mod database_churn_memory;
#[path = "catalog_security/security/database_connect_grants.rs"]
mod database_connect_grants;
#[path = "catalog_security/security/database_connect_network.rs"]
mod database_connect_network;
#[path = "catalog_security/databases/images/database_images.rs"]
mod database_images;
#[path = "catalog_security/namespaces/database_scope.rs"]
mod database_scope;
#[path = "catalog_security/ddl/deferred_index_cleanup_rename.rs"]
mod deferred_index_cleanup_rename;
#[path = "catalog_security/databases/drop_database_pending_cleanup.rs"]
mod drop_database_pending_cleanup;
#[path = "catalog_security/ddl/drop_recreate_deferred_cleanup.rs"]
mod drop_recreate_deferred_cleanup;
#[path = "catalog_security/namespaces/empty_search_path.rs"]
mod empty_search_path;
#[path = "catalog_security/catalogs/information_schema_restart_scope.rs"]
mod information_schema_restart_scope;
#[path = "catalog_security/catalogs/catalog.rs"]
mod integration_sql_catalog;
#[path = "catalog_security/issues/activity_views.rs"]
mod issues_activity_views;
#[path = "catalog_security/issues/catalogs.rs"]
mod issues_catalogs;
#[path = "catalog_security/issues/client_catalogs.rs"]
mod issues_client_catalogs;
#[path = "catalog_security/issues/postgresql19_catalogs.rs"]
mod issues_postgresql19_catalogs;
#[path = "catalog_security/issues/psql_commands.rs"]
mod issues_psql_commands;
#[path = "catalog_security/issues/roles.rs"]
mod issues_roles;
#[path = "catalog_security/security/object_privilege_grants.rs"]
mod object_privilege_grants;
#[path = "catalog_security/security/operator_view_privileges.rs"]
mod operator_view_privileges;
#[path = "catalog_security/catalogs/columns/catalog_information/metadata.rs"]
mod postgresql18_catalog_information;
#[path = "catalog_security/catalogs/columns/catalog_relation_shapes.rs"]
mod postgresql18_catalog_relation_shapes;
#[path = "catalog_security/catalogs/descriptions/comment_contract.rs"]
mod postgresql18_comment_contract;
#[path = "catalog_security/catalogs/columns/stable_attribute_identity.rs"]
mod postgresql18_stable_attribute_identity;
#[path = "catalog_security/catalogs/columns/type_catalog_fields.rs"]
mod postgresql18_type_catalog_fields;
#[path = "catalog_security/security/prepare_privileges.rs"]
mod prepare_privileges;
#[path = "catalog_security/security/quoted_sequence_columns.rs"]
mod quoted_sequence_columns;
#[path = "catalog_security/namespaces/renamed_schema_objects.rs"]
mod renamed_schema_objects;
#[path = "catalog_security/security/role_authorization.rs"]
mod role_authorization;
#[path = "catalog_security/security/role_database_copy_boundaries.rs"]
mod role_database_copy_boundaries;
#[path = "catalog_security/security/role_statement_boundaries.rs"]
mod role_statement_boundaries;
#[path = "catalog_security/security/routine_body_privileges.rs"]
mod routine_body_privileges;
#[path = "catalog_security/ddl/schema_epoch_safety.rs"]
mod schema_epoch_safety;
#[path = "catalog_security/ddl/schema_operation_recovery.rs"]
mod schema_operation_recovery;
#[path = "catalog_security/ddl/schema_rename_databases.rs"]
mod schema_rename_databases;
#[path = "catalog_security/namespaces/schema_scope_storage.rs"]
mod schema_scope_storage;
#[path = "catalog_security/namespaces/schema_view_rewrite.rs"]
mod schema_view_rewrite;
#[path = "catalog_security/ddl/schema_write_conflicts.rs"]
mod schema_write_conflicts;
#[path = "catalog_security/namespaces/search_path_resolution.rs"]
mod search_path_resolution;
#[path = "catalog_security/security/sequence_state_privileges.rs"]
mod sequence_state_privileges;
#[path = "catalog_security/sessions/session_settings.rs"]
mod session_settings;
#[path = "catalog_security/namespaces/stored_type_names.rs"]
mod stored_type_names;
#[path = "catalog_security/catalogs/types/catalog_discovery/metadata.rs"]
mod type_catalog_discovery;
#[path = "catalog_security/namespaces/udf_database_scope.rs"]
mod udf_database_scope;
#[path = "catalog_security/security/ungranted_read_paths.rs"]
mod ungranted_read_paths;
#[path = "catalog_security/views/semantics.rs"]
mod views;
