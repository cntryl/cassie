use std::collections::BTreeMap;
use std::hint::black_box;
use std::mem::size_of;
use std::time::Instant;

use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_core::request::{
    Interruption, InterruptionError, MemoryBudgetError, RequestCancellation, RequestMemory,
    RequestMemoryReservation,
};
use cassie_vector::hnsw::{self, ControlledHnswSearchRequest, HnswSearchError, HnswSearchResult};
use cassie_vector::normalized_vector_source_fingerprint;
use cassie_vector::types::{
    DistanceMetric, HnswGraphNode, HnswGraphState, HnswIndexOptions, NormalizedVectorRecord,
};

use super::{case, measure_observed, record, scalar, Observation};

pub(super) const DIMENSIONS: usize = 3;
const LIMIT: usize = 8;
const STRIDE: usize = 16;
const BUDGET: usize = 8 * 1024 * 1024;

pub(super) fn node_id(index: usize) -> String {
    format!("vector-{index:04}")
}

pub(super) fn records(rows: usize) -> Vec<NormalizedVectorRecord> {
    (0..rows)
        .map(|index| {
            record(
                node_id(index),
                vec![1.0, 0.0, 0.0],
                f64::from(scalar(index + 1)),
                DistanceMetric::L2,
            )
        })
        .collect()
}

pub(super) fn neighborhood_graph(input: &[NormalizedVectorRecord]) -> HnswGraphState {
    let nodes = input
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let mut layers = vec![neighbors(index, input.len(), 1)];
            if index % STRIDE == 0 {
                layers.push(neighbors(index, input.len(), STRIDE));
            }
            HnswGraphNode {
                id: item.id.clone(),
                vector: item.values.clone(),
                magnitude: item.magnitude,
                layers,
            }
        })
        .collect();
    HnswGraphState {
        version: hnsw::HNSW_GRAPH_VERSION,
        source_fingerprint: normalized_vector_source_fingerprint(input),
        row_count: input.len(),
        dimensions: DIMENSIONS,
        metric: DistanceMetric::L2,
        entry_point: Some(node_id(0)),
        max_layer: 1,
        nodes,
    }
}

fn neighbors(index: usize, rows: usize, stride: usize) -> Vec<String> {
    index
        .checked_sub(stride)
        .into_iter()
        .chain((index + stride < rows).then_some(index + stride))
        .map(node_id)
        .collect()
}

pub(super) fn options() -> HnswIndexOptions {
    HnswIndexOptions {
        m: 8,
        ef_construction: 24,
        ef_search: 24,
        ..HnswIndexOptions::default()
    }
}

fn should_build_every_declared_source_node(
    records: &[NormalizedVectorRecord],
    options: &HnswIndexOptions,
) {
    // Arrange
    let input = records.to_vec();

    // Act
    let graph = hnsw::build_graph(input, options, DIMENSIONS, DistanceMetric::L2);

    // Assert
    assert_eq!(graph.row_count, records.len());
    assert_eq!(graph.nodes.len(), records.len());
    for (node, source) in graph.nodes.iter().zip(records) {
        assert_eq!(node.id, source.id);
        assert_eq!(node.vector, source.values);
        assert_eq!(node.magnitude.to_bits(), source.magnitude.to_bits());
    }
    assert_eq!(hnsw::graph_validity_violation(&graph, options.m), None);
    assert_eq!(
        hnsw::graph_fallback_reason(Some(&graph), DistanceMetric::L2, DIMENSIONS, records),
        None
    );
    assert_eq!(
        hnsw::graph_fallback_reason(None, DistanceMetric::L2, DIMENSIONS, records),
        Some("missing-graph")
    );
}

pub(super) fn measure(runner: &mut CassieStressRunner) {
    measure_build(runner);
    for (mode, rows) in [
        (SearchMode::Graph, 128),
        (SearchMode::Loaded, 128),
        (SearchMode::Loaded, 512),
        (SearchMode::Budget, 128),
        (SearchMode::Canceled, 128),
    ] {
        let (workload, suffix, unit) = mode.declaration();
        let case = case(workload, &format!("{rows}-{suffix}"), rows, unit)
            .parameter("dimensions", DIMENSIONS.to_string())
            .parameter("limit", LIMIT.to_string())
            .parameter("ef_search", options().ef_search.to_string());
        if !runner.is_enabled(&case) {
            continue;
        }
        let started = Instant::now();
        let input = records(rows);
        let graph = neighborhood_graph(&input);
        let options = options();
        let query = [scalar(rows / 2) + 0.25, 0.0, 0.0];
        let fixture = SearchFixture::new(&graph, &options, query);
        fixture.should_preserve_search_contract(mode);
        measure_observed(runner, case, started, 32, || fixture.observe(mode));
    }
}

