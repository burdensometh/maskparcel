use super::Projection;
use crate::parcel::{ Batch, Window };

#[derive(Clone, Copy)]
struct Bounds {
    earliest: i64,
    latest: i64,
}

impl Bounds {
    fn of(batch: &Batch) -> Self {
        Self {
            earliest: batch.header.grid.start(),
            latest: batch.header.grid.last(),
        }
    }

    fn union(self, other: Self) -> Self {
        Self {
            earliest: self.earliest.min(other.earliest),
            latest: self.latest.max(other.latest),
        }
    }

    fn meets(self, window: Window) -> bool {
        window.intersects(self.earliest, self.latest)
    }
}

#[derive(Default)]
pub struct Intervals {
    nodes: Vec<Option<Bounds>>,
    ids: Vec<u32>,
    leaf_start: usize,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PlanningWork {
    pub tree_nodes: usize,
    pub candidate_batches: usize,
    pub matching_grids: usize,
    pub groups_considered: usize,
}

impl Intervals {
    pub fn build<'a>(batches: impl ExactSizeIterator<Item = &'a Batch>) -> Self {
        let leaf_start = batches.len().max(1).next_power_of_two();
        let mut nodes = vec![None; leaf_start * 2];
        let mut ids = Vec::with_capacity(batches.len());
        for (index, batch) in batches.enumerate() {
            nodes[leaf_start + index] = Some(Bounds::of(batch));
            ids.push(batch.header.id);
        }
        for index in (1..leaf_start).rev() {
            nodes[index] = match (nodes[index * 2], nodes[index * 2 + 1]) {
                (Some(left), Some(right)) => Some(left.union(right)),
                (left, right) => left.or(right),
            };
        }
        Self {
            nodes,
            ids,
            leaf_start,
        }
    }

    pub fn visit(&self, window: Window, mut batch: impl FnMut(u32)) -> PlanningWork {
        let mut work = PlanningWork::default();
        if !window.is_empty() && self.leaf_start != 0 {
            self.visit_node(1, window, &mut batch, &mut work);
        }
        work
    }

    fn visit_node(
        &self,
        node: usize,
        window: Window,
        batch: &mut impl FnMut(u32),
        work: &mut PlanningWork
    ) {
        work.tree_nodes += 1;
        if !self.nodes[node].is_some_and(|value| value.meets(window)) {
            return;
        }
        if node >= self.leaf_start {
            let id = self.ids[node - self.leaf_start];
            work.candidate_batches += 1;
            batch(id);
            return;
        }
        self.visit_node(node * 2, window, batch, work);
        self.visit_node(node * 2 + 1, window, batch, work);
    }
}

pub fn has_selection(batch: &Batch, projection: &Projection) -> bool {
    batch.groups.iter().any(|span| projection.width(span.group) != 0)
}
