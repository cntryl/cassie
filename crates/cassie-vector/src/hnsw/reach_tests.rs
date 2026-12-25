//! Rows that a search can reach. Embeddings form clusters, and a cluster with more rows than a
//! node has links must not become an island.

use std::collections::{BTreeMap, BTreeSet};

use super::{build_graph, graph_validity_violation, search_graph};
use super::{GraphMaintainer, MaintainError, MaintainerSeed};
use crate::types::{
    DistanceMetric, HnswGraphNode, HnswGraphState, HnswIndexOptions, NormalizedVectorRecord,
};

const DIMENSIONS: usize = 24;
const CLUSTERS: u64 = 12;
const ROWS: usize = 480;
const METRICS: [DistanceMetric; 3] = [
    DistanceMetric::L2,
    DistanceMetric::Cosine,
    DistanceMetric::Dot,
];
const OPTIONS: HnswIndexOptions = HnswIndexOptions {
    version: 1,
    m: 8,
    ef_construction: 32,
    ef_search: 40,
};

struct Stream(u64);

impl Stream {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mixed = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed ^ (mixed >> 27)
    }

    /// A value between -1 and 1.
    fn value(&mut self) -> f32 {
        f32::from(u16::try_from(self.next() >> 48).unwrap_or(0)) / 32_768.0 - 1.0
    }
}

/// Points close around far apart centers, in no order.
fn clustered(rows: usize, seed: u64) -> Vec<Vec<f32>> {
    let mut centers = Stream(11);
    let centers = (0..CLUSTERS)
        .map(|_| (0..DIMENSIONS).map(|_| centers.value()).collect())
        .collect::<Vec<Vec<f32>>>();
    let mut stream = Stream(seed);
    (0..rows)
        .map(|_| {
            let center = usize::try_from(stream.next() % CLUSTERS).unwrap_or(0);
            centers[center]
                .iter()
                .map(|value| value + 0.1 * stream.value())
                .collect()
        })
        .collect()
}

fn record(id: usize, values: &[f32], metric: DistanceMetric) -> NormalizedVectorRecord {
    let normalized = crate::normalize(values).expect("vector");
    NormalizedVectorRecord {
        built_generation: 0,
        collection: "docs".to_string(),
        field: "embedding".to_string(),
        id: format!("doc-{id:04}"),
        dimensions: DIMENSIONS,
        metric,
        normalization_version: NormalizedVectorRecord::CURRENT_NORMALIZATION_VERSION,
        payload_available: true,
        magnitude: normalized.magnitude,
        values: normalized.values,
    }
}

fn records(metric: DistanceMetric) -> Vec<NormalizedVectorRecord> {
    clustered(ROWS, 22)
        .iter()
        .enumerate()
        .map(|(id, values)| record(id, values, metric))
        .collect()
}

/// Nodes that cannot be reached from the entry point on the layer that holds all of them.
fn unreachable(graph: &HnswGraphState) -> usize {
    let nodes = graph
        .nodes
        .iter()
        .map(|node| (node.id.as_str(), node))
        .collect::<BTreeMap<_, _>>();
    let mut reached = BTreeSet::new();
    let mut open = graph
        .entry_point
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    while let Some(id) = open.pop() {
        if reached.insert(id) {
            open.extend(nodes[id].layers[0].iter().map(String::as_str));
        }
    }
    graph.nodes.len() - reached.len()
}

/// A graph that only single writes have touched.
struct Maintained {
    nodes: BTreeMap<String, HnswGraphNode>,
    graph: HnswGraphState,
    options: HnswIndexOptions,
}

impl Maintained {
    fn new(metric: DistanceMetric) -> Self {
        Self {
            nodes: BTreeMap::new(),
            graph: build_graph(Vec::new(), &OPTIONS, DIMENSIONS, metric),
            options: OPTIONS,
        }
    }

    fn write(&mut self, removed: Option<&str>, inserted: Option<&NormalizedVectorRecord>) {
        let nodes = &self.nodes;
        let seed = MaintainerSeed {
            entry_point: self.graph.entry_point.clone(),
            max_layer: self.graph.max_layer,
            row_count: self.graph.row_count,
            source_fingerprint: self.graph.source_fingerprint,
            metric: self.graph.metric,
            options: self.options.clone(),
        };
        let mut writer = GraphMaintainer::new(seed, |id: &str| {
            Ok::<_, MaintainError<()>>(nodes.get(id).cloned())
        })
        .with_layer_counts(super::count_node_heights(&self.graph.nodes));
        if let Some(id) = removed {
            assert!(writer.remove(id).expect("remove"));
        }
        if let Some(record) = inserted {
            writer.insert(record).expect("insert");
        }
        let maintained = writer.finish();
        for id in &maintained.deletes {
            self.nodes.remove(id);
        }
        for node in maintained.puts {
            self.nodes.insert(node.id.clone(), node);
        }
        self.graph.entry_point = maintained.entry_point;
        self.graph.max_layer = maintained.max_layer;
        self.graph.row_count = maintained.row_count;
        self.graph.source_fingerprint = maintained.source_fingerprint;
        self.graph.nodes = self.nodes.values().cloned().collect();
    }
}

