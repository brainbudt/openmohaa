//! Bounded renderer caches for immutable geometry within one model registration lifetime.
use crate::{
    Result,
    skinning::{Bone, Pose, PreparedSurface, Vec3},
};
use std::{
    collections::{HashMap, VecDeque},
    hash::{DefaultHasher, Hash, Hasher},
    sync::{Arc, LazyLock, Mutex},
};

struct Fifo<K, V> {
    entries: HashMap<K, V>,
    order: VecDeque<K>,
}

impl<K, V> Default for Fifo<K, V> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }
}

impl<K: Copy + Eq + Hash, V> Fifo<K, V> {
    fn insert(&mut self, key: K, value: V) {
        if let Some(slot) = self.entries.get_mut(&key) {
            *slot = value;
            return;
        }
        if self.order.len() == 256 {
            self.entries.remove(&self.order.pop_front().unwrap());
        }
        self.order.push_back(key);
        self.entries.insert(key, value);
    }
}

struct Remap {
    local_channels: Box<[i16]>,
    mesh_channels: Box<[i16]>,
    indices: Arc<[u32]>,
}

struct Geometry {
    remap: Option<Arc<[u32]>>,
    surface: Arc<PreparedSurface>,
    generation: u64,
}

#[derive(Hash, PartialEq, Eq, Clone, Copy)]
struct PoseKey {
    // Identifies the prepared bytes and exact remap at this address, even after reload.
    geometry: u64,
    count: usize,
    scale: u32,
    pose: PoseIdentity,
}

#[derive(Hash, PartialEq, Eq, Clone, Copy)]
enum PoseIdentity {
    Contents(u64, Option<u64>),
    Revision {
        owner: usize,
        revision: u64,
        bones: usize,
        morphs: Option<usize>,
    },
}

type VertexOutput = (Vec3, Vec3, [f32; 2]);

struct CachedPose {
    bones: Box<[u8]>,
    morphs: Option<Box<[i32]>>,
    vertices: Vec<VertexOutput>,
}

fn hash(value: impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    value.hash(&mut h);
    h.finish()
}

// Sample real values for the lookup. A content-based hit still compares both full
// inputs before replaying output, including when a frame arena reuses an address.
fn sample<T: Hash>(values: &[T]) -> u64 {
    let n = values.len();
    let edge = n.min(16);
    hash((n, &values[..edge], &values[n - edge..]))
}

fn bone_bytes(bones: &[Bone]) -> &[u8] {
    // Bone is repr(C) with exactly 16 initialized f32 lanes and no implicit padding.
    const { assert!(size_of::<Bone>() == 64) };
    unsafe { std::slice::from_raw_parts(bones.as_ptr().cast(), size_of_val(bones)) }
}

#[derive(Default)]
struct Entries {
    surfaces: Fifo<(usize, usize), Geometry>,
    remaps: Fifo<(usize, usize), Remap>,
    poses: Fifo<PoseKey, Option<Arc<CachedPose>>>,
    shared_maps: Fifo<u64, Arc<[u32]>>,
    generation: u64,
}

#[derive(Default)]
pub struct SkinCaches(Mutex<Entries>);

pub static CACHES: LazyLock<SkinCaches> = LazyLock::new(SkinCaches::default);

impl SkinCaches {
    pub fn clear(&self) {
        let mut entries = self.0.lock().unwrap_or_else(|e| e.into_inner());
        // In-flight draws can still hold a surface from before the reset.
        *entries = Entries {
            generation: entries.generation,
            ..Default::default()
        };
    }

    pub fn remap(
        &self,
        key: (usize, usize),
        local: &[i16],
        mesh: impl Iterator<Item = i16> + Clone,
    ) -> Arc<[u32]> {
        let mut entries = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = entries.remaps.entries.get(&key)
            && &*hit.local_channels == local
            && hit.mesh_channels.iter().copied().eq(mesh.clone())
        {
            return hit.indices.clone();
        }
        let mesh_channels: Box<[_]> = mesh.collect();
        let indices: Arc<[u32]> = mesh_channels
            .iter()
            .map(|&channel| {
                if channel < 0 {
                    return u32::MAX;
                }
                local
                    .iter()
                    .position(|&c| c == channel)
                    .map_or(u32::MAX, |i| i as u32)
            })
            .collect();
        entries
            .shared_maps
            .insert(hash(indices.as_ref()), indices.clone());
        entries.remaps.insert(
            key,
            Remap {
                local_channels: local.into(),
                mesh_channels,
                indices: indices.clone(),
            },
        );
        indices
    }

    /// The caller clears the cache before recycling an immutable vertex buffer.
    pub fn skin(
        &self,
        bytes: &[u8],
        count: usize,
        map: Option<&[u32]>,
        pose: Pose<'_>,
        emit: impl FnMut(usize, Vec3, Vec3, [f32; 2]),
    ) -> Result<()> {
        self.draw(
            bytes,
            count,
            map,
            pose,
            PoseIdentity::Contents(sample(bone_bytes(pose.bones)), pose.morphs.map(sample)),
            emit,
        )
    }

