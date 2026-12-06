//! Simulation indexes contain integer identities only; engine objects stay owned by C++.
use hashbrown::HashMap;
use std::{
    cmp::Reverse,
    collections::{BTreeSet, BinaryHeap},
};

#[derive(Default)]
pub struct Index(HashMap<usize, i32>);
impl Index {
    pub fn get(&self, key: usize) -> i32 {
        self.0.get(&key).copied().unwrap_or(0)
    }
    pub fn intern(&mut self, key: usize, slot: i32) -> i32 {
        *self.0.entry(key).or_insert(slot)
    }
    pub fn set(&mut self, key: usize, slot: i32) {
        self.0.insert(key, slot);
    }
    pub fn remove_slot(&mut self, slot: i32, last: i32, swap: bool) {
        self.0.retain(|_, value| {
            if *value == slot {
                return false;
            }
            if swap && *value == last {
                *value = slot;
            }
            if !swap && *value > slot {
                *value -= 1;
            }
            true
        });
    }
}

// Archiver has a fixed public layout. Keep its transient write index per archive
// on the game thread, including independently nested archives.
thread_local! {
    static ARCHIVES: std::cell::RefCell<HashMap<usize, Index>> = Default::default();
}
pub fn archive_intern(owner: usize, key: usize, slot: i32) -> i32 {
    ARCHIVES.with_borrow_mut(|all| all.entry(owner).or_default().intern(key, slot))
}
pub fn archive_get(owner: usize, key: usize) -> i32 {
    ARCHIVES.with_borrow(|all| all.get(&owner).map_or(0, |idx| idx.get(key)))
}
pub fn archive_close(owner: usize) {
    ARCHIVES.with_borrow_mut(|all| all.remove(&owner));
}

#[derive(Clone, Copy)]
struct Node {
    key: usize,
    cost: f32,
    sequence: u64,
}
impl Node {
    fn precedes(self, other: Self) -> bool {
        self.cost < other.cost || (self.cost == other.cost && self.sequence > other.sequence)
    }
}

#[derive(Default)]
pub struct Frontier {
    nodes: Vec<Node>,
    positions: HashMap<usize, usize>,
    sequence: u64,
}
impl Frontier {
    fn sift_up(&mut self, start: usize) -> usize {
        let mut i = start;
        let moving = self.nodes[i];
        while i > 0 {
            let parent = (i - 1) / 2;
            let parent_node = self.nodes[parent];
            if !moving.precedes(parent_node) {
                break;
            }
            self.nodes[i] = parent_node;
            *self.positions.get_mut(&parent_node.key).unwrap() = i;
            i = parent;
        }
        if i != start {
            self.nodes[i] = moving;
            *self.positions.get_mut(&moving.key).unwrap() = i;
        }
        i
    }
    fn sift_down(&mut self, start: usize, write_initial: bool) {
        let len = self.nodes.len();
        let mut i = start;
        let moving = self.nodes[i];
        loop {
            let mut child = 2 * i + 1;
            if child >= len {
                break;
            }
            if child + 1 < len && self.nodes[child + 1].precedes(self.nodes[child]) {
                child += 1;
            }
            let child_node = self.nodes[child];
            if !child_node.precedes(moving) {
                break;
            }
            self.nodes[i] = child_node;
            *self.positions.get_mut(&child_node.key).unwrap() = i;
            i = child;
        }
        if i != start || write_initial {
            self.nodes[i] = moving;
            *self.positions.get_mut(&moving.key).unwrap() = i;
        }
    }
    fn repair(&mut self, i: usize) {
        if self.sift_up(i) == i {
            self.sift_down(i, false);
        }
    }
    pub fn put(&mut self, key: usize, cost: f32) {
        self.sequence += 1;
        let node = Node {
            key,
            cost,
            sequence: self.sequence,
        };
        let i = *self.positions.entry(key).or_insert(self.nodes.len());
        if i == self.nodes.len() {
            self.nodes.push(node);
        } else {
            self.nodes[i] = node;
        }
        self.repair(i);
    }
    pub fn remove(&mut self, key: usize) {
        if let Some(i) = self.positions.remove(&key) {
            self.nodes.swap_remove(i);
            if i < self.nodes.len() && self.sift_up(i) == i {
                self.sift_down(i, true);
            }
        }
    }
    pub fn pop(&mut self) -> usize {
        if self.nodes.is_empty() {
            return 0;
        }
        let first = self.nodes.swap_remove(0);
        self.positions.remove(&first.key);
        if !self.nodes.is_empty() {
            self.sift_down(0, true);
        }
        first.key
    }
    pub fn clear(&mut self) {
        self.nodes.clear();
        self.positions.clear();
        self.sequence = 0;
    }
}

