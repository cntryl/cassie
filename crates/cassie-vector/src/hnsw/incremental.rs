//! Localized HNSW maintenance over a persisted graph.
//!
//! [`GraphMaintainer`] applies document-level changes to a graph whose nodes
//! live behind a point-read loader. It reads only the nodes an insertion search
//! or a deletion repair visits, keeps every modified node in memory, and hands
//! back exactly the nodes whose records changed. Nothing proportional to the
//! unrelated graph is read or rewritten.
//!
//! The graph keeps one invariant that makes deletion local: links are
//! symmetric. Insertion links the new node both ways and, when a neighbor
//! overflows `m`, the neighbor drops a link that it can spare *and* that node
//! drops the link back. Deletion therefore finds every in-link in the deleted
//! node's own lists, unlinks them, and reconnects the orphaned neighbors to one
//! another. When the entry point is deleted, a surviving neighbor becomes the
//! replacement only if it owns the highest surviving layer.
//!
//! Any stored state that contradicts the graph (a missing neighbor, a neighbor
//! too short for a layer, an entry point that cannot be re-elected) surfaces as
//! [`MaintainError::Inconsistent`], so the caller repairs by a full rebuild
//! instead of failing the user's write.

use std::collections::{BTreeMap, BTreeSet};

use super::{
    deterministic_level, graph_distance, neighbors, pop_nearest, GraphDistanceQuery,
    OrderedCandidateSet, SearchCandidate, MAX_DETERMINISTIC_LAYER,
};
use crate::source_fingerprint::{fold_record_fingerprint, normalized_vector_record_fingerprint};
use crate::types::{DistanceMetric, HnswGraphNode, HnswIndexOptions, NormalizedVectorRecord};

