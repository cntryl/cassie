use super::*;

#[path = "table_forms/create_table_as.rs"]
mod create_table_as_contracts;
#[path = "materialized_view_create_no_data.rs"]
mod materialized_view_create_no_data;
#[path = "explicit_table_clone.rs"]
mod postgresql18_explicit_table_clone_contracts;
#[path = "lifecycle.rs"]
mod postgresql18_lifecycle_gaps;

#[path = "table_forms/metadata.rs"]
mod table_forms_metadata;

#[path = "table_forms/parameters.rs"]
mod table_forms_parameters;

#[path = "table_forms/resources.rs"]
mod table_forms_resources;

#[path = "table_forms/like_options.rs"]
mod like_options;
#[path = "table_forms/like_primary_key.rs"]
mod like_primary_key;
#[path = "table_forms/materialized_view_catalog_identity.rs"]
mod materialized_view_catalog_identity;
#[path = "table_forms/transactions.rs"]
mod transactions;

#[path = "table_forms/semantics.rs"]
mod table_forms_semantics;
