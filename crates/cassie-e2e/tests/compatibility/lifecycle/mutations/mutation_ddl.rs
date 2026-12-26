use super::*;

#[path = "../conflicts/conditional_upsert.rs"]
mod conditional_upsert_contract;
#[path = "../conflicts/conflict_opclass_inference.rs"]
mod conflict_opclass_inference;
#[path = "partial_index_predicate_inference.rs"]
mod partial_index_predicate_inference;

#[path = "../conflicts/mutation_ddl/parameters.rs"]
mod mutation_ddl_parameters;

#[path = "../conflicts/mutation_ddl/semantics.rs"]
mod mutation_ddl_semantics;

#[path = "../ctes/mutation_ddl/semantics.rs"]
mod ctes_mutation_ddl_semantics;

#[path = "../delete_using/mutation_ddl/semantics.rs"]
mod delete_using_mutation_ddl_semantics;

#[path = "../indexes/mutation_ddl/semantics.rs"]
mod indexes_mutation_ddl_semantics;

#[path = "../materialized_views/mutation_ddl/semantics.rs"]
mod materialized_views_mutation_ddl_semantics;

#[path = "../merge/mutation_ddl/errors.rs"]
mod mutation_ddl_errors;

#[path = "../merge/mutation_ddl/semantics.rs"]
mod merge_mutation_ddl_semantics;

#[path = "mutation_ddl/nulls.rs"]
mod mutation_ddl_nulls;

#[path = "mutation_ddl/restart.rs"]
mod mutation_ddl_restart;

#[path = "../sequences/mutation_ddl/semantics.rs"]
mod sequences_mutation_ddl_semantics;

#[path = "../truncate/mutation_ddl/nulls.rs"]
mod truncate_mutation_ddl_nulls;

#[path = "../truncate/mutation_ddl/semantics.rs"]
mod truncate_mutation_ddl_semantics;

#[path = "../update_from/mutation_ddl/semantics.rs"]
mod update_from_mutation_ddl_semantics;
