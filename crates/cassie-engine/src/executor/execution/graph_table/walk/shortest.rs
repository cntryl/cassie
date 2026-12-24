//! Level-by-level search for `ANY SHORTEST` and `SHORTEST k` (#2062).
//!
//! Paths are visited by hop count and, within one hop count, in the documented path order.
//! What can follow a path then depends only on its *place*: the pattern step, the hops
//! taken in that step up to its lower bound, and the last vertex. Of all paths at one place
//! the first `k` are extended. A later one is longer or sorts later, and every ending it
//! could have is also an ending of the `k` before it, so no selector would keep it.
//!
//! [`limit`] names the patterns for which this holds. All others keep the full search.

use std::collections::HashMap;

use super::super::cache::reserve_map;
use super::super::plan::Plan;
use super::{Hop, QueryError, Walk};
use crate::sql::ast::{GraphEdgeDirection, GraphPathMode, GraphSelectorKind};
use cassie_runtime::controls::test_pause::scoring::QueryScoringTestBoundary;
use cassie_runtime::controls::QueryMemoryReservation;
use cassie_runtime::memory::owned::grow_vec;
use std::mem::size_of;

/// The number of paths to extend at each place, when the plan's selector allows the search
/// to leave out the others.
///
/// A path's past must not matter: no element may depend on an earlier one, except on the
/// start, which is fixed. At most one step may vary in length, so that a place reached with
/// fewer hops leaves at least as many for the rest.
///
/// A restrictive mode does look at the past. With a single step of at least zero or one
/// hops, though, a shortest walk never repeats a vertex, except to end where it started, and
/// so is a path of the mode as well. The exceptions are `ACYCLIC` paths back to the start,
/// which do not exist, and an undirected `TRAIL` back to the start, which may have to be
/// longer than a walk that takes one edge both ways.
pub(super) fn limit(plan: &Plan<'_>) -> Option<usize> {
    let selector = plan.table.effective_selector();
    let limit = match selector.kind {
        GraphSelectorKind::All => return None,
        GraphSelectorKind::AnyShortest => 1,
        GraphSelectorKind::Shortest(count) => count as usize,
    };
    let depends_on_the_past = plan.deferred
        || plan.steps.iter().any(|step| step.repeat_of.is_some())
        || plan
            .positions
            .iter()
            .any(|position| position.repeat_of.is_some_and(|earlier| earlier > 0));
    if plan.steps.is_empty() || plan.may_duplicate || depends_on_the_past {
        return None;
    }
    let holds = match (selector.mode, plan.steps.as_slice()) {
        (GraphPathMode::Walk, _) => true,
        (mode, [step]) => {
            let returns_on_one_edge = mode == GraphPathMode::Trail
                && step.direction == GraphEdgeDirection::Undirected
                && step.min == 1;
            limit == 1 && step.min <= 1 && !returns_on_one_edge
        }
        _ => false,
    };
    holds.then_some(limit)
}

/// A path that is extended, as its last hop and the node it continues.
#[derive(Clone, Copy)]
struct Node {
    /// The node before the last hop, and that hop's edge and direction.
    taken: Option<(usize, usize, u8)>,
    vertex: usize,
    step: usize,
    /// Hops taken in `step`.
    hops: usize,
    /// Nodes of one path at several steps share its number.
    path: usize,
}

/// One hop from the current path.
struct Arrival {
    from: usize,
    hop: Hop,
}

struct Levels {
    limit: usize,
    /// Every extended path, in the order in which they are extended.
    nodes: Vec<Node>,
    /// How many paths each place has: step, hops up to the lower bound, vertex.
    places: HashMap<(usize, usize, usize), usize>,
    memory: QueryMemoryReservation,
}

