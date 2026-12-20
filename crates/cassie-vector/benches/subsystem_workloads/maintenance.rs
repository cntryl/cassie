use std::collections::BTreeMap;
use std::convert::Infallible;
use std::hint::black_box;
use std::time::Instant;

use cassie_bench_support::stress::{CassieStressRunner, OperationUnit};
use cassie_vector::hnsw::{
    self, GraphMaintainer, HnswLayerCounts, MaintainedGraph, MaintainerSeed,
};
use cassie_vector::source_fingerprint::normalized_vector_record_fingerprint;
use cassie_vector::types::{
    DistanceMetric, HnswGraphNode, HnswGraphState, HnswIndexOptions, NormalizedVectorRecord,
};

use super::graph::{self, DIMENSIONS};
use super::{case, measure_observed, record, Observation};

const ROWS: usize = 128;

#[derive(Clone, Copy)]
enum Change {
    Insert,
    Replace,
    Remove,
}

impl Change {
    fn scale(self) -> &'static str {
        match self {
            Self::Insert => "128-insert",
            Self::Replace => "128-replace",
            Self::Remove => "128-remove",
        }
    }
}

pub(super) fn measure(runner: &mut CassieStressRunner) {
    for change in [Change::Insert, Change::Replace, Change::Remove] {
        let case = case(
            "vector_hnsw_maintain",
            change.scale(),
            ROWS,
            OperationUnit::Operation,
        )
        .parameter("dimensions", DIMENSIONS.to_string());
        if !runner.is_enabled(&case) {
            continue;
        }
        let started = Instant::now();
        let initial = graph::records(ROWS);
        let graph = graph::neighborhood_graph(&initial);
        let fixture = MaintenanceFixture::new(&graph);
        fixture.should_publish_the_expected_graph_after_a_mutation(change, &initial);
        measure_observed(runner, case, started, 16, || {
            let maintained = black_box(&fixture).maintain(change);
            let observation =
                Observation::from_counts(1, maintained.puts.len() + maintained.deletes.len());
            black_box(maintained);
            observation
        });
    }
}

struct MaintenanceFixture<'a> {
    graph: &'a HnswGraphState,
    nodes: BTreeMap<&'a str, &'a HnswGraphNode>,
    layer_counts: HnswLayerCounts,
    options: HnswIndexOptions,
    replaced: NormalizedVectorRecord,
    inserted: NormalizedVectorRecord,
}

impl<'a> MaintenanceFixture<'a> {
    fn new(graph: &'a HnswGraphState) -> Self {
        Self {
            graph,
            nodes: graph
                .nodes
                .iter()
                .map(|node| (node.id.as_str(), node))
                .collect(),
            layer_counts: hnsw::count_node_heights(&graph.nodes).expect("valid layer counts"),
            options: graph::options(),
            replaced: record(
                graph::node_id(65),
                vec![1.0, 0.0, 0.0],
                66.5,
                DistanceMetric::L2,
            ),
            inserted: record(
                "new-node".to_owned(),
                vec![1.0, 0.0, 0.0],
                65.5,
                DistanceMetric::L2,
            ),
        }
    }

    fn should_publish_the_expected_graph_after_a_mutation(
        &self,
        change: Change,
        initial: &[NormalizedVectorRecord],
    ) {
        // Arrange
        let mut expected = initial.to_vec();
        let persisted_token = self.graph.source_fingerprint;
        let expected_token = match change {
            Change::Insert => persisted_token ^ record_token(&self.inserted),
            Change::Replace => {
                persisted_token ^ record_token(&initial[65]) ^ record_token(&self.replaced)
            }
            Change::Remove => persisted_token ^ record_token(&initial[65]),
        };
        assert_ne!(
            expected_token, 0,
            "fixture does not exercise the forbidden zero token"
        );
        match change {
            Change::Insert => expected.push(self.inserted.clone()),
            Change::Replace => expected[65] = self.replaced.clone(),
            Change::Remove => {
                expected.remove(65);
            }
        }

        expected.sort_by(|left, right| left.id.cmp(&right.id));

        // Act
        let maintained = self.maintain(change);
        let mut nodes = self
            .graph
            .nodes
            .iter()
            .map(|node| (node.id.clone(), node.clone()))
            .collect::<BTreeMap<_, _>>();
        for removed in &maintained.deletes {
            assert!(nodes.remove(removed).is_some());
        }
        for updated in &maintained.puts {
            nodes.insert(updated.id.clone(), updated.clone());
        }
        let updated = HnswGraphState {
            version: self.graph.version,
            source_fingerprint: maintained.source_fingerprint,
            row_count: maintained.row_count,
            dimensions: DIMENSIONS,
            metric: DistanceMetric::L2,
            entry_point: maintained.entry_point,
            max_layer: maintained.max_layer,
            nodes: nodes.into_values().collect(),
        };

        // Assert
        assert!(maintained.nodes_read > 0 && maintained.nodes_read <= initial.len() + 1);
        if matches!(change, Change::Remove) {
            assert_eq!(maintained.deletes, [self.replaced.id.as_str()]);
        } else {
            assert_eq!(maintained.deletes, Vec::<String>::new());
        }
        assert_eq!(updated.row_count, expected.len());
        assert_eq!(updated.nodes.len(), expected.len());
        assert_eq!(
            maintained.layer_counts,
            hnsw::count_node_heights(&updated.nodes)
        );
        // Incremental maintenance publishes this folded token alongside its node deltas.
        // It is not the fingerprint of a fresh full build over the final rows.
        assert_eq!(updated.source_fingerprint, expected_token);
        assert_eq!(
            hnsw::graph_validity_violation(&updated, self.options.m),
            None
        );
        for (node, record) in updated.nodes.iter().zip(expected) {
            assert_eq!(node.id, record.id);
            assert_eq!(node.vector, record.values);
            assert_eq!(node.magnitude.to_bits(), record.magnitude.to_bits());
        }
    }

    fn maintain(&self, change: Change) -> MaintainedGraph {
        let seed = MaintainerSeed {
            entry_point: self.graph.entry_point.clone(),
            max_layer: self.graph.max_layer,
            row_count: self.graph.row_count,
            source_fingerprint: self.graph.source_fingerprint,
            metric: self.graph.metric,
            options: self.options.clone(),
        };
        let mut maintainer = GraphMaintainer::new(seed, |id: &str| {
            Ok::<_, hnsw::MaintainError<Infallible>>(self.nodes.get(id).copied().cloned())
        })
        .with_layer_counts(Some(self.layer_counts));
        match change {
            Change::Insert => maintainer
                .insert(&self.inserted)
                .expect("insert fresh node"),
            Change::Replace => {
                assert!(maintainer
                    .remove(&self.replaced.id)
                    .expect("detach old node"));
                maintainer
                    .insert(&self.replaced)
                    .expect("publish replacement node");
            }
            Change::Remove => assert!(maintainer
                .remove(&self.replaced.id)
                .expect("remove existing node")),
        }
        maintainer.finish()
    }
}

fn record_token(record: &NormalizedVectorRecord) -> u64 {
    normalized_vector_record_fingerprint(
        &record.id,
        record.metric,
        record.magnitude,
        &record.values,
    )
}