#[test]
fn should_keep_all_duplicate_vectors_reachable_when_their_neighbors_are_full() {
    // Arrange
    let metric = DistanceMetric::L2;
    let records = (0..32)
        .map(|id| record(id, &[1.0; DIMENSIONS], metric))
        .collect::<Vec<_>>();

    // Act
    for m in [2, 8] {
        let mut maintained = Maintained::new(metric);
        maintained.options.m = m;
        let built = build_graph(records.clone(), &maintained.options, DIMENSIONS, metric);
        for record in &records {
            maintained.write(None, Some(record));
        }
        maintained.write(Some(&records[5].id), None);

        // Assert
        for graph in [&built, &maintained.graph] {
            assert_eq!(graph_validity_violation(graph, m), None);
            assert_eq!(unreachable(graph), 0, "m = {m}");
        }
    }
}

#[test]
fn should_reach_every_row_of_a_clustered_set_after_a_build() {
    for metric in METRICS {
        // Arrange
        let records = records(metric);

        // Act
        let graph = build_graph(records, &OPTIONS, DIMENSIONS, metric);

        // Assert
        assert_eq!(graph_validity_violation(&graph, OPTIONS.m), None);
        assert_eq!(unreachable(&graph), 0, "{metric:?}");
    }
}

#[test]
fn should_reach_every_row_of_a_clustered_set_through_single_writes() {
    for metric in METRICS {
        // Arrange
        let mut maintained = Maintained::new(metric);
        let moved = clustered(ROWS, 33);

        // Act
        let mut lost = Vec::new();
        for record in records(metric) {
            maintained.write(None, Some(&record));
        }
        lost.push(unreachable(&maintained.graph));
        for id in (0..ROWS).step_by(3) {
            maintained.write(Some(&format!("doc-{id:04}")), None);
        }
        lost.push(unreachable(&maintained.graph));
        for id in (1..ROWS).step_by(3) {
            let update = record(id, &moved[id], metric);
            maintained.write(Some(&update.id), Some(&update));
        }
        lost.push(unreachable(&maintained.graph));

        // Assert
        assert_eq!(graph_validity_violation(&maintained.graph, OPTIONS.m), None);
        assert_eq!(maintained.graph.row_count, ROWS - ROWS / 3);
        assert_eq!(
            lost,
            [0, 0, 0],
            "{metric:?} after inserts, deletes, updates"
        );
    }
}

/// With three links per node, a delete can withdraw the last path to a neighbor.
#[test]
fn should_reach_every_row_after_deletes_from_a_graph_with_few_links() {
    // Arrange
    let metric = DistanceMetric::L2;
    let rows = 120;
    let mut lost = Vec::new();

    // Act
    for seed in 0..60 {
        let mut maintained = Maintained::new(metric);
        maintained.options.m = 3;
        for (id, values) in clustered(rows, seed).iter().enumerate() {
            maintained.write(None, Some(&record(id, values, metric)));
        }
        for id in (0..rows).step_by(3) {
            maintained.write(Some(&format!("doc-{id:04}")), None);
        }
        let missing = unreachable(&maintained.graph);
        if missing > 0 {
            lost.push((seed, missing));
        }
    }

    // Assert
    assert!(lost.is_empty(), "seeds and the rows they lose: {lost:?}");
}

#[test]
fn should_find_the_nearest_rows_of_each_cluster() {
    // Arrange
    let metric = DistanceMetric::L2;
    let rows = clustered(ROWS, 22);
    let graph = build_graph(records(metric), &OPTIONS, DIMENSIONS, metric);
    let wide = HnswIndexOptions {
        ef_search: 160,
        ..OPTIONS
    };

    // Act
    let mut found = 0;
    let queries = clustered(40, 44);
    for query in &queries {
        let mut exact = rows
            .iter()
            .enumerate()
            .map(|(id, row)| (crate::l2_distance(query, row), format!("doc-{id:04}")))
            .collect::<Vec<_>>();
        exact.sort_by(|left, right| left.0.total_cmp(&right.0));
        let nearest = search_graph(&graph, query, &wide, 10).expect("search");
        found += nearest
            .candidates
            .iter()
            .filter(|candidate| exact[..10].iter().any(|(_, id)| *id == candidate.id))
            .count();
    }

    // Assert
    assert!(found >= 396, "{found} of 400 nearest rows");
}
