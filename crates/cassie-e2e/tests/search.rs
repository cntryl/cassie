// search: one suite per subsystem; shared fixtures stay in support/.

use cassie_test_support::support_pgwire;
use cassie_test_support::support_sql;
use cassie_test_support::support_sql_fixture;
use cassie_test_support::support_sql_script;
use cassie_test_support::support_temp_dirs;
use cassie_test_support::support_wire_sessions;

#[path = "support/backfill_provider.rs"]
mod backfill_provider;
#[path = "support/cranfield.rs"]
mod support_cranfield;
#[path = "support/cranfield_reference.rs"]
mod support_cranfield_reference;
#[path = "support/executor.rs"]
mod support_executor;
#[path = "support/fulltext_maintenance.rs"]
mod support_fulltext_maintenance;
#[path = "support/ranked_search.rs"]
mod support_ranked_search;
#[path = "support/read_equivalence.rs"]
mod support_read_equivalence;
#[path = "support/retrieval.rs"]
mod support_retrieval;
#[path = "support/search_relevance.rs"]
mod support_search_relevance;
#[path = "support/typed_search.rs"]
mod support_typed_search;
#[path = "support/vector_filtered.rs"]
mod support_vector_filtered;
#[path = "support/vector_publication.rs"]
mod vector_publication_support;
#[path = "support/vector_qualification.rs"]
mod vector_qualification_support;

