//! Renderer-side caches and conservative visibility tests.
use hashbrown::HashMap;

pub mod cull;
pub mod terrain;
pub mod vbo_ring;

#[derive(Default)]
pub struct VisibleProps {
    words: Vec<(u64, u64)>,
    referenced: Vec<bool>,
    fallback: Vec<u32>,
    ids: Vec<u32>,
    view: u64,
}

impl VisibleProps {
    pub fn new(count: usize) -> Self {
        Self {
            words: vec![(0, 0); count.div_ceil(64)],
            referenced: vec![false; count],
            ids: Vec::with_capacity(count),
            ..Self::default()
        }
    }
    pub fn reference(&mut self, id: usize) {
        if let Some(referenced) = self.referenced.get_mut(id) {
            *referenced = true;
        }
    }
    pub fn finish_map(&mut self) {
        self.fallback = self
            .referenced
            .iter()
            .enumerate()
            .filter(|(_, r)| !**r)
            .map(|(i, _)| i as u32)
            .collect();
    }
    pub fn begin_view(&mut self) {
        self.view = self.view.wrapping_add(1);
        if self.view == 0 {
            self.words.fill((0, 0));
            self.view = 1;
        }
        self.ids.clear();
    }
    pub fn mark(&mut self, id: usize) {
        if self.referenced.get(id) != Some(&true) {
            return;
        }
        let (stamp, bits) = &mut self.words[id / 64];
        if *stamp != self.view {
            *stamp = self.view;
            *bits = 0;
        }
        let bit = 1 << (id % 64);
        if *bits & bit == 0 {
            *bits |= bit;
            self.ids.push(id as u32);
        }
    }
    // Called once after leaf traversal. Preserve placement order and the original surface cap priority.
    pub fn finish_view(&mut self) -> &[u32] {
        self.ids.extend_from_slice(&self.fallback);
        self.ids.sort_unstable();
        &self.ids
    }
}

#[derive(Default)]
struct Model {
    owners: HashMap<usize, (i32, usize)>,
    // None means that at least one surface has no conservative attachment bound.
    offset: Option<f32>,
}

#[derive(Default)]
pub struct Models(HashMap<usize, Model>);

impl Models {
    pub fn forget(&mut self, tiki: usize) {
        self.0.remove(&tiki);
    }
    pub fn record(
        &mut self,
        tiki: usize,
        surface: usize,
        mesh: i32,
        header: usize,
        bound: Option<f32>,
    ) {
        let model = self.0.entry(tiki).or_insert_with(|| Model {
            owners: HashMap::new(),
            offset: Some(0.),
        });
        if header != 0 && surface != 0 {
            model.owners.entry(surface).or_insert((mesh, header));
        }
        model.offset = model.offset.zip(bound).map(|(old, new)| old.max(new));
    }
    pub fn owner(&self, tiki: usize, surface: usize) -> Option<(i32, usize)> {
        self.0.get(&tiki)?.owners.get(&surface).copied()
    }
    pub fn bound(&self, tiki: usize) -> Option<f32> {
        self.0.get(&tiki)?.offset
    }
}

#[derive(Default)]
pub struct Poses(HashMap<usize, f32>);
impl Poses {
    pub fn prepared(&self, tiki: usize) -> Option<f32> {
        self.0.get(&tiki).copied()
    }
    pub fn store(&mut self, tiki: usize, radius: f32) {
        self.0.insert(tiki, radius);
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Light {
    pub origin: [f32; 3],
    pub radius: f32,
}

pub fn split(lights: &[Light], mut mask: u32, normal: [f32; 3], dist: f32) -> [u32; 2] {
    let mut children = [0, 0];
    while mask != 0 {
        let i = mask.trailing_zeros();
        let bit = 1 << i;
        mask &= !bit;
        let Some(l) = lights.get(i as usize) else {
            continue;
        };
        let d = l.origin[0] * normal[0] + l.origin[1] * normal[1] + l.origin[2] * normal[2] - dist;
        if d > -l.radius {
            children[0] |= bit;
        }
        if d < l.radius {
            children[1] |= bit;
        }
    }
    children
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct LitFace {
    pub surface: usize,
    pub leaf: usize,
    pub mask: u32,
}

#[derive(Clone, Default)]
struct FaceSlot {
    first_leaf: Option<usize>,
    stamp: u32,
    visible_index: u32,
}

#[derive(Default)]
pub struct WorldFaces {
    slots: Vec<FaceSlot>,
    stamp: u32,
    pub faces: Vec<LitFace>,
}
impl WorldFaces {
    pub fn new(count: usize) -> Self {
        Self {
            slots: vec![FaceSlot::default(); count],
            stamp: 1,
            faces: Vec::new(),
        }
    }
    pub fn reference(&mut self, surface: usize, leaf: usize) {
        let first = self.slots[surface].first_leaf.get_or_insert(leaf);
        if *first != leaf {
            *first = 0;
        }
    }
    pub fn finish(&mut self, shared_lightmap_mask: u32) -> &[LitFace] {
        if shared_lightmap_mask != 0 {
            for f in &mut self.faces {
                if f.mask != 0 && self.slots[f.surface].first_leaf != Some(f.leaf) {
                    f.mask |= shared_lightmap_mask;
                }
            }
        }
        &self.faces
    }
    pub fn clear(&mut self) {
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            for slot in &mut self.slots {
                slot.stamp = 0;
            }
            self.stamp = 1;
        }
        self.faces.clear();
    }
    pub fn mark(&mut self, face: LitFace) {
        let Some(slot) = self.slots.get_mut(face.surface) else {
            return;
        };
        if slot.stamp == self.stamp {
            self.faces[slot.visible_index as usize].mask |= face.mask;
        } else {
            slot.stamp = self.stamp;
            slot.visible_index = self.faces.len() as u32;
            self.faces.push(face);
        }
    }
}

// Inputs are file contents (FS_ReadFile lengths exclude the trailing NUL).
pub fn assemble<'a>(
    files: impl DoubleEndedIterator<Item = &'a [u8]>,
    out: &mut [std::mem::MaybeUninit<u8>],
) -> Option<usize> {
    let mut sink = out.iter_mut();
    for file in files.rev() {
        sink.next()?.write(b'\n');
        for &byte in file {
            if byte == 0 {
                break;
            }
            sink.next()?.write(byte);
        }
    }
    let remaining = sink.len();
    sink.next()?.write(0);
    Some(out.len() - remaining)
}

#[cfg(test)]
mod tests;