#[derive(Default)]
pub struct Emitters(HashMap<usize, Vec<i32>>);
impl Emitters {
    pub fn clear(&mut self) {
        for slots in self.0.values_mut() {
            slots.clear();
        }
    }
    pub fn register(&mut self, model: usize, slot: i32) {
        self.0.entry(model).or_default().push(slot);
    }
    pub fn next(&self, model: usize, after: i32) -> i32 {
        let Some(slots) = self.0.get(&model) else {
            return 0;
        };
        slots
            .get(slots.partition_point(|&slot| slot <= after))
            .copied()
            .unwrap_or(0)
    }
}

type EffectKey = (i32, u64, usize);

#[derive(Default)]
pub struct Effects {
    // Oldest post wins equal deadlines. Each dispatch re-queries after its callback.
    ordered: BTreeSet<EffectKey>,
    queues: HashMap<i32, BinaryHeap<Reverse<EffectKey>>>,
    spare_heaps: Vec<BinaryHeap<Reverse<EffectKey>>>,
    sequence: u64,
}
impl Effects {
    pub fn post(&mut self, entity: i32, time: i32, node: usize) -> usize {
        self.sequence += 1;
        let key = (time, self.sequence, node);
        let next = self.ordered.range(key..).next().map_or(0, |&(_, _, n)| n);
        self.ordered.insert(key);
        let spare = &mut self.spare_heaps;
        self.queues
            .entry(entity)
            .or_insert_with(|| spare.pop().unwrap_or_default())
            .push(Reverse(key));
        next
    }
    pub fn due(&self, entity: i32, time: i32) -> bool {
        self.queues
            .get(&entity)
            .and_then(|q| q.peek())
            .is_some_and(|Reverse((t, _, _))| *t <= time)
    }
    pub fn pop(&mut self, entity: i32, time: i32) -> usize {
        if self.queues.is_empty() {
            return 0;
        }
        let hashbrown::hash_map::Entry::Occupied(mut entry) = self.queues.entry(entity) else {
            return 0;
        };
        let q = entry.get_mut();
        if !q.peek().is_some_and(|Reverse((t, _, _))| *t <= time) {
            return 0;
        }
        let Reverse(key) = q.pop().unwrap();
        self.ordered.remove(&key);
        if q.is_empty() {
            let heap = entry.remove();
            if heap.capacity() > 0 && self.spare_heaps.len() < 64 {
                self.spare_heaps.push(heap);
            }
        }
        key.2
    }
}
pub fn listener_after_tail(time: i32, tail: i32) -> bool {
    time > tail
}

pub fn visible(pvs: &[u8], clusters: &[i32], last: i32) -> bool {
    let bit = |c: i32| {
        c >= 0
            && pvs
                .get(c as usize / 8)
                .is_some_and(|b| b & (1 << (c % 8)) != 0)
    };
    if clusters.iter().copied().any(bit) {
        return true;
    }
    let Some(&start) = clusters.last() else {
        return false;
    };
    if start < 0 || last <= start {
        return false;
    }
    let first = start as usize + 1;
    let end = (last as usize).min(pvs.len().saturating_mul(8).saturating_sub(1));
    if pvs.is_empty() || first > end {
        return false;
    }
    let left = first / 8;
    let right = end / 8;
    let low_mask = u8::MAX << (first % 8);
    let high_mask = u8::MAX >> (7 - end % 8);
    if left == right {
        return pvs[left] & low_mask & high_mask != 0;
    }
    pvs[left] & low_mask != 0
        || pvs[right] & high_mask != 0
        || pvs[left + 1..right].iter().any(|&b| b != 0)
}
/// Deep traces test animated hit locations outside the linked entity bounds.
pub fn can_clamp_world_hit(fraction: f32, startsolid: bool, allsolid: bool, deep: bool) -> bool {
    fraction > 0.0 && fraction < 1.0 && !startsolid && !allsolid && !deep
}

pub fn trace_bounds(
    start: [f32; 3],
    end: [f32; 3],
    mins: [f32; 3],
    maxs: [f32; 3],
    impact: [f32; 3],
    clamp: bool,
) -> ([f32; 3], [f32; 3]) {
    let mut lo = [0.; 3];
    let mut hi = [0.; 3];
    for i in 0..3 {
        lo[i] = start[i].min(end[i]) + mins[i] - 1.;
        hi[i] = start[i].max(end[i]) + maxs[i] + 1.;
    }
    if clamp && impact.iter().all(|v| v.is_finite()) {
        // Exact traces against rotated models use the box in model space.
        // Its circumsphere bounds every orientation. Intersect with the old
        // query so shortening a trace can never introduce new candidates.
        let radius = (0..3)
            .map(|i| ((maxs[i] - mins[i]) * 0.5).powi(2))
            .sum::<f32>()
            .sqrt();
        for i in 0..3 {
            let center = (mins[i] + maxs[i]) * 0.5;
            lo[i] = lo[i].max(start[i].min(impact[i]) + center - radius - 1.);
            hi[i] = hi[i].min(start[i].max(impact[i]) + center + radius + 1.);
        }
    }
    (lo, hi)
}

#[cfg(test)]
mod tests;