#[path = "vector_embeddings/vectors/ann_candidate_exhaustion.rs"]
mod ann_candidate_exhaustion;
#[path = "vector_embeddings/vectors/candidate_max_decline.rs"]
mod candidate_max_decline;
#[path = "search/retrieval/cranfield_workload.rs"]
mod cranfield_workload;
#[path = "vector_embeddings/embeddings/embedding_local.rs"]
mod embedding_local;
#[path = "vector_embeddings/embeddings/embedding_response_limits.rs"]
mod embedding_response_limits;
#[path = "vector_embeddings/embeddings/embedding_self_hosted.rs"]
mod embedding_self_hosted;
#[path = "vector_embeddings/embeddings/embedding_validation.rs"]
mod embedding_validation;
#[path = "vector_embeddings/embeddings/embedding_workloads.rs"]
mod embedding_workloads;
#[path = "vector_embeddings/vectors/exact_vector_cost.rs"]
mod exact_vector_cost;
#[path = "vector_embeddings/filtered/filtered_vector_contract.rs"]
mod filtered_vector_contract;
#[path = "vector_embeddings/filtered/filtered_vector_selectivity.rs"]
mod filtered_vector_selectivity;
#[path = "vector_embeddings/filtered/filtered_vector_snapshots.rs"]
mod filtered_vector_snapshots;
#[path = "search/retrieval/fulltext_aggregates.rs"]
mod fulltext_aggregates;
#[path = "search/retrieval/fulltext_analyzer_consistency.rs"]
mod fulltext_analyzer_consistency;
#[path = "search/retrieval/fulltext_analyzer_publication.rs"]
mod fulltext_analyzer_publication;
#[path = "search/index_lifecycle/fulltext_block_maintenance.rs"]
mod fulltext_block_maintenance;
#[path = "search/retrieval/fulltext_boost_match.rs"]
mod fulltext_boost_match;
#[path = "search/index_lifecycle/fulltext_drop.rs"]
mod fulltext_drop;
#[path = "search/index_lifecycle/fulltext_incremental_maintenance.rs"]
mod fulltext_incremental_maintenance;
#[path = "search/retrieval/fulltext_index_completeness.rs"]
mod fulltext_index_completeness;
#[path = "search/retrieval/fulltext_joined_settings.rs"]
mod fulltext_joined_settings;
#[path = "search/index_lifecycle/fulltext_large_rebuild.rs"]
mod fulltext_large_rebuild;
#[path = "search/index_lifecycle/fulltext_persisted_retrieval.rs"]
mod fulltext_persisted_retrieval;
#[path = "search/index_lifecycle/fulltext_persisted_sql.rs"]
mod fulltext_persisted_sql;
#[path = "search/index_lifecycle/fulltext_publication_interruption.rs"]
mod fulltext_publication_interruption;
#[path = "search/index_lifecycle/fulltext_publication_recovery.rs"]
mod fulltext_publication_recovery;
#[path = "search/retrieval/fulltext_query_paths.rs"]
mod fulltext_query_paths;
#[path = "search/retrieval/fulltext_query_support.rs"]
mod fulltext_query_support;
#[path = "search/retrieval/fulltext_query_syntax.rs"]
mod fulltext_query_syntax;
#[path = "search/retrieval/fulltext_quoted_names.rs"]
mod fulltext_quoted_names;
#[path = "search/retrieval/fulltext_retrieval_corruption.rs"]
mod fulltext_retrieval_corruption;
#[path = "search/retrieval/fulltext_score_bounds.rs"]
mod fulltext_score_bounds;
#[path = "search/retrieval/fulltext_stemming.rs"]
mod fulltext_stemming;
#[path = "search/retrieval/fulltext_stop_word_defaults.rs"]
mod fulltext_stop_word_defaults;
#[path = "search/retrieval/fulltext_synonyms.rs"]
mod fulltext_synonyms;
#[path = "search/index_lifecycle/fulltext_write_amplification.rs"]
mod fulltext_write_amplification;
#[path = "search/retrieval/fulltext_write_settings.rs"]
mod fulltext_write_settings;
#[path = "vector_embeddings/indexes/hnsw/hnsw_indexes/mod.rs"]
mod hnsw_indexes;
#[path = "vector_embeddings/vectors/hnsw_rows_read.rs"]
mod hnsw_rows_read;
#[path = "vector_embeddings/hybrid/hybrid_every_text_match.rs"]
mod hybrid_every_text_match;
#[path = "search/retrieval/fulltext_query.rs"]
mod integration_sql_fulltext_query;
#[path = "vector_embeddings/hybrid/hybrid_query.rs"]
mod integration_sql_hybrid_query;
#[path = "vector_embeddings/vectors/vector_indexes.rs"]
mod integration_sql_vector_indexes;
#[path = "vector_embeddings/vectors/vector_query.rs"]
mod integration_sql_vector_query;
#[path = "search/issues/embedding_batches.rs"]
mod issues_embedding_batches;
#[path = "search/issues/search.rs"]
mod issues_search;
#[path = "search/issues/vector_clusters.rs"]
mod issues_vector_clusters;
#[path = "search/issues/vector_reach.rs"]
mod issues_vector_reach;
#[path = "search/issues/vector_rebuild.rs"]
mod issues_vector_rebuild;
#[path = "search/issues/vectors.rs"]
mod issues_vectors;
#[path = "vector_embeddings/indexes/ivfflat/ivfflat_completeness.rs"]
mod ivfflat_completeness;
#[path = "vector_embeddings/indexes/ivfflat/ivfflat_indexes.rs"]
mod ivfflat_indexes;
#[path = "vector_embeddings/vectors/normalized_vector_generation.rs"]
mod normalized_vector_generation;
#[path = "vector_embeddings/providers/openai_provider.rs"]
mod openai_provider;
#[path = "search/retrieval/ranked_filtered_projection.rs"]
mod ranked_filtered_projection;
#[path = "search/retrieval/scored_declared_id.rs"]
mod scored_declared_id;
#[path = "search/retrieval/scored_field_case.rs"]
mod scored_field_case;
#[path = "search/retrieval/scored_read_equivalence.rs"]
mod scored_read_equivalence;
#[path = "search/retrieval/search_relevance.rs"]
mod search_relevance;
#[path = "search/retrieval/search_relevance_metrics.rs"]
mod search_relevance_metrics;
#[path = "search/retrieval/typed_conditions.rs"]
mod search_typed_conditions;
#[path = "search/retrieval/vector.rs"]
mod search_vector;
#[path = "vector_embeddings/vectors/sql_ann_metric_lifecycle.rs"]
mod sql_ann_metric_lifecycle;
#[path = "vector_embeddings/vectors/sql_ann_metric_recall.rs"]
mod sql_ann_metric_recall;
#[path = "vector_embeddings/vectors/sql_ann_metrics.rs"]
mod sql_ann_metrics;
#[path = "vector_embeddings/hybrid/tenant_hybrid_candidates.rs"]
mod tenant_hybrid_candidates;
#[path = "vector_embeddings/hybrid/tenant_hybrid_ranking.rs"]
mod tenant_hybrid_ranking;
#[path = "search/retrieval/tenant_ranked_search.rs"]
mod tenant_ranked_search;
#[path = "vector_embeddings/vectors/vector_declared_id.rs"]
mod vector_declared_id;
#[path = "vector_embeddings/filtered/typed_conditions.rs"]
mod vector_embeddings_typed_conditions;
#[path = "vector_embeddings/indexes/churn/mod.rs"]
mod vector_index_churn;
#[path = "vector_embeddings/vectors/vector_index_drop.rs"]
mod vector_index_drop;
#[path = "vector_embeddings/vectors/vector_index_metadata.rs"]
mod vector_index_metadata;
#[path = "vector_embeddings/vectors/vector_index_write_stall.rs"]
mod vector_index_write_stall;
#[path = "vector_embeddings/vectors/metric_qualification.rs"]
mod vector_metric_qualification;
#[path = "vector_embeddings/vectors/vector_parameter_finiteness.rs"]
mod vector_parameter_finiteness;
#[path = "vector_embeddings/vectors/vector_query_stability.rs"]
mod vector_query_stability;
#[path = "vector_embeddings/vectors/vector_read_equivalence.rs"]
mod vector_read_equivalence;
#[path = "vector_embeddings/indexes/vector_reload.rs"]
mod vector_reload;
#[path = "vector_embeddings/vectors/vector_source_column_lifecycle.rs"]
mod vector_source_column_lifecycle;
#[path = "vector_embeddings/vectors/vector_state_generation.rs"]
mod vector_state_generation;
#[path = "vector_embeddings/vectors/vector_write_path.rs"]
mod vector_write_path;