/// Why localized maintenance stopped.
#[derive(Debug)]
pub enum MaintainError<E> {
    /// Reading a node failed; the write itself cannot proceed.
    Store(E),
    /// The persisted graph contradicts itself; repair it by a full rebuild.
    Inconsistent(&'static str),
}

/// Persisted graph header a maintenance run starts from.
pub struct MaintainerSeed {
    pub entry_point: Option<String>,
    pub max_layer: usize,
    pub row_count: usize,
    pub source_fingerprint: u64,
    pub metric: DistanceMetric,
    pub options: HnswIndexOptions,
}

/// Result of a maintenance run: the records to write and the new header.
#[derive(Debug)]
pub struct MaintainedGraph {
    pub puts: Vec<HnswGraphNode>,
    pub deletes: Vec<String>,
    pub entry_point: Option<String>,
    pub max_layer: usize,
    pub row_count: usize,
    pub source_fingerprint: u64,
    pub nodes_read: usize,
    pub layer_counts: Option<HnswLayerCounts>,
}

/// Counts of nodes at each exact HNSW height, including the base layer.
pub type HnswLayerCounts = [usize; MAX_DETERMINISTIC_LAYER + 1];

/// Counts the heights of the nodes produced by a full graph build.
/// Returns `None` if a node does not have a supported height.
#[must_use]
pub fn count_node_heights(nodes: &[HnswGraphNode]) -> Option<HnswLayerCounts> {
    let mut counts = HnswLayerCounts::default();
    for node in nodes {
        let height = node.layers.len().checked_sub(1)?;
        *counts.get_mut(height)? += 1;
    }
    Some(counts)
}

fn highest_occupied_layer(counts: &HnswLayerCounts) -> Option<usize> {
    counts.iter().rposition(|&count| count > 0)
}

pub struct GraphMaintainer<L, E> {
    load: L,
    cache: BTreeMap<String, Option<HnswGraphNode>>,
    dirty: BTreeSet<String>,
    nodes_read: usize,
    entry_point: Option<String>,
    max_layer: usize,
    row_count: usize,
    layer_counts: Option<HnswLayerCounts>,
    source_fingerprint: u64,
    metric: DistanceMetric,
    m: usize,
    ef_construction: usize,
    error: std::marker::PhantomData<fn() -> E>,
}

pub type MaintainResult<T, E> = Result<T, MaintainError<E>>;

fn inconsistent<T, E>(reason: &'static str) -> MaintainResult<T, E> {
    Err(MaintainError::Inconsistent(reason))
}

impl<L, E> GraphMaintainer<L, E>
where
    L: FnMut(&str) -> Result<Option<HnswGraphNode>, MaintainError<E>>,
{
    pub fn new(seed: MaintainerSeed, load: L) -> Self {
        Self {
            load,
            cache: BTreeMap::new(),
            dirty: BTreeSet::new(),
            nodes_read: 0,
            entry_point: seed.entry_point,
            max_layer: seed.max_layer,
            row_count: seed.row_count,
            layer_counts: (seed.row_count == 0).then(HnswLayerCounts::default),
            source_fingerprint: seed.source_fingerprint,
            metric: seed.metric,
            m: seed.options.m.max(1),
            ef_construction: seed.options.ef_construction.max(1),
            error: std::marker::PhantomData,
        }
    }

    /// Supplies counts from the source summary for this exact graph generation.
    /// Counts inconsistent with the header cannot establish a lower maximum.
    #[must_use]
    pub fn with_layer_counts(mut self, counts: Option<HnswLayerCounts>) -> Self {
        let expected_maximum = (self.row_count != 0).then_some(self.max_layer);
        if let Some(verified) = counts.filter(|counts| {
            counts.iter().copied().try_fold(0, usize::checked_add) == Some(self.row_count)
                && highest_occupied_layer(counts) == expected_maximum
        }) {
            self.layer_counts = Some(verified);
        }
        self
    }

    /// The stored vector of `id`, when it is a node.
    ///
    /// # Errors
    /// Returns the node loader error if reading the stored node fails.
    pub fn stored_vector(&mut self, id: &str) -> MaintainResult<Option<(Vec<f32>, f64)>, E> {
        Ok(self
            .node(id)?
            .map(|node| (node.vector.clone(), node.magnitude)))
    }

    /// Number of records that changed since the last [`Self::take_changes`].
    #[must_use]
    pub fn changed_nodes(&self) -> usize {
        self.dirty.len()
    }

    /// Number of records that the run keeps in memory.
    #[must_use]
    pub fn cached_nodes(&self) -> usize {
        self.cache.len()
    }

    /// Ends the run and returns what must be written.
    pub fn finish(mut self) -> MaintainedGraph {
        self.take_changes()
    }

    /// Returns what must be written so far. The run continues from there.
    pub fn take_changes(&mut self) -> MaintainedGraph {
        let mut puts = Vec::new();
        let mut deletes = Vec::new();
        for id in std::mem::take(&mut self.dirty) {
            match self.cache.get(&id) {
                Some(Some(node)) => puts.push(node.clone()),
                _ => deletes.push(id),
            }
        }
        MaintainedGraph {
            puts,
            deletes,
            entry_point: self.entry_point.clone(),
            max_layer: self.max_layer,
            row_count: self.row_count,
            source_fingerprint: self.source_fingerprint,
            nodes_read: std::mem::take(&mut self.nodes_read),
            layer_counts: self.layer_counts,
        }
    }

    fn node(&mut self, id: &str) -> MaintainResult<Option<&HnswGraphNode>, E> {
        if !self.cache.contains_key(id) {
            let loaded = (self.load)(id)?;
            self.nodes_read = self.nodes_read.saturating_add(1);
            self.cache.insert(id.to_string(), loaded);
        }
        Ok(self.cache.get(id).and_then(Option::as_ref))
    }

    fn require(&mut self, id: &str) -> MaintainResult<&HnswGraphNode, E> {
        match self.node(id)? {
            Some(node) => Ok(node),
            None => inconsistent("unknown-neighbor-id"),
        }
    }

    fn node_mut(&mut self, id: &str) -> MaintainResult<&mut HnswGraphNode, E> {
        self.require(id)?;
        self.dirty.insert(id.to_string());
        match self.cache.get_mut(id).and_then(Option::as_mut) {
            Some(node) => Ok(node),
            None => inconsistent("unknown-neighbor-id"),
        }
    }

    fn query_of(&mut self, id: &str) -> MaintainResult<GraphDistanceQuery, E> {
        let node = self.require(id)?;
        Ok(GraphDistanceQuery::from_parts(
            node.vector.clone(),
            node.magnitude,
        ))
    }

    fn distance_to(&mut self, query: &GraphDistanceQuery, id: &str) -> MaintainResult<f64, E> {
        let metric = self.metric;
        let node = self.require(id)?;
        Ok(graph_distance(metric, query, node))
    }

    fn links(&mut self, id: &str, layer: usize) -> MaintainResult<Vec<String>, E> {
        match self.require(id)?.layers.get(layer) {
            Some(links) => Ok(links.clone()),
            None => inconsistent("invalid-neighbor-layer"),
        }
    }

    fn remove_link(&mut self, from: &str, to: &str, layer: usize) -> MaintainResult<(), E> {
        if !self.links(from, layer)?.iter().any(|link| link == to) {
            return Ok(());
        }
        self.node_mut(from)?.layers[layer].retain(|link| link != to);
        Ok(())
    }

    fn push_link(&mut self, from: &str, to: &str, layer: usize) -> MaintainResult<(), E> {
        if self.links(from, layer)?.iter().any(|link| link == to) {
            return Ok(());
        }
        self.node_mut(from)?.layers[layer].push(to.to_string());
        Ok(())
    }

    /// Gives up links of `target` until `m` are left. The other end drops its link back, so links
    /// stay symmetric.
    fn prune(&mut self, target: &str, added: &str, layer: usize) -> MaintainResult<(), E> {
        loop {
            let links = self.links(target, layer)?;
            if links.len() <= self.m {
                return Ok(());
            }
            let query = self.query_of(target)?;
            let ranked = self.ranked(&query, links.clone())?;
            let (dropped, connected) = neighbors::redundant(&ranked, self.distances(), |other| {
                let theirs = self.loaded(other)?.layers.get(layer);
                Ok(theirs.is_some_and(|theirs| theirs.iter().any(|link| links.contains(link))))
            })?;
            let (_, dropped) = &ranked[dropped];
            let dropped = if connected || self.hand_over(dropped, target, layer)? {
                dropped.as_str()
            } else {
                added
            };
            self.remove_link(target, dropped, layer)?;
            self.remove_link(dropped, target, layer)?;
        }
    }

    /// Links `dropped` to the neighbor of `target` that is nearest to it and has room.
    fn hand_over(&mut self, dropped: &str, target: &str, layer: usize) -> MaintainResult<bool, E> {
        let query = self.query_of(dropped)?;
        let others = self.links(target, layer)?;
        let linked = self.links(dropped, layer)?;
        for (_, other) in self.ranked(&query, others)? {
            if other != dropped
                && !linked.contains(&other)
                && self.links(&other, layer)?.len() < self.m
            {
                self.push_link(dropped, &other, layer)?;
                self.push_link(&other, dropped, layer)?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Loads `ids` and puts them in ascending order of distance.
    fn ranked(
        &mut self,
        query: &GraphDistanceQuery,
        ids: Vec<String>,
    ) -> MaintainResult<Vec<(f64, String)>, E> {
        let mut ranked = Vec::with_capacity(ids.len());
        for id in ids {
            ranked.push((self.distance_to(query, &id)?, id));
        }
        ranked.sort_by(|left, right| {
            left.0
                .total_cmp(&right.0)
                .then_with(|| left.1.cmp(&right.1))
        });
        Ok(ranked)
    }

    fn loaded(&self, id: &str) -> MaintainResult<&HnswGraphNode, E> {
        match self.cache.get(id).and_then(Option::as_ref) {
            Some(node) => Ok(node),
            None => inconsistent("unknown-neighbor-id"),
        }
    }

    /// Distances between nodes that are loaded already.
    fn distances(&self) -> impl FnMut(&String, &String) -> MaintainResult<f64, E> + '_ {
        let mut queries = BTreeMap::<String, GraphDistanceQuery>::new();
        move |from, to| {
            if !queries.contains_key(from) {
                let node = self.loaded(from)?;
                queries.insert(
                    from.clone(),
                    GraphDistanceQuery::from_parts(node.vector.clone(), node.magnitude),
                );
            }
            Ok(graph_distance(
                self.metric,
                &queries[from],
                self.loaded(to)?,
            ))
        }
    }

    fn greedy_layer_search(
        &mut self,
        query: &GraphDistanceQuery,
        entry: &str,
        layer: usize,
    ) -> MaintainResult<String, E> {
        let mut current = entry.to_string();
        let mut current_distance = self.distance_to(query, &current)?;
        loop {
            let Some(neighbors) = self.require(&current)?.layers.get(layer).cloned() else {
                return Ok(current);
            };
            let mut best: Option<(f64, String)> = None;
            for neighbor in neighbors {
                let distance = self.distance_to(query, &neighbor)?;
                let better = best.as_ref().is_none_or(|(best_distance, best_id)| {
                    distance
                        .total_cmp(best_distance)
                        .then_with(|| neighbor.cmp(best_id))
                        .is_lt()
                });
                if better {
                    best = Some((distance, neighbor));
                }
            }
            let Some((best_distance, best_id)) = best else {
                return Ok(current);
            };
            if best_distance >= current_distance {
                return Ok(current);
            }
            current = best_id;
            current_distance = best_distance;
        }
    }

    fn search_layer(
        &mut self,
        query: &GraphDistanceQuery,
        entry: &str,
        layer: usize,
        ef: usize,
    ) -> MaintainResult<Vec<SearchCandidate>, E> {
        let entry_candidate = SearchCandidate {
            id: entry.to_string(),
            distance: self.distance_to(query, entry)?,
        };
        let mut visited = BTreeSet::from([entry.to_string()]);
        let mut candidates = OrderedCandidateSet::unbounded();
        candidates.insert(entry_candidate.clone());
        let mut nearest = OrderedCandidateSet::bounded(ef);
        nearest.insert(entry_candidate);
        while let Some(candidate) = pop_nearest(&mut candidates) {
            let worst_distance = nearest.worst_distance();
            if nearest.len() >= ef && candidate.distance > worst_distance {
                break;
            }
            let Some(neighbors) = self.require(&candidate.id)?.layers.get(layer).cloned() else {
                continue;
            };
            for neighbor in neighbors {
                if !visited.insert(neighbor.clone()) {
                    continue;
                }
                let distance = self.distance_to(query, &neighbor)?;
                if nearest.len() < ef || distance < worst_distance {
                    let next = SearchCandidate {
                        id: neighbor,
                        distance,
                    };
                    candidates.insert(next.clone());
                    nearest.insert(next);
                }
            }
        }
        Ok(nearest.into_vec())
    }

    /// Inserts `record` as a new node linked both ways to its nearest
    /// neighbors on every layer it owns.
    ///
    /// # Errors
    /// Returns a loader error or reports inconsistent graph links or node metadata.
    pub fn insert(&mut self, record: &NormalizedVectorRecord) -> MaintainResult<(), E> {
        if self.node(&record.id)?.is_some() {
            return inconsistent("duplicate-node-id");
        }
        let level = deterministic_level(&record.id);
        let query = GraphDistanceQuery::from_record(record);
        let mut layers = vec![Vec::new(); level.saturating_add(1)];
        if let Some(entry) = self.entry_point.clone() {
            if self.require(&entry)?.layers.len().checked_sub(1) != Some(self.max_layer) {
                return inconsistent("entry-point-layer");
            }
            let mut current = entry;
            for layer in (level.saturating_add(1)..=self.max_layer).rev() {
                current = self.greedy_layer_search(&query, &current, layer)?;
            }
            for layer in (0..=level.min(self.max_layer)).rev() {
                let candidates =
                    self.search_layer(&query, &current, layer, self.ef_construction)?;
                if let Some(nearest) = candidates.first() {
                    current.clone_from(&nearest.id);
                }
                let ranked = candidates
                    .into_iter()
                    .map(|candidate| (candidate.distance, candidate.id))
                    .collect();
                layers[layer] = neighbors::select(ranked, self.m, self.distances())?;
            }
        }
        self.cache.insert(
            record.id.clone(),
            Some(HnswGraphNode {
                id: record.id.clone(),
                vector: record.values.clone(),
                magnitude: record.magnitude,
                layers: vec![Vec::new(); layers.len()],
            }),
        );
        self.dirty.insert(record.id.clone());
        for (layer, neighbors) in layers.into_iter().enumerate() {
            self.connect(&record.id, layer, &neighbors)?;
        }
        if self.entry_point.is_none() || level > self.max_layer {
            self.max_layer = level;
            self.entry_point = Some(record.id.clone());
        }
        self.row_count = self.row_count.saturating_add(1);
        if let Some(counts) = &mut self.layer_counts {
            counts[level] = counts[level].saturating_add(1);
        }
        self.fold(&record.id, &record.values, record.magnitude);
        Ok(())
    }

    /// Publish only reciprocal links. If the new node is isolated, replace
    /// an edge of the nearest existing node with a path through the new one.
    fn connect(&mut self, id: &str, layer: usize, neighbors: &[String]) -> MaintainResult<(), E> {
        for neighbor in neighbors {
            let links = self.links(id, layer)?;
            if links.len() >= self.m {
                break;
            }
            if links.contains(neighbor) {
                continue;
            }
            self.push_link(id, neighbor, layer)?;
            self.push_link(neighbor, id, layer)?;
            self.prune(neighbor, id, layer)?;
        }
        if self.m >= 2 && self.links(id, layer)?.is_empty() {
            if let Some(anchor) = neighbors.first() {
                let Some(other) = self.links(anchor, layer)?.into_iter().next() else {
                    return inconsistent("missing-anchor-link");
                };
                if !self.links(&other, layer)?.contains(anchor) {
                    return inconsistent("asymmetric-anchor-link");
                }
                self.remove_link(anchor, &other, layer)?;
                self.remove_link(&other, anchor, layer)?;
                self.push_link(anchor, id, layer)?;
                self.push_link(&other, id, layer)?;
                self.push_link(id, anchor, layer)?;
                self.push_link(id, &other, layer)?;
            }
        }
        Ok(())
    }

    /// Deletes `id`, reconnecting its neighbors to one another. Returns whether
    /// the node existed.
    ///
    /// # Errors
    /// Returns a loader error or reports an inconsistent graph during deletion.
    pub fn remove(&mut self, id: &str) -> MaintainResult<bool, E> {
        let Some(removed) = self.node(id)?.cloned() else {
            return Ok(false);
        };
        if self.row_count == 0 {
            return inconsistent("row-count");
        }
        for (layer, links) in removed.layers.iter().enumerate() {
            let mut ring = links.clone();
            ring.sort();
            for neighbor in &ring {
                self.remove_link(neighbor, id, layer)?;
            }
            self.reconnect(&ring, layer)?;
        }
        if let Some(counts) = &mut self.layer_counts {
            let height = removed
                .layers
                .len()
                .checked_sub(1)
                .ok_or(MaintainError::Inconsistent("invalid-node-height"))?;
            let count = counts
                .get_mut(height)
                .ok_or(MaintainError::Inconsistent("invalid-node-height"))?;
            *count = count
                .checked_sub(1)
                .ok_or(MaintainError::Inconsistent("layer-population"))?;
        }
        if self.entry_point.as_deref() == Some(id) {
            self.reelect_entry_point(&removed)?;
        }
        self.cache.insert(id.to_string(), None);
        self.dirty.insert(id.to_string());
        self.row_count -= 1;
        self.fold(id, &removed.vector, removed.magnitude);
        Ok(true)
    }

    /// Links each orphaned neighbor to its nearest former co-neighbors that
    /// still have room, so a deleted node does not split its neighborhood.
    fn reconnect(&mut self, ring: &[String], layer: usize) -> MaintainResult<(), E> {
        self.join_parts(ring, layer)?;
        for member in ring {
            let query = self.query_of(member)?;
            let linked = self.links(member, layer)?;
            let others = ring
                .iter()
                .filter(|other| *other != member && !linked.contains(other))
                .cloned()
                .collect();
            for (_, other) in self.ranked(&query, others)? {
                if self.links(member, layer)?.len() >= self.m {
                    break;
                }
                if self.links(&other, layer)?.len() >= self.m {
                    continue;
                }
                self.push_link(member, &other, layer)?;
                self.push_link(&other, member, layer)?;
            }
        }
        Ok(())
    }

    /// Links the parts of `ring` that may have been connected only through the deleted node.
    /// Members that are linked to each other or to the same node are in one part.
    fn join_parts(&mut self, ring: &[String], layer: usize) -> MaintainResult<(), E> {
        let mut parts = Vec::<(Vec<&String>, BTreeSet<String>)>::new();
        for member in ring {
            let mut part = (vec![member], BTreeSet::from([member.clone()]));
            part.1.extend(self.links(member, layer)?);
            parts.retain_mut(|other| {
                let separate = part.1.is_disjoint(&other.1);
                if !separate {
                    part.0.append(&mut other.0);
                    part.1.append(&mut other.1);
                }
                separate
            });
            parts.push(part);
        }
        while let Some((part, _)) = parts.pop() {
            let mut nearest: Option<(f64, &String, &String)> = None;
            for member in part {
                let query = self.query_of(member)?;
                for other in parts.iter().flat_map(|(members, _)| members) {
                    let distance = self.distance_to(&query, other)?;
                    if nearest.is_none_or(|(least, ..)| distance.total_cmp(&least).is_lt()) {
                        nearest = Some((distance, member, other));
                    }
                }
            }
            if let Some((_, member, other)) = nearest {
                self.push_link(member, other, layer)?;
                self.push_link(other, member, layer)?;
                self.prune(member, other, layer)?;
                self.prune(other, member, layer)?;
            }
        }
        Ok(())
    }

    /// Elects a neighbor that owns the actual highest layer remaining.
    fn reelect_entry_point(&mut self, removed: &HnswGraphNode) -> MaintainResult<(), E> {
        if self.row_count == 1 {
            self.entry_point = None;
            self.max_layer = 0;
            return Ok(());
        }
        if removed.layers.len().checked_sub(1) != Some(self.max_layer) {
            return inconsistent("entry-point-layer");
        }
        // A legacy graph can retain its old maximum by finding a surviving
        // neighbor of that height. Lowering requires proof that taller nodes
        // are absent because pruning can disconnect an upper layer.
        let target_layer = match &self.layer_counts {
            Some(counts) => highest_occupied_layer(counts)
                .ok_or(MaintainError::Inconsistent("layer-population"))?,
            None => self.max_layer,
        };
        let query = GraphDistanceQuery::from_parts(removed.vector.clone(), removed.magnitude);
        for links in removed.layers.iter().rev() {
            let mut best: Option<(f64, String)> = None;
            for neighbor in links {
                let neighbor_layer = self
                    .require(neighbor)?
                    .layers
                    .len()
                    .checked_sub(1)
                    .ok_or(MaintainError::Inconsistent("invalid-node-height"))?;
                if neighbor_layer > target_layer {
                    return inconsistent("layer-population");
                }
                if neighbor_layer != target_layer {
                    continue;
                }
                let distance = self.distance_to(&query, neighbor)?;
                if best.as_ref().is_none_or(|(best_distance, best_id)| {
                    distance
                        .total_cmp(best_distance)
                        .then_with(|| neighbor.cmp(best_id))
                        .is_lt()
                }) {
                    best = Some((distance, neighbor.clone()));
                }
            }
            if let Some((_, id)) = best {
                self.entry_point = Some(id);
                self.max_layer = target_layer;
                return Ok(());
            }
        }
        inconsistent("entry-point-reelection")
    }

    fn fold(&mut self, id: &str, values: &[f32], magnitude: f64) {
        self.source_fingerprint = fold_record_fingerprint(
            self.source_fingerprint,
            normalized_vector_record_fingerprint(id, self.metric, magnitude, values),
        );
    }
}
