// Consolidated integration suite: search.
// Shared fixtures live in tests/support; former test targets remain named modules.

#[path = "support/executor.rs"]
mod support_executor;
use cassie_test_support::support_sql;
use cassie_test_support::support_temp_dirs;

// Formerly tests/fulltext_index_completeness.rs.
#[path = "search/retrieval/fulltext_index_completeness.rs"]
mod fulltext_index_completeness;

// Formerly tests/fulltext_persisted_retrieval.rs.
#[path = "search/index_lifecycle/fulltext_persisted_retrieval.rs"]
mod fulltext_persisted_retrieval;

// Formerly tests/fulltext_persisted_sql.rs.
#[path = "search/index_lifecycle/fulltext_drop.rs"]
mod fulltext_drop;
#[path = "search/index_lifecycle/fulltext_persisted_sql.rs"]
mod fulltext_persisted_sql;
// Formerly tests/fulltext_publication_recovery.rs.
#[path = "search/index_lifecycle/fulltext_publication_recovery.rs"]
mod fulltext_publication_recovery;

// Formerly tests/fulltext_retrieval_corruption.rs.
#[path = "search/retrieval/fulltext_retrieval_corruption.rs"]
mod fulltext_retrieval_corruption;

// Formerly tests/integration_sql_fulltext_query.rs.
#[path = "search/retrieval/fulltext_query.rs"]
mod integration_sql_fulltext_query;

#[path = "search/retrieval/fulltext_aggregates.rs"]
mod fulltext_aggregates;
#[path = "search/retrieval/fulltext_analyzer_publication.rs"]
mod fulltext_analyzer_publication;
#[path = "search/retrieval/fulltext_boost_match.rs"]
mod fulltext_boost_match;
#[path = "search/retrieval/fulltext_joined_settings.rs"]
mod fulltext_joined_settings;
#[path = "search/retrieval/fulltext_query_paths.rs"]
mod fulltext_query_paths;
#[path = "search/retrieval/fulltext_query_support.rs"]
mod fulltext_query_support;
#[path = "search/retrieval/fulltext_query_syntax.rs"]
mod fulltext_query_syntax;
#[path = "search/retrieval/fulltext_quoted_names.rs"]
mod fulltext_quoted_names;
#[path = "search/retrieval/fulltext_score_bounds.rs"]
mod fulltext_score_bounds;
#[path = "search/retrieval/fulltext_stemming.rs"]
mod fulltext_stemming;
#[path = "search/retrieval/fulltext_stop_word_defaults.rs"]
mod fulltext_stop_word_defaults;
#[path = "search/retrieval/fulltext_synonyms.rs"]
mod fulltext_synonyms;
#[path = "search/retrieval/fulltext_write_settings.rs"]
mod fulltext_write_settings;

// Formerly tests/search_vector.rs.
#[path = "search/retrieval/vector.rs"]
mod search_vector;

// A declared `id` column is an ordinary field; only `_id` names the internal
// row identity in the scored top-k fast path.
#[path = "search/retrieval/scored_declared_id.rs"]
mod scored_declared_id;

// Search and vector functions name their field as a column reference, which
// is case-insensitive like any other.
#[path = "search/retrieval/scored_field_case.rs"]
mod scored_field_case;

#[path = "support/read_equivalence.rs"]
mod support_read_equivalence;

// The rows of a search have the types of the columns, on every plan.
#[path = "support/typed_search.rs"]
mod support_typed_search;
#[path = "search/retrieval/typed_conditions.rs"]
mod typed_conditions;

// Incremental full-text index maintenance: equivalence, write cost, interruption.
#[path = "search/index_lifecycle/fulltext_block_maintenance.rs"]
mod fulltext_block_maintenance;
#[path = "search/index_lifecycle/fulltext_incremental_maintenance.rs"]
mod fulltext_incremental_maintenance;
#[path = "search/index_lifecycle/fulltext_large_rebuild.rs"]
mod fulltext_large_rebuild;
#[path = "search/index_lifecycle/fulltext_publication_interruption.rs"]
mod fulltext_publication_interruption;
#[path = "search/index_lifecycle/fulltext_write_amplification.rs"]
mod fulltext_write_amplification;
#[path = "support/fulltext_maintenance.rs"]
mod support_fulltext_maintenance;

#[path = "search/retrieval/scored_read_equivalence.rs"]
mod scored_read_equivalence;

// Analyzer and corpus-statistics consistency for scored fulltext reads.
#[path = "search/retrieval/fulltext_analyzer_consistency.rs"]
mod fulltext_analyzer_consistency;

// Corpus-wide BM25 oracle and two-tenant pgwire fixture shared with the hybrid suite.
#[path = "support/ranked_search.rs"]
mod support_ranked_search;

// Tenant-filtered ranked lexical search and hand-checkable BM25 ranking.
#[path = "search/retrieval/tenant_ranked_search.rs"]
mod tenant_ranked_search;

// Judged-relevance workload (#1368): types, nDCG@10 / MRR@10 and graded evaluation.
#[path = "support/search_relevance.rs"]
mod support_search_relevance;

// Cranfield evaluation (#1368): manifest, parsers and independent BM25 reference; network-free.
#[path = "support/cranfield.rs"]
mod support_cranfield;
#[path = "support/cranfield_reference.rs"]
mod support_cranfield_reference;

#[path = "search/retrieval/cranfield_workload.rs"]
mod cranfield_workload;

#[path = "search/retrieval/search_relevance_metrics.rs"]
mod search_relevance_metrics;

#[path = "search/retrieval/search_relevance.rs"]
mod search_relevance;

// Projected columns and snippets agree between the indexed and exact ranked filtered paths.
#[path = "search/retrieval/ranked_filtered_projection.rs"]
mod ranked_filtered_projection;