fn measure_build(runner: &mut CassieStressRunner) {
    for rows in [32, 128] {
        let case = case(
            "vector_hnsw_build",
            &format!("{rows}-build"),
            rows,
            OperationUnit::Batch,
        )
        .parameter("dimensions", DIMENSIONS.to_string())
        .parameter("max_neighbors", options().m.to_string())
        .parameter("ef_construction", options().ef_construction.to_string());
        if !runner.is_enabled(&case) {
            continue;
        }
        let started = Instant::now();
        let input = records(rows);
        let options = options();
        should_build_every_declared_source_node(&input, &options);
        measure_observed(runner, case, started, 4, || {
            let graph = hnsw::build_graph(
                black_box(&input).clone(),
                &options,
                DIMENSIONS,
                DistanceMetric::L2,
            );
            let result = Observation::from_counts(1, graph.nodes.len());
            black_box(graph);
            result
        });
    }
}

#[derive(Clone, Copy)]
enum SearchMode {
    Graph,
    Loaded,
    Budget,
    Canceled,
}

impl SearchMode {
    fn declaration(self) -> (&'static str, &'static str, OperationUnit) {
        match self {
            Self::Graph => ("vector_hnsw_search", "graph", OperationUnit::Query),
            Self::Loaded => ("vector_hnsw_controlled", "loaded", OperationUnit::Query),
            Self::Budget => (
                "vector_hnsw_controlled_refusal",
                "budget",
                OperationUnit::Request,
            ),
            Self::Canceled => (
                "vector_hnsw_controlled_refusal",
                "canceled",
                OperationUnit::Request,
            ),
        }
    }
}

struct SearchFixture<'a> {
    graph: &'a HnswGraphState,
    nodes: BTreeMap<&'a str, &'a HnswGraphNode>,
    options: &'a HnswIndexOptions,
    entry_point: &'a str,
    query: [f32; DIMENSIONS],
}

type ControlledResult = Result<
    Option<(HnswSearchResult, RequestMemoryReservation)>,
    HnswSearchError<MemoryBudgetError>,
>;

struct LoadedSearch {
    result: ControlledResult,
    memory: RequestMemory,
    reads: usize,
}

impl<'a> SearchFixture<'a> {
    fn new(
        graph: &'a HnswGraphState,
        options: &'a HnswIndexOptions,
        query: [f32; DIMENSIONS],
    ) -> Self {
        assert_eq!(hnsw::graph_validity_violation(graph, options.m), None);
        Self {
            graph,
            nodes: graph
                .nodes
                .iter()
                .map(|node| (node.id.as_str(), node))
                .collect(),
            options,
            entry_point: graph.entry_point.as_deref().expect("known graph entry"),
            query,
        }
    }

    fn should_preserve_search_contract(&self, mode: SearchMode) {
        // Arrange
        let mut expected = self
            .graph
            .nodes
            .iter()
            .map(|node| {
                let distance = (node.magnitude - f64::from(self.query[0])).abs();
                (node.id.as_str(), distance)
            })
            .collect::<Vec<_>>();
        expected.sort_by(|left, right| left.1.total_cmp(&right.1).then(left.0.cmp(right.0)));
        expected.truncate(LIMIT);

        // Act
        if matches!(mode, SearchMode::Graph) {
            let result = self.search_graph();
            // Assert
            self.assert_exact_neighbors(&result, &expected);
            return;
        }
        let loaded = self.search_loaded(mode);
        let live_bytes = loaded.memory.current_bytes();
        let peak_bytes = loaded.memory.peak_bytes();

        // Assert
        match mode {
            SearchMode::Graph => unreachable!("direct search handled above"),
            SearchMode::Loaded => {
                assert!(loaded.reads >= self.options.ef_search && loaded.reads <= self.nodes.len());
                let (result, lease) = loaded.result.expect("loaded search").expect("finite query");
                self.assert_exact_neighbors(&result, &expected);
                assert_eq!(live_bytes, lease.bytes());
                assert!(live_bytes > 0 && peak_bytes > live_bytes);
                drop(result);
                assert_eq!(loaded.memory.current_bytes(), live_bytes);
                drop(lease);
            }
            SearchMode::Budget => {
                assert_eq!(loaded.reads, 1);
                assert_eq!(live_bytes, 0);
                assert_eq!(peak_bytes, self.refusal_budget());
                assert!(matches!(loaded.result, Err(HnswSearchError::Memory(_))));
            }
            SearchMode::Canceled => {
                assert_eq!(loaded.reads, 1);
                assert_eq!(live_bytes, 0);
                assert!(peak_bytes > 0);
                assert!(matches!(
                    loaded.result,
                    Err(HnswSearchError::Interruption(InterruptionError::Canceled))
                ));
            }
        }
        assert_eq!(loaded.memory.current_bytes(), 0);
    }