impl Walk<'_> {
    /// Emits at least the `limit` shortest paths from the start vertex to each end vertex,
    /// and no path that the pattern does not match.
    pub(super) fn search_by_level(&mut self, limit: usize) -> Result<(), QueryError> {
        let mut levels = Levels {
            limit,
            nodes: Vec::new(),
            places: HashMap::new(),
            memory: self.env.controls.reserve_query_memory(0)?,
        };
        let start = Node {
            taken: None,
            vertex: self.vertices[0],
            step: 0,
            hops: 0,
            path: 0,
        };
        self.arrive(&mut levels, start)?;
        let mut paths = 1;
        let mut next = 0;
        while let Some(path) = levels.nodes.get(next).map(|node| node.path) {
            let mut arrivals = Vec::new();
            let mut memory = self.env.controls.reserve_query_memory(0)?;
            while let Some(node) = levels.nodes.get(next).copied() {
                if node.path != path {
                    break;
                }
                self.env
                    .controls
                    .scored_candidate(QueryScoringTestBoundary::GraphTraversal)?;
                self.env.controls.check_interruption()?;
                let hops = self.hops_of(node.step, node.hops, node.vertex)?;
                let bytes = hops.capacity() * size_of::<Hop>();
                grow_vec(&mut arrivals, hops.len(), &mut memory)?;
                for hop in hops {
                    if self.mode_allows_after(&levels.nodes, next, &hop) {
                        arrivals.push(Arrival { from: next, hop });
                    }
                }
                self.release(bytes);
                next += 1;
            }
            // The paths of one level stay in path order when each is extended in the order
            // of its next edge and direction.
            arrivals.sort_unstable_by(|left, right| {
                self.store
                    .edge_order(left.hop.edge, right.hop.edge)
                    .then(left.hop.direction.cmp(&right.hop.direction))
            });
            let mut last = None;
            for Arrival { from, hop } in arrivals {
                if last != Some((hop.edge, hop.direction)) {
                    last = Some((hop.edge, hop.direction));
                    paths += 1;
                }
                let Node { step, hops, .. } = levels.nodes[from];
                let node = Node {
                    taken: Some((from, hop.edge, hop.direction)),
                    vertex: hop.to,
                    step,
                    hops: hops + 1,
                    path: paths,
                };
                self.arrive(&mut levels, node)?;
            }
        }
        Ok(())
    }

    /// Keeps `node` and the steps that end at it, unless their places have enough paths.
    fn arrive(&mut self, levels: &mut Levels, mut node: Node) -> Result<(), QueryError> {
        loop {
            let min = self.plan.steps[node.step].min;
            let place = (node.step, node.hops.min(min), node.vertex);
            if !levels.places.contains_key(&place) {
                reserve_map(&mut levels.places, &mut levels.memory)?;
            }
            let known = levels.places.entry(place).or_default();
            if *known == levels.limit {
                return Ok(());
            }
            *known += 1;
            grow_vec(&mut levels.nodes, 1, &mut levels.memory)?;
            levels.nodes.push(node);
            let end = node.step + 1;
            if node.hops < min
                || !self.vertex_ok(end, node.vertex)?
                || !self.repeats_vertex(end, node.vertex)
            {
                return Ok(());
            }
            if end == self.plan.steps.len() {
                return self.emit_node(&levels.nodes, node);
            }
            node = Node {
                step: end,
                hops: 0,
                ..node
            };
        }
    }

    /// Whether the mode allows `hop` after the path of `nodes[from]`.
    fn mode_allows_after(&self, nodes: &[Node], from: usize, hop: &Hop) -> bool {
        if self.mode == GraphPathMode::Walk {
            return true;
        }
        let start = self.vertices[0];
        if self.mode == GraphPathMode::Simple
            && nodes[from].taken.is_some()
            && nodes[from].vertex == start
        {
            return false;
        }
        let mut node = &nodes[from];
        loop {
            let Some((before, edge, _)) = node.taken else {
                return self.mode != GraphPathMode::Acyclic || hop.to != start;
            };
            let repeats = if self.mode == GraphPathMode::Trail {
                edge == hop.edge
            } else {
                node.vertex == hop.to
            };
            if repeats {
                return false;
            }
            node = &nodes[before];
        }
    }

    /// Emits the path of `node`, which ends the pattern.
    fn emit_node(&mut self, nodes: &[Node], node: Node) -> Result<(), QueryError> {
        let start = self.vertices[0];
        self.vertices.clear();
        let mut at = node;
        while let Some((before, edge, direction)) = at.taken {
            grow_vec(&mut self.vertices, 1, self.memory)?;
            grow_vec(&mut self.edges, 1, self.memory)?;
            grow_vec(&mut self.directions, 1, self.memory)?;
            self.vertices.push(at.vertex);
            self.edges.push(edge);
            self.directions.push(direction);
            at = nodes[before];
        }
        grow_vec(&mut self.vertices, 1, self.memory)?;
        self.vertices.push(start);
        self.vertices.reverse();
        self.edges.reverse();
        self.directions.reverse();
        // Only one step varies in length: it has the hops that the others leave.
        let closed = &self.plan.steps[..node.step];
        let fixed = closed.iter().map(|step| step.min).sum::<usize>();
        let spare = self.edges.len() - node.hops - fixed;
        grow_vec(&mut self.step_hops, closed.len(), self.memory)?;
        for step in closed {
            let varies = step.max != Some(step.min);
            self.step_hops
                .push(step.min + if varies { spare } else { 0 });
        }
        self.emit(node.hops)?;
        self.vertices.truncate(1);
        self.edges.clear();
        self.directions.clear();
        self.step_hops.clear();
        Ok(())
    }
}