    /// The owner/revision pair must uniquely identify immutable bone and morph values
    /// until clear(). Bump the revision when reusing an actor slot or changing its pose.
    #[allow(
        clippy::too_many_arguments,
        reason = "preserve the public skinning API"
    )]
    pub fn skin_revision(
        &self,
        bytes: &[u8],
        count: usize,
        map: Option<&[u32]>,
        pose: Pose<'_>,
        owner: usize,
        revision: u64,
        emit: impl FnMut(usize, Vec3, Vec3, [f32; 2]),
    ) -> Result<()> {
        let identity = PoseIdentity::Revision {
            owner,
            revision,
            bones: pose.bones.len(),
            morphs: pose.morphs.map(<[_]>::len),
        };
        self.draw(bytes, count, map, pose, identity, emit)
    }

    fn draw(
        &self,
        bytes: &[u8],
        count: usize,
        map: Option<&[u32]>,
        pose: Pose<'_>,
        identity: PoseIdentity,
        mut emit: impl FnMut(usize, Vec3, Vec3, [f32; 2]),
    ) -> Result<()> {
        let address = (bytes.as_ptr().addr(), bytes.len());
        let (surface, key, repeat, cached) = {
            let mut entries = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if entries
                .surfaces
                .entries
                .get(&address)
                .is_none_or(|g| g.remap.as_deref() != map)
            {
                entries.generation += 1;
                let generation = entries.generation;
                let remap = map.map(|indices| {
                    let key = hash(indices);
                    if let Some(saved) = entries.shared_maps.entries.get(&key)
                        && saved.as_ref() == indices
                    {
                        return saved.clone();
                    }
                    let saved: Arc<[u32]> = indices.into();
                    entries.shared_maps.insert(key, saved.clone());
                    saved
                });
                entries.surfaces.insert(
                    address,
                    Geometry {
                        remap,
                        surface: Arc::default(),
                        generation,
                    },
                );
            }
            let geometry = entries.surfaces.entries.get_mut(&address).unwrap();
            if geometry.surface.vertex_count() < count {
                Arc::make_mut(&mut geometry.surface).prepare_through(bytes, count, map)?;
            }
            let key = PoseKey {
                geometry: geometry.generation,
                count,
                scale: pose.scale.to_bits(),
                pose: identity,
            };
            let surface = geometry.surface.clone();
            let (repeat, cached) = match entries.poses.entries.get(&key) {
                Some(slot) => (true, slot.clone()),
                None => {
                    // Remember only the key on a first draw. Moving poses usually end here.
                    entries.poses.insert(key, None);
                    (false, None)
                }
            };
            (surface, key, repeat, cached)
        };
        if let Some(hit) = cached
            && (matches!(identity, PoseIdentity::Revision { .. })
                || (&*hit.bones == bone_bytes(pose.bones) && hit.morphs.as_deref() == pose.morphs))
        {
            for (i, &(p, n, uv)) in hit.vertices.iter().enumerate() {
                emit(i, p, n, uv);
            }
            return Ok(());
        }
        if !repeat {
            return surface.skin(count, pose, emit);
        }
        let mut vertices = Vec::with_capacity(count);
        surface.skin(count, pose, |i, p, n, uv| {
            emit(i, p, n, uv);
            vertices.push((p, n, uv));
        })?;
        let output = Arc::new(CachedPose {
            bones: match identity {
                PoseIdentity::Contents(..) => bone_bytes(pose.bones).into(),
                PoseIdentity::Revision { .. } => Box::default(),
            },
            morphs: match identity {
                PoseIdentity::Contents(..) => pose.morphs.map(Into::into),
                PoseIdentity::Revision { .. } => None,
            },
            vertices,
        });
        let mut entries = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = entries.poses.entries.get_mut(&key) {
            *slot = Some(output);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_repeat_poses_store_output_and_moving_poses_evict_them() {
        let cache = SkinCaches::default();
        let mut vertex = [0u8; 48];
        vertex[20..24].copy_from_slice(&1i32.to_le_bytes());
        let bones = [Bone::default()];
        let draw = |scale| {
            cache
                .skin(
                    &vertex,
                    1,
                    None,
                    Pose {
                        bones: &bones,
                        morphs: None,
                        scale,
                    },
                    |_, _, _, _| (),
                )
                .unwrap();
        };
        let stored = || {
            cache
                .0
                .lock()
                .unwrap()
                .poses
                .entries
                .values()
                .flatten()
                .next()
                .cloned()
        };
        draw(1.);
        assert!(stored().is_none());
        draw(1.);
        let original = stored().unwrap();
        draw(1.);
        assert!(Arc::ptr_eq(&original, &stored().unwrap()));
        for scale in 2..=257 {
            draw(scale as f32);
        }
        assert!(stored().is_none());
        assert_eq!(cache.0.lock().unwrap().poses.entries.len(), 256);
    }
    #[test]
    fn revision_replays_shared_output_without_storing_pose_inputs() {
        let caches = SkinCaches::default();
        let mut bytes = [0; 48];
        bytes[20..24].copy_from_slice(&1i32.to_le_bytes());
        bytes[32..36].copy_from_slice(&1f32.to_le_bytes());
        let draw = |revision, offset| {
            let bones = [Bone {
                offset: [offset; 4],
                ..Bone::default()
            }];
            let pose = Pose {
                bones: &bones,
                morphs: Some(&[4]),
                scale: 1.,
            };
            let mut x = 0.;
            caches
                .skin_revision(&bytes, 1, None, pose, 10, revision, |_, p, _, _| x = p[0])
                .unwrap();
            x
        };
        assert_eq!(draw(0, 1.), 1.);
        assert_eq!(draw(0, 1.), 1.);
        let saved = || {
            caches
                .0
                .lock()
                .unwrap()
                .poses
                .entries
                .values()
                .flatten()
                .next()
                .unwrap()
                .clone()
        };
        let first = saved();
        assert!(first.bones.is_empty() && first.morphs.is_none());
        assert_eq!(draw(0, 1.), 1.);
        assert!(Arc::ptr_eq(&first, &saved()));
        assert_eq!(draw(1, 3.), 3.);
    }
}