    fn assert_exact_neighbors(&self, result: &HnswSearchResult, expected: &[(&str, f64)]) {
        assert_eq!(result.candidate_count, self.options.ef_search);
        assert!(result
            .candidates
            .iter()
            .map(|node| (node.id.as_str(), node.distance.to_bits()))
            .eq(expected
                .iter()
                .map(|&(id, distance)| (id, distance.to_bits()))));
    }

    fn observe(&self, mode: SearchMode) -> Observation {
        if matches!(mode, SearchMode::Graph) {
            return observe_search(self.search_graph());
        }
        let loaded = self.search_loaded(mode);
        let observed = match mode {
            SearchMode::Graph => unreachable!("direct search handled above"),
            SearchMode::Loaded => {
                let (result, lease) = loaded.result.expect("loaded search").expect("finite query");
                let observed = observe_search(result);
                drop(lease);
                observed
            }
            SearchMode::Budget => {
                assert!(matches!(
                    black_box(loaded.result),
                    Err(HnswSearchError::Memory(_))
                ));
                Observation::from_counts(1, 0)
            }
            SearchMode::Canceled => {
                assert!(matches!(
                    black_box(loaded.result),
                    Err(HnswSearchError::Interruption(InterruptionError::Canceled))
                ));
                Observation::from_counts(1, 0)
            }
        };
        observed.with_peak(loaded.memory.peak_bytes())
    }

    fn search_graph(&self) -> HnswSearchResult {
        hnsw::search_graph(black_box(self.graph), &self.query, self.options, LIMIT)
            .expect("direct graph search")
    }

    fn search_loaded(&self, mode: SearchMode) -> LoadedSearch {
        let budget = if matches!(mode, SearchMode::Budget) {
            self.refusal_budget()
        } else {
            BUDGET
        };
        let memory = RequestMemory::new(budget);
        let cancellation = RequestCancellation::new();
        let controls = Interruption::new(None, &cancellation);
        let request = ControlledHnswSearchRequest {
            metric: DistanceMetric::L2,
            entry_point: self.entry_point,
            max_layer: self.graph.max_layer,
            query: &self.query,
            options: self.options,
            limit: LIMIT,
        };
        let mut reads = 0;
        let result =
            hnsw::search_graph_with_controlled_node_loader(&request, controls, &memory, |id| {
                reads += 1;
                let Some(&node) = self.nodes.get(id) else {
                    return Ok(None);
                };
                let lease = memory.reserve(node_bytes(node))?;
                if matches!(mode, SearchMode::Canceled) {
                    cancellation.cancel();
                }
                Ok(Some((node.clone(), lease)))
            });
        LoadedSearch {
            result,
            memory,
            reads,
        }
    }

    fn refusal_budget(&self) -> usize {
        2 * DIMENSIONS * size_of::<f32>()
            + self.entry_point.len()
            + node_bytes(self.nodes[self.entry_point])
    }
}

fn observe_search(result: HnswSearchResult) -> Observation {
    let observation = Observation::from_counts(1, result.candidates.len())
        .with_candidates(result.candidate_count);
    black_box(result);
    observation
}

fn node_bytes(node: &HnswGraphNode) -> usize {
    size_of::<HnswGraphNode>()
        + node.id.len()
        + node.vector.len() * size_of::<f32>()
        + node.layers.len() * size_of::<Vec<String>>()
        + node
            .layers
            .iter()
            .flatten()
            .map(|id| size_of::<String>() + id.len())
            .sum::<usize>()
}
