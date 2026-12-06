//! Scene submissions own their input. Sealed views retain their GPU resources
//! until EndFrame, including when ClearScene starts another view in the frame.
use crate::{
    IMPORTS,
    abi::*,
    assets::{self, AlphaTest, Blend, CullMode, Deform, TcGen},
    cache::{
        CachedDeformedPropInput, CachedSky, CachedStaticMeshInput, CachedStaticPropPlacement,
        CachedStaticSurface, CachedTextureInput, LooseTracker, McacheMmap, SearchDirs, TcacheMmap,
        WorldCacheBuild, WorldCacheConfig, WorldCacheKey, serialize_mcache, write_atomic_and_prune,
    },
    guard, guard_void,
    renderer::{
        DebugLine as FrameDebugLine, PrewarmedTexKey, PrewarmedTexture, Renderer, apply_picmip,
        should_skip_picmip,
    },
    tiki::{
        BakedColorTable, Engine, Entity, GpuBone, GpuEntityLighting, ModelName, RawBatch,
        Registered, Registration, SkinnedMeshCache, StaticMesh, StaticMeshCache, StaticModelsOwned,
        StaticSurface, Tiki, entity_matrix, placement_matrix, transform_bounds,
    },
    with,
    world::{Bounds, Camera, MAP_BYTES, Matrix, PvsCache, V3, Vertex, VisScratch, World, WorldAccel, dot},
    world_gpu::{
        Draw, DrawInstance, DrawSource, Layer, Light, Mesh, PropColors, Scene, SkinnedMeshGpu,
        Uniform,
    },
};
use rayon::prelude::*;
use std::{
    array,
    cell::RefCell,
    collections::{HashMap, HashSet},
    ffi::{CString, c_char},
    ops::Range,
    path::PathBuf,
    ptr,
    sync::Arc,
};

const LM_SLOT_NONE: u32 = u32::MAX;
const LM_SLOT_ATLAS: u32 = u32::MAX - 1;
const ENTITY_SLOT_COUNT: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LightmapAtlasLayout {
    cols: u32,
    atlas_w: u32,
    atlas_h: u32,
}

impl LightmapAtlasLayout {
    const TILE_INNER: u32 = 128;
    const TILE_STRIDE: u32 = 130;

    fn fit(lm_count: usize, max_tex: u32) -> Option<Self> {
        if lm_count == 0 || max_tex < Self::TILE_STRIDE {
            return None;
        }
        let max_cols = max_tex / Self::TILE_STRIDE;
        let cols = (lm_count as f64)
            .sqrt()
            .ceil()
            .clamp(1.0, max_cols as f64) as u32;
        let rows = u32::try_from(lm_count).ok()?.div_ceil(cols);
        let atlas_w = cols.checked_mul(Self::TILE_STRIDE)?;
        let atlas_h = rows.checked_mul(Self::TILE_STRIDE)?;
        (atlas_w <= max_tex && atlas_h <= max_tex).then_some(Self {
            cols,
            atlas_w,
            atlas_h,
        })
    }

    #[inline]
    fn tile_origin(&self, lm_idx: usize) -> (u32, u32) {
        let idx = lm_idx as u32;
        (
            (idx % self.cols) * Self::TILE_STRIDE,
            (idx / self.cols) * Self::TILE_STRIDE,
        )
    }

    #[inline]
    fn remap_uv(&self, lm_idx: usize, uv: [f32; 2]) -> [f32; 2] {
        let (ox, oy) = self.tile_origin(lm_idx);
        let u = (ox as f32 + 1.0 + uv[0].clamp(0.0, 1.0) * Self::TILE_INNER as f32)
            / self.atlas_w as f32;
        let v = (oy as f32 + 1.0 + uv[1].clamp(0.0, 1.0) * Self::TILE_INNER as f32)
            / self.atlas_h as f32;
        [u, v]
    }

    fn pack_tile(&self, lm_idx: usize, src_128_rgba: &[u8], dst_atlas: &mut [u8]) {
        debug_assert_eq!(src_128_rgba.len(), 128 * 128 * 4);
        let (ox, oy) = self.tile_origin(lm_idx);
        let atlas_stride = self.atlas_w as usize * 4;
        let ox_bytes = ox as usize * 4;
        for dy in 0..Self::TILE_STRIDE as usize {
            let sy = dy.saturating_sub(1).min(127);
            let src_row = &src_128_rgba[sy * 128 * 4..(sy + 1) * 128 * 4];
            let dst_start = (oy as usize + dy) * atlas_stride + ox_bytes;
            dst_atlas[dst_start..dst_start + 4].copy_from_slice(&src_row[0..4]);
            dst_atlas[dst_start + 4..dst_start + 4 + 128 * 4].copy_from_slice(src_row);
            dst_atlas[dst_start + 4 + 128 * 4..dst_start + 4 + 128 * 4 + 4]
                .copy_from_slice(&src_row[127 * 4..128 * 4]);
        }
    }
}

struct AtlasPlan {
    vert_lm: Vec<i32>,
    face_uses_atlas: Vec<bool>,
    terrain_uses_atlas: Vec<bool>,
    needs_fallback: Vec<bool>,
    any_atlas: bool,
}

fn plan_lightmap_atlas(
    bsp: &World,
    kinds: &[crate::sky::SurfaceKind],
    lm_count: usize,
    has_tcgen_lm: impl Fn(usize) -> bool,
) -> AtlasPlan {
    let mut vert_lm = vec![-1i32; bsp.vertices.len()];
    let mut face_uses_atlas = vec![false; bsp.faces.len()];
    let mut terrain_uses_atlas = vec![false; bsp.terrain.len()];
    let mut needs_fallback = vec![false; lm_count];

    for f in bsp.faces.iter().chain(&bsp.terrain) {
        if f.indices.is_empty() || kinds[f.shader] == crate::sky::SurfaceKind::Hidden {
            continue;
        }
        let desired = if has_tcgen_lm(f.shader) {
            -2
        } else if let Some(lm) = f.lightmap.filter(|&i| i < lm_count) {
            lm as i32
        } else {
            continue;
        };
        let slice = &bsp.indices[f.indices.start as usize..f.indices.end as usize];
        for &vi in slice {
            let slot = &mut vert_lm[vi as usize];
            if *slot == -1 {
                *slot = desired;
            } else if *slot != desired {
                *slot = -2;
            }
        }
    }

    for (f, flag) in bsp
        .faces
        .iter()
        .zip(&mut face_uses_atlas)
        .chain(bsp.terrain.iter().zip(&mut terrain_uses_atlas))
    {
        if !f.indices.is_empty()
            && kinds[f.shader] != crate::sky::SurfaceKind::Hidden
            && f.lightmap.is_some_and(|i| i < lm_count)
            && !has_tcgen_lm(f.shader)
        {
            *flag = true;
        }
    }

    loop {
        let mut changed = false;
        for (f, flag) in bsp
            .faces
            .iter()
            .zip(&mut face_uses_atlas)
            .chain(bsp.terrain.iter().zip(&mut terrain_uses_atlas))
        {
            if !*flag {
                continue;
            }
            let lm = f.lightmap.unwrap() as i32;
            let slice = &bsp.indices[f.indices.start as usize..f.indices.end as usize];
            if slice.iter().any(|&vi| vert_lm[vi as usize] != lm) {
                *flag = false;
                changed = true;
                for &vi in slice {
                    vert_lm[vi as usize] = -2;
                }
            }
        }
        if !changed {
            break;
        }
    }

    for (f, &uses) in bsp
        .faces
        .iter()
        .zip(&face_uses_atlas)
        .chain(bsp.terrain.iter().zip(&terrain_uses_atlas))
    {
        if !uses
            && !f.indices.is_empty()
            && kinds[f.shader] != crate::sky::SurfaceKind::Hidden
            && let Some(lm) = f.lightmap.filter(|&i| i < lm_count)
        {
            needs_fallback[lm] = true;
        }
    }

    let any_atlas =
        face_uses_atlas.iter().any(|&x| x) || terrain_uses_atlas.iter().any(|&x| x);
    AtlasPlan {
        vert_lm,
        face_uses_atlas,
        terrain_uses_atlas,
        needs_fallback,
        any_atlas,
    }
}

struct LightmapAtlasBuild {
    atlas: Option<wgpu::BindGroup>,
    layout: Option<LightmapAtlasLayout>,
    face_uses_atlas: Vec<bool>,
    terrain_uses_atlas: Vec<bool>,
    maps: Vec<Option<wgpu::BindGroup>>,
    mesh: Option<Mesh>,
}

fn build_lightmaps_and_world_mesh<'a>(
    r: &mut Renderer,
    bsp: &World,
    kinds: &[crate::sky::SurfaceKind],
    shaders: &[i32],
    lm_count: usize,
    lm_page: impl Fn(usize) -> Option<&'a [u8]>,
) -> Result<LightmapAtlasBuild, &'static str> {
    if let Some(layout) = LightmapAtlasLayout::fit(lm_count, r.ui.gpu.max_texture()) {
        let plan = plan_lightmap_atlas(bsp, kinds, lm_count, |bsp_sh| {
            r.shader_meta(shaders[bsp_sh]).has_tcgen_lightmap
        });
        if plan.any_atlas {
            let mut atlas_rgba =
                vec![255u8; layout.atlas_w as usize * layout.atlas_h as usize * 4];
            for page in 0..lm_count {
                let rgba = lm_page(page).ok_or("invalid lightmap page")?;
                layout.pack_tile(page, rgba, &mut atlas_rgba);
            }
            let atlas_tex = r.ui.gpu.create_picture(layout.atlas_w, layout.atlas_h, true);
            r.ui.gpu.write_picture(&atlas_tex, &atlas_rgba);

            let any_fallback = plan.needs_fallback.iter().any(|&b| b);
            let mut maps = if any_fallback {
                vec![None; lm_count]
            } else {
                Vec::new()
            };
            if any_fallback {
                for (page, &needed) in plan.needs_fallback.iter().enumerate() {
                    if needed {
                        let rgba = lm_page(page).ok_or("invalid lightmap page")?;
                        let tex = r.ui.gpu.create_picture(128, 128, true);
                        r.ui.gpu.write_picture(&tex, rgba);
                        maps[page] = Some(tex.groups.world);
                    }
                }
            }

            let mut gpu_verts = bsp.vertices.clone();
            for (v, &tag) in gpu_verts.iter_mut().zip(&plan.vert_lm) {
                if tag >= 0 {
                    v.lm = layout.remap_uv(tag as usize, v.lm);
                }
            }
            let mesh = Mesh::new(&r.ui.gpu.device, &gpu_verts, &bsp.indices);
            if mesh.is_none() && !bsp.indices.is_empty() {
                return Err("world geometry exceeds adapter limit");
            }
            return Ok(LightmapAtlasBuild {
                atlas: Some(atlas_tex.groups.world),
                layout: Some(layout),
                face_uses_atlas: plan.face_uses_atlas,
                terrain_uses_atlas: plan.terrain_uses_atlas,
                maps,
                mesh,
            });
        }
    }

    let mut maps = Vec::with_capacity(lm_count);
    for page in 0..lm_count {
        let rgba = lm_page(page).ok_or("invalid lightmap page")?;
        let tex = r.ui.gpu.create_picture(128, 128, true);
        r.ui.gpu.write_picture(&tex, rgba);
        maps.push(Some(tex.groups.world));
    }
    let mesh = Mesh::new(&r.ui.gpu.device, &bsp.vertices, &bsp.indices);
    if mesh.is_none() && !bsp.indices.is_empty() {
        return Err("world geometry exceeds adapter limit");
    }
    Ok(LightmapAtlasBuild {
        atlas: None,
        layout: None,
        face_uses_atlas: vec![false; bsp.faces.len()],
        terrain_uses_atlas: vec![false; bsp.terrain.len()],
        maps,
        mesh,
    })
}

const WORLD_SH_TRANS: u8 = 0;
const WORLD_SH_SOLID_BUCKET: u8 = 1;
const WORLD_SH_ALPHA_BUCKET: u8 = 2;
const WORLD_SH_SOLID_DEFORM: u8 = 3;
const WORLD_SH_ALPHA_DEFORM: u8 = 4;

const PROP_KIND_SKIP: u8 = 0;
const PROP_KIND_SOLID: u8 = 1;
const PROP_KIND_ALPHA: u8 = 2;
const PROP_KIND_TRANS: u8 = 3;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
enum WorldPass {
    SolidOpaque = 0,
    AlphaTestOpaque = 1,
    Transparent = 2,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum LmSource {
    None,
    Atlas(usize),
    Page(usize),
}

impl LmSource {
    #[inline]
    fn bucket_slot(self) -> u32 {
        match self {
            Self::None => LM_SLOT_NONE,
            Self::Atlas(_) => LM_SLOT_ATLAS,
            Self::Page(i) => i as u32,
        }
    }
}

/// Generation-stamped open-addressing hash table mapping `u64 -> u32` with O(1)
/// per-frame reset (no clearing loop) and a single-multiply Fx mix (no SipHash).
#[derive(Default)]
struct FastU64Table {
    stamp: u32,
    len: usize,
    /// `(slot_stamp, val, key)`; `slots.len()` is always 0 or a power of two.
    slots: Vec<(u32, u32, u64)>,
}

impl FastU64Table {
    #[inline]
    fn hash_key(key: u64) -> usize {
        let x = (key ^ (key >> 32)).wrapping_mul(0x517c_c1b7_2722_0a95);
        (x ^ (x >> 32)) as usize
    }

    #[inline]
    fn reset(&mut self) {
        self.len = 0;
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            self.slots.fill((0, 0, 0));
            self.stamp = 1;
        }
    }

    #[inline]
    fn contains(&self, key: u64) -> bool {
        if self.len == 0 || self.slots.is_empty() {
            return false;
        }
        let mask = self.slots.len() - 1;
        let stamp = self.stamp;
        let mut idx = Self::hash_key(key) & mask;
        loop {
            let (sg, _, sk) = self.slots[idx];
            if sg != stamp {
                return false;
            }
            if sk == key {
                return true;
            }
            idx = (idx + 1) & mask;
        }
    }

    fn grow(&mut self) {
        let new_cap = if self.slots.is_empty() {
            64
        } else {
            self.slots.len() * 2
        };
        let old_stamp = self.stamp;
        let new_stamp = 1u32;
        let mut new_slots = vec![(0u32, 0u32, 0u64); new_cap];
        let mask = new_cap - 1;
        if old_stamp != 0 {
            for &(sg, val, key) in &self.slots {
                if sg == old_stamp {
                    let mut idx = Self::hash_key(key) & mask;
                    while new_slots[idx].0 == new_stamp {
                        idx = (idx + 1) & mask;
                    }
                    new_slots[idx] = (new_stamp, val, key);
                }
            }
        }
        self.slots = new_slots;
        self.stamp = new_stamp;
    }

    #[inline]
    fn insert(&mut self, key: u64, val: u32) {
        if self.stamp == 0 {
            self.stamp = 1;
        }
        if (self.len + 1) * 2 > self.slots.len() {
            self.grow();
        }
        let mask = self.slots.len() - 1;
        let stamp = self.stamp;
        let mut idx = Self::hash_key(key) & mask;
        loop {
            let slot = &mut self.slots[idx];
            if slot.0 != stamp {
                *slot = (stamp, val, key);
                self.len += 1;
                return;
            }
            if slot.2 == key {
                slot.1 = val;
                return;
            }
            idx = (idx + 1) & mask;
        }
    }

    #[inline]
    fn get_or_insert_with(&mut self, key: u64, make: impl FnOnce() -> u32) -> u32 {
        if self.stamp == 0 {
            self.stamp = 1;
        }
        if !self.slots.is_empty() {
            let mask = self.slots.len() - 1;
            let stamp = self.stamp;
            let mut idx = Self::hash_key(key) & mask;
            loop {
                let (sg, val, sk) = self.slots[idx];
                if sg != stamp {
                    if (self.len + 1) * 2 <= self.slots.len() {
                        let new_val = make();
                        self.slots[idx] = (stamp, new_val, key);
                        self.len += 1;
                        return new_val;
                    }
                    break;
                }
                if sk == key {
                    return val;
                }
                idx = (idx + 1) & mask;
            }
        }
        self.grow();
        let new_val = make();
        let mask = self.slots.len() - 1;
        let stamp = self.stamp;
        let mut idx = Self::hash_key(key) & mask;
        while self.slots[idx].0 == stamp {
            idx = (idx + 1) & mask;
        }
        self.slots[idx] = (stamp, new_val, key);
        self.len += 1;
        new_val
    }
}

#[derive(Clone, Copy)]
struct WorldFaceNode {
    dist_key: u32,
    start: u32,
    end: u32,
    next: u32,
}

#[derive(Clone, Copy)]
struct WorldBucket {
    shader: i32,
    lm: LmSource,
    min_dist_key: u32,
    head: u32,
    count: u32,
    total_indices: u32,
}

#[derive(Clone)]
struct PropSurfaceMeta {
    mesh_id: u32,
    shader: i32,
    indices: Range<u32>,
    vertex_base: u32,
    bounds: Bounds,
}

#[derive(Clone, Copy)]
struct StaticPropHot {
    surf_start: u32,
    surf_end: u32,
    center: V3,
}

#[derive(Clone, Copy, Default)]
struct PropSlotState {
    stamp: u32,
    kind: u8,
    head: u32,
    count: u32,
    min_dist_key: u32,
}

#[derive(Clone, Copy)]
struct PropInstNode {
    dist_key: u32,
    placement_idx: u32,
    next: u32,
}

#[derive(Clone, Copy)]
struct TerrainCullBlock {
    cx: [f32; 4],
    cy: [f32; 4],
    cz: [f32; 4],
    ex: [f32; 4],
    ey: [f32; 4],
    ez: [f32; 4],
    valid_mask: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct SkinnedBatchKey {
    mesh_id: usize,
    idx_start: u32,
    idx_end: u32,
    shader: i32,
    shader_time_bits: u32,
    layer_pass: u8,
}

impl SkinnedBatchKey {
    #[inline]
    fn fast_hash(self) -> usize {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        let mut h = (self.mesh_id as u64).wrapping_mul(K);
        h = (h ^ ((u64::from(self.idx_start) << 32) | u64::from(self.idx_end))).wrapping_mul(K);
        h = (h ^ ((u64::from(self.shader as u32) << 32) | u64::from(self.shader_time_bits)))
            .wrapping_mul(K);
        h = (h ^ u64::from(self.layer_pass)).wrapping_mul(K);
        (h ^ (h >> 32)) as usize
    }
}

/// Generation-stamped open-addressing hash table mapping `SkinnedBatchKey -> u32`.
#[derive(Default)]
struct FastSkinnedBatchTable {
    stamp: u32,
    len: usize,
    slots: Vec<(u32, u32, SkinnedBatchKey)>,
}

impl FastSkinnedBatchTable {
    #[inline]
    fn reset(&mut self) {
        self.len = 0;
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            self.slots.fill((0, 0, SkinnedBatchKey::default()));
            self.stamp = 1;
        }
    }

    fn grow(&mut self) {
        let new_cap = if self.slots.is_empty() {
            64
        } else {
            self.slots.len() * 2
        };
        let old_stamp = self.stamp;
        let new_stamp = 1u32;
        let mut new_slots = vec![(0u32, 0u32, SkinnedBatchKey::default()); new_cap];
        let mask = new_cap - 1;
        if old_stamp != 0 {
            for &(sg, val, key) in &self.slots {
                if sg == old_stamp {
                    let mut idx = key.fast_hash() & mask;
                    while new_slots[idx].0 == new_stamp {
                        idx = (idx + 1) & mask;
                    }
                    new_slots[idx] = (new_stamp, val, key);
                }
            }
        }
        self.slots = new_slots;
        self.stamp = new_stamp;
    }

    #[inline]
    fn get_or_insert_with(&mut self, key: SkinnedBatchKey, make: impl FnOnce() -> u32) -> u32 {
        if self.stamp == 0 {
            self.stamp = 1;
        }
        if !self.slots.is_empty() {
            let mask = self.slots.len() - 1;
            let stamp = self.stamp;
            let mut idx = key.fast_hash() & mask;
            loop {
                let (sg, val, sk) = self.slots[idx];
                if sg != stamp {
                    if (self.len + 1) * 2 <= self.slots.len() {
                        let new_val = make();
                        self.slots[idx] = (stamp, new_val, key);
                        self.len += 1;
                        return new_val;
                    }
                    break;
                }
                if sk == key {
                    return val;
                }
                idx = (idx + 1) & mask;
            }
        }
        self.grow();
        let new_val = make();
        let mask = self.slots.len() - 1;
        let stamp = self.stamp;
        let mut idx = key.fast_hash() & mask;
        while self.slots[idx].0 == stamp {
            idx = (idx + 1) & mask;
        }
        self.slots[idx] = (stamp, new_val, key);
        self.len += 1;
        new_val
    }
}

#[derive(Clone, Copy)]
struct SkinnedInst {
    matrix: Matrix,
    morph_offset: u32,
    bone_offset: u32,
    light_offset: u32,
}

#[derive(Clone, Copy)]
struct SkinnedInstNode {
    dist_key: u32,
    inst: SkinnedInst,
    next: u32,
}

#[derive(Clone, Copy)]
struct SkinnedBatch {
    sample_sub_idx: u32,
    key: SkinnedBatchKey,
    shader_time: f32,
    min_dist_key: u32,
    head: u32,
    count: u32,
}

#[derive(Clone, Copy, Default)]
struct SceneCapHint {
    draws: usize,
    instances: usize,
    world_merged_indices: usize,
    dynamic_vertices: usize,
    dynamic_indices: usize,
    bones: usize,
    entity_lights: usize,
    morph_weights: usize,
}

#[inline]
fn update_cap_hint(prev: usize, actual: usize) -> usize {
    if actual == 0 {
        if prev == 0 { 0 } else { (prev * 7) / 8 }
    } else if actual >= prev {
        actual.saturating_add(actual >> 4)
    } else {
        (prev * 15 + actual) / 16
    }
}

#[derive(Default)]
struct DeformScratch {
    vs: Vec<Vertex>,
    indices: Vec<u32>,
    remap: FastU64Table,
    normals: Vec<V3>,
    alt_vs: Vec<Vertex>,
    alt_indices: Vec<u32>,
}

struct SkinnedCacheState {
    cache: SkinnedMeshCache,
    known_keys: FastU64Table,
}

impl SkinnedCacheState {
    fn new() -> Self {
        Self {
            cache: SkinnedMeshCache::new(),
            known_keys: FastU64Table::default(),
        }
    }

    fn remove(&mut self, t: Tiki) {
        self.cache.remove(t);
        self.known_keys.reset();
    }

    fn clear(&mut self) {
        self.cache.clear();
        self.known_keys.reset();
    }
}

#[derive(Default)]
struct EntityLookup {
    frame_gen: u32,
    frame_expected_len: usize,
    frame_slots: Vec<(u32, u32)>,
    frame_overflow: HashMap<i32, usize>,
    sub_gen: u32,
    sub_expected_len: usize,
    sub_slots: Vec<(u32, u32)>,
    sub_overflow: HashMap<i32, usize>,
}

impl EntityLookup {
    fn reset_frame(&mut self) {
        self.frame_gen = self.frame_gen.wrapping_add(1);
        if self.frame_gen == 0 {
            self.frame_slots.fill((0, 0));
            self.frame_gen = 1;
        }
        self.frame_overflow.clear();
        self.frame_expected_len = 0;
    }

    fn reset_sub(&mut self) {
        self.sub_gen = self.sub_gen.wrapping_add(1);
        if self.sub_gen == 0 {
            self.sub_slots.fill((0, 0));
            self.sub_gen = 1;
        }
        self.sub_overflow.clear();
        self.sub_expected_len = 0;
    }

    #[inline]
    fn sync_frame(&mut self, current_len: usize) {
        if current_len == 0 || current_len < self.frame_expected_len {
            self.reset_frame();
        }
    }

    #[inline]
    fn sync_sub(&mut self, current_len: usize) {
        if current_len == 0 || current_len < self.sub_expected_len {
            self.reset_sub();
        }
    }

    #[inline]
    fn record_frame(&mut self, entity_number: i32, frame_idx: usize) {
        if self.frame_gen == 0 {
            self.frame_gen = 1;
        }
        if (0..ENTITY_SLOT_COUNT as i32).contains(&entity_number) {
            if self.frame_slots.len() < ENTITY_SLOT_COUNT {
                self.frame_slots.resize(ENTITY_SLOT_COUNT, (0, 0));
            }
            let slot = &mut self.frame_slots[entity_number as usize];
            if slot.0 != self.frame_gen {
                *slot = (self.frame_gen, frame_idx as u32);
            }
        } else {
            self.frame_overflow.entry(entity_number).or_insert(frame_idx);
        }
        self.frame_expected_len = frame_idx + 1;
    }

    #[inline]
    fn record_sub(&mut self, entity_number: i32, sub_idx: usize) {
        if self.sub_gen == 0 {
            self.sub_gen = 1;
        }
        if (0..ENTITY_SLOT_COUNT as i32).contains(&entity_number) {
            if self.sub_slots.len() < ENTITY_SLOT_COUNT {
                self.sub_slots.resize(ENTITY_SLOT_COUNT, (0, 0));
            }
            let slot = &mut self.sub_slots[entity_number as usize];
            if slot.0 != self.sub_gen {
                *slot = (self.sub_gen, sub_idx as u32);
            }
        } else {
            self.sub_overflow.entry(entity_number).or_insert(sub_idx);
        }
        self.sub_expected_len = sub_idx + 1;
    }

    #[inline]
    fn find_frame(&self, entity_number: i32, current_len: usize) -> Option<Option<usize>> {
        if current_len != self.frame_expected_len {
            return None;
        }
        if (0..ENTITY_SLOT_COUNT as i32).contains(&entity_number) {
            let found = self
                .frame_slots
                .get(entity_number as usize)
                .filter(|&&(g, _)| g == self.frame_gen && g != 0)
                .map(|&(_, idx)| idx as usize);
            Some(found)
        } else {
            Some(self.frame_overflow.get(&entity_number).copied())
        }
    }

    #[inline]
    fn find_sub(&self, entity_number: i32, current_len: usize) -> Option<Option<usize>> {
        if current_len != self.sub_expected_len {
            return None;
        }
        if (0..ENTITY_SLOT_COUNT as i32).contains(&entity_number) {
            let found = self
                .sub_slots
                .get(entity_number as usize)
                .filter(|&&(g, _)| g == self.sub_gen && g != 0)
                .map(|&(_, idx)| idx as usize);
            Some(found)
        } else {
            Some(self.sub_overflow.get(&entity_number).copied())
        }
    }
}

#[derive(Default)]
struct RenderScratch {
    pvs_cache: PvsCache,
    vis: VisScratch,
    lighting_cache: crate::lighting::ModelLightingCache,
    mark_scratch: crate::marks::MarkScratch,
    sky_submission: Submission,
    cap_hints: [SceneCapHint; 3],
    vis_faces: Vec<usize>,
    vis_props: Vec<usize>,
    vis_deformed: Vec<usize>,
    world_stamp: u32,
    world_shader_cache: Vec<(u32, u8)>,
    world_direct_slots: Vec<(u32, u32)>,
    world_page_map: FastU64Table,
    world_buckets: Vec<WorldBucket>,
    world_face_nodes: Vec<WorldFaceNode>,
    active_solid_world_buckets: Vec<u32>,
    active_alpha_world_buckets: Vec<u32>,
    face_sort_buf: Vec<(u32, u32, u32)>,
    prop_stamp: u32,
    prop_slots: Vec<PropSlotState>,
    prop_inst_nodes: Vec<PropInstNode>,
    active_solid_prop_surfs: Vec<u32>,
    active_alpha_prop_surfs: Vec<u32>,
    prop_sort_buf: Vec<(u32, u32)>,
    skinned_batch_table: FastSkinnedBatchTable,
    skinned_batches: Vec<SkinnedBatch>,
    skinned_inst_nodes: Vec<SkinnedInstNode>,
    active_skinned_batches: [Vec<u32>; 4],
    skinned_sort_buf: Vec<(u32, SkinnedInst)>,
    other_solid_world: Vec<Surface>,
    other_alpha_world: Vec<Surface>,
    trans_world: Vec<Surface>,
    vm_solid: Vec<Surface>,
    vm_alpha: Vec<Surface>,
    vm_trans: Vec<Surface>,
    dynamic_staging_indices: Vec<u32>,
    deform_scratch: DeformScratch,
}

impl RenderScratch {
    fn reset_map(&mut self) {
        self.pvs_cache.invalidate();
        self.lighting_cache.clear();
        self.cap_hints = Default::default();
    }

    fn begin_render(&mut self) {
        self.vis_faces.clear();
        self.vis_props.clear();
        self.vis_deformed.clear();

        self.world_stamp = self.world_stamp.wrapping_add(1);
        if self.world_stamp == 0 {
            self.world_shader_cache.fill((0, 0));
            self.world_direct_slots.fill((0, 0));
            self.world_stamp = 1;
        }
        self.world_page_map.reset();
        self.world_buckets.clear();
        self.world_face_nodes.clear();
        self.active_solid_world_buckets.clear();
        self.active_alpha_world_buckets.clear();

        self.prop_stamp = self.prop_stamp.wrapping_add(1);
        if self.prop_stamp == 0 {
            self.prop_slots.fill(PropSlotState::default());
            self.prop_stamp = 1;
        }
        self.prop_inst_nodes.clear();
        self.active_solid_prop_surfs.clear();
        self.active_alpha_prop_surfs.clear();

        self.skinned_batch_table.reset();
        self.skinned_batches.clear();
        self.skinned_inst_nodes.clear();
        for list in &mut self.active_skinned_batches {
            list.clear();
        }

        self.other_solid_world.clear();
        self.other_alpha_world.clear();
        self.trans_world.clear();
        self.vm_solid.clear();
        self.vm_alpha.clear();
        self.vm_trans.clear();
        self.dynamic_staging_indices.clear();
    }
}

thread_local! {
    static SKINNED_CACHE: RefCell<SkinnedCacheState> = RefCell::new(SkinnedCacheState::new());
    static TIKI_BY_PTR: RefCell<HashMap<usize, Tiki>> = RefCell::new(HashMap::new());
    static RENDER_SCRATCH: RefCell<RenderScratch> = RefCell::new(RenderScratch::default());
    static ENTITY_LOOKUP: RefCell<EntityLookup> = RefCell::new(EntityLookup::default());
}

struct StaticPropPlacement {
    mesh_id: usize,
    matrix: Matrix,
    color_offset: u32,
}

struct DeformedProp {
    vertices: Vec<Vertex>,
    indices: Vec<u32>,
    bounds: Bounds,
    shader: i32,
}

pub struct Map {
    pub bsp: World,
    accel: WorldAccel,
    mesh: Option<Mesh>,
    shaders: Vec<i32>,
    bsp_shader_canon: Vec<u32>,
    lightmap_atlas: Option<wgpu::BindGroup>,
    lightmap_layout: Option<LightmapAtlasLayout>,
    face_uses_atlas: Vec<bool>,
    terrain_uses_atlas: Vec<bool>,
    terrain_cull: Vec<TerrainCullBlock>,
    inline_model_bounds: Vec<Option<Bounds>>,
    maps: Vec<Option<wgpu::BindGroup>>,
    static_meshes: StaticMeshCache,
    prop_surfaces: Vec<PropSurfaceMeta>,
    static_prop_hot: Vec<StaticPropHot>,
    static_props: Vec<StaticPropPlacement>,
    deformed_props: Vec<DeformedProp>,
    prop_colors: Option<PropColors>,
    kinds: Vec<crate::sky::SurfaceKind>,
    skybox_mesh: Option<Mesh>,
    skies: Vec<Sky>,
    sky_for_shader: Vec<u32>,
    portals: Vec<bool>,
}
struct SkyClouds {
    parms: crate::sky::SkyParms,
    shader: i32,
    mesh: Option<(Mesh, u32)>,
}
struct Sky {
    faces: [Option<i32>; 6],
    clouds: Option<SkyClouds>,
}
#[derive(Clone, Copy)]
pub struct SpriteModel {
    pub shader: i32,
    pub half_size: [f32; 2],
    pub mode: assets::SpriteGen,
}
struct Sprite {
    shader_time: f32,
    renderfx: i32,
    model: SpriteModel,
    origin: V3,
    axis: [V3; 3],
    scale: f32,
    color: [u8; 4],
}
struct Swipe {
    time: f32,
    life: f32,
    shader: i32,
    points: Vec<(V3, V3, f32)>,
}
struct SkinnedSubmission {
    mesh_id: usize,
    gpu: SkinnedMeshGpu,
    pass_start: u32,
    pass_end: u32,
    matrix: Matrix,
    world_bounds: Bounds,
    bone_offset: u32,
    bone_count: u32,
    morph_offset: u32,
    morph_count: u32,
    light_offset: u32,
    shader_rgba: [u8; 4],
    renderfx: i32,
    shader_time: f32,
}
#[derive(Default)]
pub struct Submission {
    polys: Vec<(i32, Range<u32>)>,
    poly_verts: Vec<Vertex>,
    terrain_marks: crate::marks::TerrainMarks,
    swipes: Vec<Swipe>,
    active_swipe: Option<Swipe>,
    entities: Vec<usize>,
    models: Vec<(crate::tiki::Batch, i32, [u8; 4])>,
    skinned_models: Vec<SkinnedSubmission>,
    skinned_passes: Vec<(u32, u32, i32)>,
    skinned_pass_scratch: Vec<(Range<u32>, i32)>,
    bones: Vec<GpuBone>,
    entity_lights: Vec<GpuEntityLighting>,
    morph_weights: Vec<f32>,
    sprites: Vec<Sprite>,
    lights: Vec<Light>,
    verts: usize,
}
impl Submission {
    pub fn clear(&mut self) {
        self.polys.clear();
        self.poly_verts.clear();
        self.terrain_marks.clear();
        self.swipes.clear();
        self.active_swipe = None;
        self.entities.clear();
        self.models.clear();
        self.skinned_models.clear();
        self.skinned_passes.clear();
        self.skinned_pass_scratch.clear();
        self.bones.clear();
        self.entity_lights.clear();
        self.morph_weights.clear();
        self.sprites.clear();
        self.lights.clear();
        self.verts = 0;
    }
}
enum SurfaceSource {
    World,
    Dynamic,
    InlineModel {
        matrix: Matrix,
    },
    StaticProp {
        mesh: Mesh,
        vertex_base: u32,
        matrix: Matrix,
        color_offset: u32,
    },
    Skinned {
        mesh: SkinnedMeshGpu,
        matrix: Matrix,
        morph_offset: u32,
        bone_offset: u32,
        light_offset: u32,
    },
}
struct Surface {
    shader_start: f32,
    range: Range<u32>,
    shader: i32,
    lm: LmSource,
    layer: Layer,
    source: SurfaceSource,
    cull_override: Option<CullMode>,
    force_polygon_offset: bool,
    blend_override: Option<Blend>,
    distance: f32,
}

fn build_bsp_shader_canon(kinds: &[crate::sky::SurfaceKind], shaders: &[i32]) -> Vec<u32> {
    let mut first_by_handle: HashMap<i32, u32> = HashMap::with_capacity(shaders.len());
    let mut canon = Vec::with_capacity(shaders.len());
    for (i, (&kind, &handle)) in kinds.iter().zip(shaders).enumerate() {
        if kind == crate::sky::SurfaceKind::OpaqueCandidate {
            let id = *first_by_handle.entry(handle).or_insert(i as u32);
            canon.push(id);
        } else {
            canon.push(i as u32);
        }
    }
    canon
}

fn build_prop_surface_entries<'a>(
    use_mega: bool,
    meshes: impl IntoIterator<Item = (bool, u32, &'a [StaticSurface])>,
) -> (Vec<PropSurfaceMeta>, Vec<Range<u32>>) {
    let mut surfaces = Vec::new();
    let mut mesh_ranges = Vec::new();
    for (mesh_id, (has_fallback_gpu, vertex_base, mesh_surfs)) in meshes.into_iter().enumerate() {
        let start = surfaces.len() as u32;
        if use_mega || has_fallback_gpu {
            for surf in mesh_surfs {
                let range = if use_mega {
                    &surf.mega_indices
                } else {
                    &surf.indices
                };
                if !range.is_empty() {
                    surfaces.push(PropSurfaceMeta {
                        mesh_id: mesh_id as u32,
                        shader: surf.shader,
                        indices: range.clone(),
                        vertex_base: if use_mega { vertex_base } else { 0 },
                        bounds: surf.bounds,
                    });
                }
            }
        }
        let end = surfaces.len() as u32;
        mesh_ranges.push(start..end);
    }
    (surfaces, mesh_ranges)
}

fn build_prop_surface_table(
    static_meshes: &StaticMeshCache,
) -> (Vec<PropSurfaceMeta>, Vec<Range<u32>>) {
    let use_mega = static_meshes.mega_mesh().is_some();
    build_prop_surface_entries(
        use_mega,
        static_meshes
            .meshes()
            .iter()
            .map(|m| (m.gpu.is_some(), m.vertex_base, m.surfaces.as_slice())),
    )
}

fn build_static_prop_hot(
    static_props: &[StaticPropPlacement],
    prop_bounds: &[Bounds],
    mesh_surf_ranges: &[Range<u32>],
) -> Vec<StaticPropHot> {
    static_props
        .iter()
        .zip(prop_bounds)
        .map(|(p, b)| {
            let range = mesh_surf_ranges
                .get(p.mesh_id)
                .cloned()
                .unwrap_or(0..0);
            StaticPropHot {
                surf_start: range.start,
                surf_end: range.end,
                center: [
                    (b.0[0] + b.1[0]) * 0.5,
                    (b.0[1] + b.1[1]) * 0.5,
                    (b.0[2] + b.1[2]) * 0.5,
                ],
            }
        })
        .collect()
}

fn build_terrain_cull_blocks(
    terrain: &[crate::world::Face],
    kinds: &[crate::sky::SurfaceKind],
) -> Vec<TerrainCullBlock> {
    let block_count = terrain.len().div_ceil(4);
    let mut blocks = Vec::with_capacity(block_count);
    for chunk in terrain.chunks(4) {
        let mut cx = [f32::NAN; 4];
        let mut cy = [f32::NAN; 4];
        let mut cz = [f32::NAN; 4];
        let mut ex = [f32::NAN; 4];
        let mut ey = [f32::NAN; 4];
        let mut ez = [f32::NAN; 4];
        let mut valid_mask = 0u8;
        for (lane, f) in chunk.iter().enumerate() {
            let kind = kinds[f.shader];
            if kind != crate::sky::SurfaceKind::Hidden
                && (!f.indices.is_empty() || kind == crate::sky::SurfaceKind::Sky)
            {
                let b = f.bounds;
                cx[lane] = (b.0[0] + b.1[0]) * 0.5;
                cy[lane] = (b.0[1] + b.1[1]) * 0.5;
                cz[lane] = (b.0[2] + b.1[2]) * 0.5;
                ex[lane] = (b.1[0] - b.0[0]) * 0.5;
                ey[lane] = (b.1[1] - b.0[1]) * 0.5;
                ez[lane] = (b.1[2] - b.0[2]) * 0.5;
                valid_mask |= 1u8 << lane;
            }
        }
        blocks.push(TerrainCullBlock {
            cx,
            cy,
            cz,
            ex,
            ey,
            ez,
            valid_mask,
        });
    }
    blocks
}

fn build_inline_model_bounds(
    bsp: &World,
    kinds: &[crate::sky::SurfaceKind],
) -> Vec<Option<Bounds>> {
    bsp.models
        .iter()
        .map(|faces| {
            let mut mins = [f32::INFINITY; 3];
            let mut maxs = [f32::NEG_INFINITY; 3];
            let mut any = false;
            for fi in faces.clone() {
                let f = &bsp.faces[fi];
                if f.indices.is_empty() || kinds[f.shader] == crate::sky::SurfaceKind::Hidden {
                    continue;
                }
                any = true;
                for k in 0..3 {
                    mins[k] = mins[k].min(f.bounds.0[k]);
                    maxs[k] = maxs[k].max(f.bounds.1[k]);
                }
            }
            any.then_some(Bounds(mins, maxs))
        })
        .collect()
}

fn pack_skies(
    bsp_shader_count: usize,
    entries: impl IntoIterator<Item = (usize, Sky)>,
) -> (Vec<Sky>, Vec<u32>) {
    let mut skies = Vec::new();
    let mut sky_for_shader = vec![u32::MAX; bsp_shader_count];
    for (bsp_sh, sky) in entries {
        if bsp_sh < bsp_shader_count {
            let slot = skies.len() as u32;
            skies.push(sky);
            sky_for_shader[bsp_sh] = slot;
        }
    }
    (skies, sky_for_shader)
}

fn transform_point(m: Matrix, p: V3) -> V3 {
    [
        m[0][0] * p[0] + m[1][0] * p[1] + m[2][0] * p[2] + m[3][0],
        m[0][1] * p[0] + m[1][1] * p[1] + m[2][1] * p[2] + m[3][1],
        m[0][2] * p[0] + m[1][2] * p[1] + m[2][2] * p[2] + m[3][2],
    ]
}

/// Center-extent affine AABB transform (18 multiplies instead of 8-corner 72 multiplies),
/// mathematically identical to `tiki::transform_bounds`.
#[inline]
fn transform_bounds_fast(local: Bounds, m: Matrix) -> Bounds {
    if local.0[0] > local.1[0] || local.0[1] > local.1[1] || local.0[2] > local.1[2] {
        return local;
    }
    let cx = (local.0[0] + local.1[0]) * 0.5;
    let cy = (local.0[1] + local.1[1]) * 0.5;
    let cz = (local.0[2] + local.1[2]) * 0.5;
    let ex = (local.1[0] - local.0[0]) * 0.5;
    let ey = (local.1[1] - local.0[1]) * 0.5;
    let ez = (local.1[2] - local.0[2]) * 0.5;

    let wcx = m[0][0] * cx + m[1][0] * cy + m[2][0] * cz + m[3][0];
    let wcy = m[0][1] * cx + m[1][1] * cy + m[2][1] * cz + m[3][1];
    let wcz = m[0][2] * cx + m[1][2] * cy + m[2][2] * cz + m[3][2];

    let wex = m[0][0].abs() * ex + m[1][0].abs() * ey + m[2][0].abs() * ez;
    let wey = m[0][1].abs() * ex + m[1][1].abs() * ey + m[2][1].abs() * ez;
    let wez = m[0][2].abs() * ex + m[1][2].abs() * ey + m[2][2].abs() * ez;

    Bounds([wcx - wex, wcy - wey, wcz - wez], [wcx + wex, wcy + wey, wcz + wez])
}

fn translation_matrix(delta: V3) -> Matrix {
    [
        [1., 0., 0., 0.],
        [0., 1., 0., 0.],
        [0., 0., 1., 0.],
        [delta[0], delta[1], delta[2], 1.],
    ]
}

fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn normalize(v: V3) -> Option<V3> {
    let len_sq = dot(v, v);
    if len_sq.is_finite() && len_sq > 1e-12 {
        let inv = 1. / len_sq.sqrt();
        Some([v[0] * inv, v[1] * inv, v[2] * inv])
    } else {
        None
    }
}

#[inline]
fn classify_world_pass(r: &Renderer, shader: i32, blend_override: Option<Blend>) -> WorldPass {
    if blend_override.is_some_and(|b| b != Blend::OPAQUE)
        || (blend_override.is_none() && r.shader_meta(shader).transparent)
    {
        return WorldPass::Transparent;
    }
    let alpha_test = r
        .shader_stages(shader)
        .and_then(|st| st.first())
        .map_or(AlphaTest::None, |st| st.definition.test);
    if alpha_test == AlphaTest::None {
        WorldPass::SolidOpaque
    } else {
        WorldPass::AlphaTestOpaque
    }
}

#[inline]
fn eval_move_deform(deforms: &[Deform], seconds: f64) -> V3 {
    let mut delta = [0.0f32; 3];
    for deform in deforms {
        if let Deform::Move { dir, wave } = *deform {
            let scale = wave.eval(seconds);
            for k in 0..3 {
                delta[k] += dir[k] * scale;
            }
        }
    }
    delta
}

/// Non-negative squared Euclidean distance encoded as an order-preserving IEEE 754 `u32` key.
#[inline]
fn dist_sq_key(center: V3, eye: V3) -> u32 {
    let dx = center[0] - eye[0];
    let dy = center[1] - eye[1];
    let dz = center[2] - eye[2];
    (dx * dx + dy * dy + dz * dz).to_bits()
}

/// Non-negative squared Euclidean distance from an AABB center to `eye` as an order-preserving `u32`.
#[inline]
fn bounds_dist_sq_key(b: Bounds, eye: V3) -> u32 {
    let dx = (b.0[0] + b.1[0]) * 0.5 - eye[0];
    let dy = (b.0[1] + b.1[1]) * 0.5 - eye[1];
    let dz = (b.0[2] + b.1[2]) * 0.5 - eye[2];
    (dx * dx + dy * dy + dz * dz).to_bits()
}

fn is_builtin_white(path: &str) -> bool {
    path.eq_ignore_ascii_case("*white")
        || path.eq_ignore_ascii_case("$whiteimage")
        || path.eq_ignore_ascii_case("white")
}

/// Collect every `(orig_path, path_lower, do_picmip, mipmaps, clamp)` image request
/// that registering `shader_name` will perform, mirroring `Renderer::refresh_with`.
fn collect_shader_image_requests(
    r: &Renderer,
    shader_name: &str,
    out_variants: &mut HashSet<(String, bool, bool)>,
    out_clamps: &mut HashSet<PrewarmedTexKey>,
    out_orig_paths: &mut HashMap<String, String>,
) {
    let mut key = assets::shader_key(shader_name);
    if r.cached_shader(shader_name).is_some() {
        return;
    }
    if let Some(target) = r.shader_remaps.get(&key)
        && *target != key
    {
        key = target.clone();
    }
    let mut record =
        |owner: &str, img_path: &str, mipmaps: bool, allow_picmip: bool, clamp: bool| {
            if is_builtin_white(img_path) {
                return;
            }
            let path_lower = img_path.to_ascii_lowercase();
            let do_picmip = allow_picmip
                && r.picmip > 0
                && !should_skip_picmip(owner, img_path, false, !mipmaps);
            out_orig_paths
                .entry(path_lower.clone())
                .or_insert_with(|| img_path.to_owned());
            out_variants.insert((path_lower.clone(), do_picmip, mipmaps));
            out_clamps.insert((path_lower, do_picmip, mipmaps, clamp));
        };

    let Some(material) = r.materials.get(&key) else {
        record(shader_name, shader_name, true, true, false);
        return;
    };
    let mipmaps = !material.no_mipmaps;
    let allow_picmip = !material.no_picmip && !material.no_mipmaps;
    let mut defs = material.stages.clone();
    defs.retain(|d| !d.frames.is_empty());
    if defs.is_empty() {
        return;
    }
    for (si, def) in defs.iter().enumerate() {
        for (fi, frame_path) in def.frames.iter().enumerate() {
            let owner = if (si, fi) == (0, 0) {
                shader_name
            } else {
                frame_path.as_str()
            };
            record(owner, frame_path, mipmaps, allow_picmip, def.clamp);
        }
    }
}

fn prewarm_tcache(r: &mut Renderer, ri: &RefImport, cache_key: &WorldCacheKey) -> usize {
    let Some(tcache) = TcacheMmap::open(&cache_key.tcache_path, cache_key.config_hash) else {
        r.start_ent_texture_recording(cache_key.tcache_path.clone(), cache_key.config_hash, ri);
        return 0;
    };
    let max_dim = r.ui.gpu.max_texture();
    let mut uploaded = 0usize;
    for entry in &tcache.textures {
        if entry.tex_w == 0
            || entry.tex_h == 0
            || entry.tex_w > max_dim
            || entry.tex_h > max_dim
            || entry.mip_count == 0
        {
            continue;
        }
        let Some(mip_bytes) = tcache.texture_mip_bytes(entry) else {
            continue;
        };
        let tex_key: PrewarmedTexKey = (
            entry.key.clone(),
            entry.picmip_applied,
            entry.mipmaps,
            entry.clamp,
        );
        if r.prewarmed_textures.contains_key(&tex_key) {
            continue;
        }
        let pic = r.ui.gpu.picture_precomputed_mips(
            entry.tex_w,
            entry.tex_h,
            entry.clamp,
            entry.mip_count,
        );
        r.ui.gpu
            .write_picture_mip_chain(&pic, mip_bytes, &entry.mip_offsets);
        r.prewarmed_textures.insert(
            tex_key,
            PrewarmedTexture {
                groups: pic.groups,
                logical_w: entry.logical_w,
                logical_h: entry.logical_h,
                bytes: pic.bytes,
                claimed: false,
            },
        );
        uploaded += 1;
    }
    for missing in &tcache.missing_images {
        r.prewarmed_missing.insert(missing.clone());
    }
    uploaded
}

fn load_world_from_mcache(
    r: &mut Renderer,
    ri: &RefImport,
    path: &str,
    external: *const u8,
    mcache: McacheMmap,
    cache_key: WorldCacheKey,
    load_start: std::time::Instant,
) -> Result<(), &'static str> {
    let timing = r.timing;
    let device = r.ui.gpu.device.clone();

    let mut bsp = mcache.build_world().ok_or("invalid mcache world")?;
    if !external.is_null() && !bsp.vis.is_empty() {
        let len = bsp.vis.len();
        bsp.vis
            .copy_from_slice(unsafe { std::slice::from_raw_parts(external, len) });
    }

    // Determine exact (path_lower, do_picmip, mipmaps, clamp) GPU uploads needed from .mcache.
    let mut needed_variants: HashSet<(String, bool, bool)> = HashSet::new();
    let mut needed_clamps: HashSet<PrewarmedTexKey> = HashSet::new();
    let mut orig_paths: HashMap<String, String> = HashMap::new();

    for cmesh in &mcache.meta.static_meshes {
        for surf in &cmesh.surfaces {
            if let Some(sh) = &surf.shader_name {
                collect_shader_image_requests(
                    r,
                    sh,
                    &mut needed_variants,
                    &mut needed_clamps,
                    &mut orig_paths,
                );
            }
        }
    }
    for dp in &mcache.meta.deformed_props {
        collect_shader_image_requests(
            r,
            &dp.shader_name,
            &mut needed_variants,
            &mut needed_clamps,
            &mut orig_paths,
        );
    }
    for sky in &mcache.meta.skies {
        for fp in sky.farbox_paths.iter().flatten() {
            let lower = fp.to_ascii_lowercase();
            needed_variants.insert((lower.clone(), false, true));
            needed_clamps.insert((lower, false, true, true));
        }
        if let Some((_, sh)) = &sky.clouds {
            collect_shader_image_requests(
                r,
                sh,
                &mut needed_variants,
                &mut needed_clamps,
                &mut orig_paths,
            );
        }
    }
    for (i, name) in mcache.meta.shaders.iter().enumerate() {
        if mcache.meta.kinds[i] == crate::sky::SurfaceKind::OpaqueCandidate
            || (mcache.meta.kinds[i] == crate::sky::SurfaceKind::Sky
                && r.materials
                    .get(&assets::shader_key(name))
                    .is_some_and(|m| !m.stages.is_empty()))
        {
            collect_shader_image_requests(
                r,
                name,
                &mut needed_variants,
                &mut needed_clamps,
                &mut orig_paths,
            );
        }
    }

    // Index cached texture entries for O(1) lookup and upload straight from mmap.
    let mut tex_by_variant: HashMap<(&str, bool, bool), usize> =
        HashMap::with_capacity(mcache.meta.textures.len());
    for (idx, t) in mcache.meta.textures.iter().enumerate() {
        tex_by_variant.insert((t.key.as_str(), t.picmip_applied, t.mipmaps), idx);
    }
    let max_dim = r.ui.gpu.max_texture();
    let mut uploaded_world_textures = 0usize;
    for key in needed_clamps {
        let Some(&idx) = tex_by_variant.get(&(key.0.as_str(), key.1, key.2)) else {
            continue;
        };
        let entry = &mcache.meta.textures[idx];
        if entry.tex_w == 0
            || entry.tex_h == 0
            || entry.tex_w > max_dim
            || entry.tex_h > max_dim
            || entry.mip_count == 0
        {
            continue;
        }
        let Some(mip_bytes) = mcache.texture_mip_bytes(entry) else {
            continue;
        };
        let pic =
            r.ui.gpu
                .picture_precomputed_mips(entry.tex_w, entry.tex_h, key.3, entry.mip_count);
        r.ui.gpu
            .write_picture_mip_chain(&pic, mip_bytes, &entry.mip_offsets);
        r.prewarmed_textures.insert(
            key,
            PrewarmedTexture {
                groups: pic.groups,
                logical_w: entry.logical_w,
                logical_h: entry.logical_h,
                bytes: pic.bytes,
                claimed: false,
            },
        );
        uploaded_world_textures += 1;
    }
    for missing in &mcache.meta.missing_images {
        r.prewarmed_missing.insert(missing.clone());
    }

    // Static prop meshes + placements + deformed props + baked colors directly from mmap.
    let mut static_meshes = StaticMeshCache::new();
    for cmesh in &mcache.meta.static_meshes {
        let vs = mcache
            .static_mesh_vertices(cmesh)
            .ok_or("invalid mcache prop verts")?;
        let idxs = mcache
            .static_mesh_indices(cmesh)
            .ok_or("invalid mcache prop indices")?;
        let surfaces: Vec<StaticSurface> = cmesh
            .surfaces
            .iter()
            .map(|s| {
                let handle = match &s.shader_name {
                    Some(name) => r.shader(ri, name),
                    None => s.override_handle,
                };
                StaticSurface {
                    indices: s.indices.clone(),
                    mega_indices: 0..0,
                    bounds: s.bounds,
                    shader: handle,
                }
            })
            .collect();
        static_meshes.push_prebuilt(
            cmesh.model_key.clone(),
            StaticMesh {
                gpu: None,
                vertices: vs.into_owned(),
                indices: idxs.into_owned(),
                vertex_count: cmesh.vertex_count as usize,
                vertex_base: 0,
                bounds: cmesh.bounds,
                surfaces,
            },
        );
    }
    static_meshes.build_mega_mesh(&device);
    static_meshes.drop_cpu_geometry();
    let prop_colors_slice = mcache.prop_colors().ok_or("invalid mcache prop colors")?;
    let prop_colors = PropColors::new(&device, &prop_colors_slice);
    let mut static_props = Vec::with_capacity(mcache.meta.static_props.len());
    let mut prop_bounds = Vec::with_capacity(mcache.meta.static_props.len());
    for p in &mcache.meta.static_props {
        static_props.push(StaticPropPlacement {
            mesh_id: p.mesh_id as usize,
            matrix: p.matrix,
            color_offset: p.color_offset,
        });
        prop_bounds.push(p.world_bounds);
    }
    let mut deformed_props = Vec::with_capacity(mcache.meta.deformed_props.len());
    for dp in &mcache.meta.deformed_props {
        let vs = mcache
            .deformed_prop_vertices(dp)
            .ok_or("invalid mcache deformed verts")?;
        let idxs = mcache
            .deformed_prop_indices(dp)
            .ok_or("invalid mcache deformed indices")?;
        let shader = r.shader(ri, &dp.shader_name);
        deformed_props.push(DeformedProp {
            vertices: vs.into_owned(),
            indices: idxs.into_owned(),
            bounds: dp.bounds,
            shader,
        });
    }

    // Reconstruct skies & BSP shader handles from prewarmed mmap textures.
    let mut sky_entries = Vec::with_capacity(mcache.meta.skies.len());
    for sky in &mcache.meta.skies {
        let mut faces = [None; 6];
        for (out, fp_opt) in faces.iter_mut().zip(&sky.farbox_paths) {
            let Some(fp) = fp_opt else { continue };
            let key: PrewarmedTexKey = (fp.to_ascii_lowercase(), false, true, true);
            if let Some(pw) = r.prewarmed_textures.get_mut(&key) {
                let bytes = if pw.claimed {
                    0
                } else {
                    pw.claimed = true;
                    pw.bytes
                };
                let groups = pw.groups.clone();
                let logical_size = (pw.logical_w, pw.logical_h);
                *out = r
                    .ui
                    .store_prewarmed_group(fp, logical_size, groups, bytes, None);
            }
        }
        let clouds = sky.clouds.as_ref().map(|(parms, sh_name)| {
            let (vs, idxs) = crate::sky::static_cloud_layer(parms);
            let cloud_mesh = Mesh::new(&device, &vs, &idxs).map(|m| (m, idxs.len() as u32));
            SkyClouds {
                parms: parms.clone(),
                shader: r.shader(ri, sh_name),
                mesh: cloud_mesh,
            }
        });
        sky_entries.push((sky.bsp_shader_idx as usize, Sky { faces, clouds }));
    }
    let (skies, sky_for_shader) = pack_skies(bsp.shaders.len(), sky_entries);
    let skybox_mesh = (!skies.is_empty())
        .then(|| {
            let (vs, idxs) = crate::sky::static_skybox();
            Mesh::new(&device, &vs, &idxs)
        })
        .flatten();
    let kinds = mcache.meta.kinds.clone();
    let portals = mcache.meta.portals.clone();
    let shaders: Vec<i32> = bsp
        .shaders
        .iter()
        .enumerate()
        .map(|(i, name)| match kinds[i] {
            crate::sky::SurfaceKind::Hidden => 0,
            crate::sky::SurfaceKind::Sky => {
                let sky_slot = sky_for_shader[i];
                if sky_slot != u32::MAX
                    && let Some(clouds) = skies[sky_slot as usize].clouds.as_ref()
                {
                    clouds.shader
                } else if r
                    .materials
                    .get(&assets::shader_key(name))
                    .is_some_and(|m| !m.stages.is_empty())
                {
                    r.shader(ri, name)
                } else {
                    0
                }
            }
            crate::sky::SurfaceKind::OpaqueCandidate => r.shader(ri, name),
        })
        .collect();

    // Pack lightmaps into a single 2D padded atlas (falling back only where required)
    // and upload world geometry with atlas-remapped UVs while leaving `bsp.vertices` untouched.
    let lm_count = mcache.meta.lm_count as usize;
    let lm_build = build_lightmaps_and_world_mesh(r, &bsp, &kinds, &shaders, lm_count, |page| {
        mcache.lightmap_rgba_page(page)
    })?;

    // Unmap .mcache cleanly before pre-warming companion .tcache.
    drop(mcache);
    r.prewarmed_textures.clear();
    r.prewarmed_missing.clear();
    let ent_prewarmed = prewarm_tcache(r, ri, &cache_key);

    let deformed_bounds: Vec<Bounds> = deformed_props.iter().map(|dp| dp.bounds).collect();
    let accel = WorldAccel::build_with_kinds(&bsp, Some(&kinds), &prop_bounds, &deformed_bounds);
    let bsp_shader_canon = build_bsp_shader_canon(&kinds, &shaders);
    let (prop_surfaces, mesh_surf_ranges) = build_prop_surface_table(&static_meshes);
    let static_prop_hot = build_static_prop_hot(&static_props, &prop_bounds, &mesh_surf_ranges);
    let terrain_cull = build_terrain_cull_blocks(&bsp.terrain, &kinds);
    let inline_model_bounds = build_inline_model_bounds(&bsp, &kinds);

    r.map = Some(Map {
        accel,
        static_meshes,
        prop_surfaces,
        static_prop_hot,
        static_props,
        deformed_props,
        prop_colors,
        kinds,
        skybox_mesh,
        skies,
        sky_for_shader,
        portals,
        bsp,
        mesh: lm_build.mesh,
        shaders,
        bsp_shader_canon,
        lightmap_atlas: lm_build.atlas,
        lightmap_layout: lm_build.layout,
        face_uses_atlas: lm_build.face_uses_atlas,
        terrain_uses_atlas: lm_build.terrain_uses_atlas,
        terrain_cull,
        inline_model_bounds,
        maps: lm_build.maps,
    });
    r.awaiting_first_3d_frame = true;

    if timing {
        let elapsed = load_start.elapsed();
        crate::emit_timing(
            "wgpu_world_cache_hit",
            elapsed,
            &format!(
                "{path} (textures={uploaded_world_textures}, lightmaps={lm_count}, ent_prewarmed={ent_prewarmed})"
            ),
        );
        crate::emit_timing("wgpu_load_world", elapsed, &format!("{path} (cache_hit=1)"));
    }
    Ok(())
}

pub extern "C" fn LoadWorld(path: *const c_char) {
    guard_void(|| {
        let path = assets::name(path);
        let ri = IMPORTS.get();
        let load_start = std::time::Instant::now();
        crate::tiki::invalidate_pose_cache();
        RENDER_SCRATCH.with(|cell| cell.borrow_mut().reset_map());

        struct ColdPrepConfig {
            timing: bool,
            shader_db_key16: [u8; 16],
            picmip: u32,
            image_options: assets::ImageOptions,
            max_tex: u32,
            cache_root: Option<PathBuf>,
            pak_manifest: String,
            precomputed_key: Option<WorldCacheKey>,
            external: *const u8,
        }
        enum Phase1Outcome {
            NoRenderer,
            Done(Result<(), &'static str>),
            Continue(Box<ColdPrepConfig>),
        }

        let phase1 = with(|r| {
            let timing = r.timing;
            r.map = None;
            r.submission.clear();
            r.awaiting_first_3d_frame = false;
            r.first_3d_scene_start = None;
            r.clear_ent_texture_cache_state();
            let external = std::mem::replace(&mut r.pending_vis, ptr::null());
            let cache_root = crate::cache::cache_dir(&ri);
            r.cache_max_bytes = crate::cache::cache_max_bytes(&ri);
            let pak_manifest = crate::cache::cvar_string(&ri, c"fs_pak_manifest_hash");
            let max_tex = r.ui.gpu.max_texture();

            // Fast warm probe without reading/decompressing the 20-50 MB BSP when
            // fs_pak_manifest_hash is available (never invokes engine.register).
            let mut precomputed_key: Option<WorldCacheKey> = None;
            if let Some(root) = &cache_root
                && !pak_manifest.is_empty()
                && let Some(bsp_len) = assets::file_len(&ri, &path)
            {
                let cfg = WorldCacheConfig::from_engine(
                    &ri,
                    &path,
                    bsp_len,
                    None,
                    r.shader_db_key16,
                    r.picmip,
                    r.image_options,
                    max_tex,
                );
                let key = cfg.paths(root);
                if let Some(mcache) = McacheMmap::open(&key.mcache_path, key.config_hash) {
                    let was_batching = r.ui.gpu.is_upload_batch_active();
                    r.ui.gpu.begin_upload_batch();
                    let outcome = load_world_from_mcache(
                        r, &ri, &path, external, mcache, key, load_start,
                    );
                    if !was_batching {
                        r.ui.gpu.end_upload_batch();
                    } else if outcome.is_err() {
                        r.ui.gpu.flush_upload_batch();
                    }
                    return Some(Phase1Outcome::Done(outcome));
                }
                precomputed_key = Some(key);
            }

            Some(Phase1Outcome::Continue(Box::new(ColdPrepConfig {
                timing,
                shader_db_key16: r.shader_db_key16,
                picmip: r.picmip,
                image_options: r.image_options,
                max_tex,
                cache_root,
                pak_manifest,
                precomputed_key,
                external,
            })))
        })
        .unwrap_or(Phase1Outcome::NoRenderer);

        let cfg = match phase1 {
            Phase1Outcome::NoRenderer => return,
            Phase1Outcome::Done(outcome) => {
                if let Err(error) = outcome {
                    crate::log(&format!("Loading {path} failed: {error}\n"));
                    if let Some(drop_client) = ri.Error {
                        unsafe {
                            drop_client(1, c"wgpu: could not load BSP (see console)".as_ptr())
                        };
                    }
                }
                return;
            }
            Phase1Outcome::Continue(cfg) => cfg,
        };

        // Phase 2 (OUTSIDE `with()`): parse BSP and register/bake static prop TIKIs while
        // `STATE` is unborrowed so `TIKI_RegisterTikiFlags -> UI_LoadResource -> SCR_UpdateScreen`
        // can re-entrantly draw loading screens and call `LoadFont` without borrow conflicts.
        struct ColdWorldData {
            bsp: Box<World>,
            static_models: StaticModelsOwned,
            cache_key: Option<WorldCacheKey>,
            loose_tracker: Option<LooseTracker>,
            raw_meshes: Vec<(String, RawBatch)>,
            placement_mesh_ids: Vec<Option<usize>>,
            props_start: std::time::Instant,
        }
        enum Phase2Data {
            WarmHit(Box<McacheMmap>, WorldCacheKey),
            Cold(Box<ColdWorldData>),
        }
        let external = cfg.external;
        let phase2: Result<Phase2Data, &'static str> = (|| {
            let mut precomputed_key = cfg.precomputed_key;
            let parse_start = std::time::Instant::now();
            enum BspLoadOutcome {
                WarmHit(Box<McacheMmap>, WorldCacheKey),
                Parsed(Box<World>, StaticModelsOwned, Option<WorldCacheKey>),
            }
            let bsp_outcome = assets::with_file(&ri, &path, |bytes| {
                let bsp_len = bytes.len() as u64;
                let cache_key = if let Some(existing) = precomputed_key.take() {
                    Some(existing)
                } else if let Some(root) = &cfg.cache_root {
                    let bsp_hash = if cfg.pak_manifest.is_empty() {
                        Some(*blake3::hash(bytes).as_bytes())
                    } else {
                        None
                    };
                    let wcfg = WorldCacheConfig::from_engine(
                        &ri,
                        &path,
                        bsp_len,
                        bsp_hash,
                        cfg.shader_db_key16,
                        cfg.picmip,
                        cfg.image_options,
                        cfg.max_tex,
                    );
                    let key = wcfg.paths(root);
                    if let Some(mcache) = McacheMmap::open(&key.mcache_path, key.config_hash) {
                        return Ok(BspLoadOutcome::WarmHit(Box::new(mcache), key));
                    }
                    Some(key)
                } else {
                    None
                };
                let bsp = World::parse(bytes)?;
                let static_models = StaticModelsOwned::parse(bytes)?;
                Ok(BspLoadOutcome::Parsed(
                    Box::new(bsp),
                    static_models,
                    cache_key,
                ))
            })
            .ok_or("could not read BSP")??;

            let (mut bsp, static_models, cache_key) = match bsp_outcome {
                BspLoadOutcome::WarmHit(mcache, key) => {
                    return Ok(Phase2Data::WarmHit(mcache, key));
                }
                BspLoadOutcome::Parsed(bsp, static_models, key) => (bsp, static_models, key),
            };

            // CM_VisibilityPointer supplies the current map's row data, without
            // a header. The validated BSP header supplies its length.
            if !external.is_null() && !bsp.vis.is_empty() {
                let len = bsp.vis.len();
                bsp.vis
                    .copy_from_slice(unsafe { std::slice::from_raw_parts(external, len) });
            }
            if cfg.timing {
                crate::emit_timing(
                    "wgpu_bsp_parse",
                    parse_start.elapsed(),
                    &format!(
                        "{} faces, {} terrain, {} shaders",
                        bsp.faces.len(),
                        bsp.terrain.len(),
                        bsp.shaders.len()
                    ),
                );
            }

            let mut loose_tracker = cache_key
                .as_ref()
                .map(|_| LooseTracker::new(&SearchDirs::from_engine(&ri)));
            if let Some(tracker) = loose_tracker.as_mut() {
                tracker.record_asset(&path);
            }

            // Step 1: Bake unique static prop TIKIs on main thread outside `with()`.
            let props_start = std::time::Instant::now();
            let engine = unsafe { Engine::new(&ri) };
            let mut raw_mesh_by_key: HashMap<String, Option<usize>> = HashMap::new();
            let mut raw_meshes: Vec<(String, RawBatch)> = Vec::new();
            let mut placement_mesh_ids: Vec<Option<usize>> =
                Vec::with_capacity(static_models.placements.len());
            for p in &static_models.placements {
                let model_str = p.model.to_string_lossy();
                let model_key = model_str.to_ascii_lowercase();
                if let Some(&cached_id) = raw_mesh_by_key.get(&model_key) {
                    placement_mesh_ids.push(cached_id);
                    continue;
                }
                if let Some(tracker) = loose_tracker.as_mut() {
                    tracker.record_asset(&model_str);
                }
                let built = engine
                    .register(&p.model, false)
                    .and_then(|t| engine.bake_local_raw(t).ok())
                    .map(|batch| {
                        let id = raw_meshes.len();
                        raw_meshes.push((model_key.clone(), batch));
                        id
                    });
                if built.is_none() {
                    crate::log(&format!("wgpu static {:?}: missing static TIKI\n", p.model));
                }
                raw_mesh_by_key.insert(model_key, built);
                placement_mesh_ids.push(built);
            }

            Ok(Phase2Data::Cold(Box::new(ColdWorldData {
                bsp,
                static_models,
                cache_key,
                loose_tracker,
                raw_meshes,
                placement_mesh_ids,
                props_start,
            })))
        })();

        // Phase 3 (inside `with()`): decode/upload textures, props, lightmap atlas, WorldAccel.
        let result = match phase2 {
            Err(err) => Some(Err(err)),
            Ok(data) => with(|r| {
                let timing = r.timing;
                let max_tex = r.ui.gpu.max_texture();
                let was_batching = r.ui.gpu.is_upload_batch_active();
                r.ui.gpu.begin_upload_batch();
                let outcome = match data {
                    Phase2Data::WarmHit(mcache, key) => load_world_from_mcache(
                        r,
                        &ri,
                        &path,
                        external,
                        *mcache,
                        key,
                        load_start,
                    ),
                    Phase2Data::Cold(cold) => (|| -> Result<(), &'static str> {
                        let ColdWorldData {
                            mut bsp,
                            static_models,
                            cache_key,
                            mut loose_tracker,
                            raw_meshes,
                            placement_mesh_ids,
                            props_start,
                        } = *cold;
                        // Step 2: Classify BSP shaders & collect ALL unique image requests across
                        // static props, skybox faces, and BSP shaders.
                let shaders_start = std::time::Instant::now();
                let mut kinds = Vec::with_capacity(bsp.shaders.len());
                let mut portals = Vec::with_capacity(bsp.shaders.len());
                let mut sky_has_stages = Vec::with_capacity(bsp.shaders.len());
                let mut sky_specs: Vec<(usize, crate::sky::SkyParms, bool, String)> = Vec::new();

                for (index, (name, &flags)) in bsp.shaders.iter().zip(&bsp.shader_flags).enumerate()
                {
                    let (kind, portal_sky, has_stages, sky_parms) = {
                        let mat = r.materials.get(&assets::shader_key(name));
                        let kind = mat.as_deref().map_or_else(
                            || crate::sky::SkyShader::default().surface_kind(flags),
                            |m| m.sky.surface_kind(flags),
                        );
                        let portal_sky = mat.as_deref().is_some_and(|m| m.sky.portal_sky);
                        let has_stages = mat.as_deref().is_some_and(|m| !m.stages.is_empty());
                        let sky_parms = (kind == crate::sky::SurfaceKind::Sky)
                            .then(|| mat.as_deref().and_then(|m| m.sky.parms.clone()))
                            .flatten();
                        (kind, portal_sky, has_stages, sky_parms)
                    };
                    kinds.push(kind);
                    portals.push(portal_sky);
                    sky_has_stages.push(has_stages);
                    if kind == crate::sky::SurfaceKind::Sky
                        && let Some(parms) = sky_parms
                    {
                        sky_specs.push((index, parms, has_stages, name.clone()));
                    }
                }

                let mut needed_variants: HashSet<(String, bool, bool)> = HashSet::new();
                let mut needed_clamps: HashSet<PrewarmedTexKey> = HashSet::new();
                let mut orig_paths: HashMap<String, String> = HashMap::new();

                for (_, batch) in &raw_meshes {
                    for surf in &batch.surfaces {
                        if let Some(sh) = &surf.shader_name {
                            collect_shader_image_requests(
                                r,
                                sh,
                                &mut needed_variants,
                                &mut needed_clamps,
                                &mut orig_paths,
                            );
                        }
                    }
                }
                for (_, parms, has_stages, name) in &sky_specs {
                    if let Some(base) = &parms.farbox {
                        for face_path in crate::sky::box_images(base) {
                            let lower = face_path.to_ascii_lowercase();
                            orig_paths.entry(lower.clone()).or_insert(face_path);
                            needed_variants.insert((lower.clone(), false, true));
                            needed_clamps.insert((lower, false, true, true));
                        }
                    }
                    if *has_stages {
                        collect_shader_image_requests(
                            r,
                            name,
                            &mut needed_variants,
                            &mut needed_clamps,
                            &mut orig_paths,
                        );
                    }
                }
                for (i, name) in bsp.shaders.iter().enumerate() {
                    match kinds[i] {
                        crate::sky::SurfaceKind::Hidden => {}
                        crate::sky::SurfaceKind::Sky => {
                            if sky_has_stages[i] {
                                collect_shader_image_requests(
                                    r,
                                    name,
                                    &mut needed_variants,
                                    &mut needed_clamps,
                                    &mut orig_paths,
                                );
                            }
                        }
                        crate::sky::SurfaceKind::OpaqueCandidate => {
                            collect_shader_image_requests(
                                r,
                                name,
                                &mut needed_variants,
                                &mut needed_clamps,
                                &mut orig_paths,
                            );
                        }
                    }
                }

                // Step 3: Read raw compressed image bytes once per unique path on main thread.
                let mut raw_images: Vec<(String, assets::RawImageBytes)> =
                    Vec::with_capacity(orig_paths.len());
                let mut missing_images: Vec<String> = Vec::new();
                for (lower, orig) in &orig_paths {
                    if let Some(raw) = assets::read_image_raw(&ri, orig, r.image_options) {
                        if let Some(tracker) = loose_tracker.as_mut() {
                            tracker.record_asset(&raw.qpath);
                        }
                        raw_images.push((lower.clone(), raw));
                    } else {
                        missing_images.push(lower.clone());
                    }
                }
                missing_images.sort_unstable();

                // Step 4: Decode all JPEG/TGA/DDS images in parallel across all CPU cores!
                let decoded_base: HashMap<String, image::RgbaImage> = raw_images
                    .into_par_iter()
                    .filter_map(|(lower, raw)| {
                        let img = assets::decode_raw_image(raw.bytes, raw.format)?;
                        Some((lower, img))
                    })
                    .collect();

                // Step 5: Apply r_picmip + generate full CPU alpha-weighted mip chains
                // in parallel across all CPU cores!
                let picmip = r.picmip;
                let variant_list: Vec<(String, bool, bool)> = needed_variants.into_iter().collect();
                let decoded_chains_vec: Vec<CachedTextureInput> = variant_list
                    .into_par_iter()
                    .filter_map(|(lower, do_picmip, mipmaps)| {
                        let img = decoded_base.get(&lower)?;
                        let logical_size = img.dimensions();
                        let processed;
                        let src_img = if do_picmip && picmip > 0 {
                            processed = apply_picmip(img.clone(), picmip);
                            &processed
                        } else {
                            img
                        };
                        let (tw, th) = src_img.dimensions();
                        if tw == 0 || th == 0 || tw > max_tex || th > max_tex {
                            return None;
                        }
                        let chain =
                            crate::mipgen::generate_cpu_chain(src_img.as_raw(), tw, th, mipmaps)?;
                        Some(CachedTextureInput {
                            key: lower,
                            picmip_applied: do_picmip,
                            mipmaps,
                            logical_w: logical_size.0,
                            logical_h: logical_size.1,
                            chain: Arc::new(chain),
                        })
                    })
                    .collect();
                drop(decoded_base);

                let mut chain_index: HashMap<(&str, bool, bool), usize> =
                    HashMap::with_capacity(decoded_chains_vec.len());
                for (idx, item) in decoded_chains_vec.iter().enumerate() {
                    chain_index.insert((item.key.as_str(), item.picmip_applied, item.mipmaps), idx);
                }

                // Upload all precomputed CPU mip chains directly via queue.write_texture
                // (ZERO GPU mipgen render passes!).
                for key in needed_clamps {
                    let Some(&idx) = chain_index.get(&(key.0.as_str(), key.1, key.2)) else {
                        continue;
                    };
                    let item = &decoded_chains_vec[idx];
                    let pic = r.ui.gpu.picture_precomputed_mips(
                        item.chain.width,
                        item.chain.height,
                        key.3,
                        item.chain.mip_count,
                    );
                    r.ui.gpu.write_picture_mip_chain(
                        &pic,
                        &item.chain.data,
                        &item.chain.mip_offsets,
                    );
                    r.prewarmed_textures.insert(
                        key,
                        PrewarmedTexture {
                            groups: pic.groups,
                            logical_w: item.logical_w,
                            logical_h: item.logical_h,
                            bytes: pic.bytes,
                            claimed: false,
                        },
                    );
                }
                for m in &missing_images {
                    r.prewarmed_missing.insert(m.clone());
                }

                // Step 6: Finish static props — resolve shaders (0.001 ms prewarmed hits),
                // upload static meshes, and parallel-shift baked vertex colors!
                let device = r.ui.gpu.device.clone();
                let mut static_meshes = StaticMeshCache::new();
                let mut cached_mesh_inputs: Vec<CachedStaticMeshInput> =
                    Vec::with_capacity(raw_meshes.len());
                let mut mesh_surface_shader_names: Vec<Vec<Option<String>>> =
                    Vec::with_capacity(raw_meshes.len());

                for (model_key, batch) in raw_meshes {
                    let vertex_count = batch.vertices.len();
                    let mut surfaces = Vec::with_capacity(batch.surfaces.len());
                    let mut cached_surfs = Vec::with_capacity(batch.surfaces.len());
                    let mut surf_names = Vec::with_capacity(batch.surfaces.len());
                    for s in batch.surfaces {
                        let handle = match &s.shader_name {
                            Some(sh) => r.shader(&ri, sh),
                            None => s.override_handle,
                        };
                        surfaces.push(StaticSurface {
                            indices: s.indices.clone(),
                            mega_indices: 0..0,
                            bounds: s.bounds,
                            shader: handle,
                        });
                        cached_surfs.push(CachedStaticSurface {
                            indices: s.indices,
                            bounds: s.bounds,
                            shader_name: s.shader_name.clone(),
                            override_handle: s.override_handle,
                        });
                        surf_names.push(s.shader_name);
                    }
                    if cache_key.is_some() {
                        cached_mesh_inputs.push(CachedStaticMeshInput {
                            model_key: model_key.clone(),
                            vertex_count: vertex_count as u32,
                            bounds: batch.bounds,
                            vertices: batch.vertices.clone(),
                            indices: batch.indices.clone(),
                            surfaces: cached_surfs,
                        });
                    }
                    mesh_surface_shader_names.push(surf_names);
                    static_meshes.push_prebuilt(
                        model_key,
                        StaticMesh {
                            gpu: None,
                            vertices: batch.vertices,
                            indices: batch.indices,
                            vertex_count,
                            vertex_base: 0,
                            bounds: batch.bounds,
                            surfaces,
                        },
                    );
                }
                static_meshes.build_mega_mesh(&device);

                // Prepare parallel baked color shifting for valid placements.
                let mut valid_placements: Vec<(usize, usize)> =
                    Vec::with_capacity(static_models.placements.len());
                let mut color_jobs: Vec<(Option<&[u8]>, usize)> =
                    Vec::with_capacity(static_models.placements.len());
                let has_mega = static_meshes.mega_mesh().is_some();
                for (pi, mesh_opt) in placement_mesh_ids.iter().enumerate() {
                    let Some(mesh_id) = *mesh_opt else {
                        continue;
                    };
                    let Some(m) = static_meshes.get(mesh_id) else {
                        continue;
                    };
                    if (!has_mega && m.gpu.is_none()) || m.vertex_count == 0 || m.indices.is_empty()
                    {
                        continue;
                    }
                    valid_placements.push((pi, mesh_id));
                    color_jobs.push((
                        static_models.color_slice(&static_models.placements[pi].color_range),
                        m.vertex_count,
                    ));
                }
                let (color_table, color_offsets) =
                    BakedColorTable::build_parallel(&color_jobs, color_shift_lighting_bytes);

                let mut static_props = Vec::with_capacity(valid_placements.len());
                let mut prop_bounds = Vec::with_capacity(valid_placements.len());
                let mut cached_static_props = Vec::with_capacity(valid_placements.len());
                let mut deformed_props = Vec::new();
                let mut cached_deformed_props = Vec::new();
                for ((pi, mesh_id), offset_res) in valid_placements.into_iter().zip(color_offsets) {
                    let p = &static_models.placements[pi];
                    let color_offset = match offset_res {
                        Ok(offset) => offset,
                        Err(why) => {
                            crate::log(&format!("wgpu static {:?}: {why}\n", p.model));
                            continue;
                        }
                    };
                    let local_bounds = static_meshes.get(mesh_id).unwrap().bounds;
                    let matrix = placement_matrix(p.origin, p.angles, p.scale);
                    let world_bounds = transform_bounds(local_bounds, matrix);
                    if let Some(m) = static_meshes.get(mesh_id) {
                        for (si, surf) in m.surfaces.iter().enumerate() {
                            if r.shader_meta(surf.shader).has_cpu_deform
                                && let Some(surf_indices) = m
                                    .indices
                                    .get(surf.indices.start as usize..surf.indices.end as usize)
                            {
                                let mut verts = Vec::with_capacity(surf_indices.len());
                                let mut idxs = Vec::with_capacity(surf_indices.len());
                                let mut remap = HashMap::new();
                                for &vi in surf_indices {
                                    let local_i = *remap.entry(vi).or_insert_with(|| {
                                        let mut v = m.vertices[vi as usize];
                                        v.xyz = transform_point(matrix, v.xyz);
                                        if color_offset != BakedColorTable::NONE
                                            && let Some(&packed) = color_table
                                                .as_slice()
                                                .get(color_offset as usize + vi as usize)
                                        {
                                            v.color = packed.to_le_bytes();
                                        }
                                        let id = verts.len() as u32;
                                        verts.push(v);
                                        id
                                    });
                                    idxs.push(local_i);
                                }
                                let bounds = Bounds::of(&verts);
                                if cache_key.is_some() {
                                    let shader_name = mesh_surface_shader_names[mesh_id][si]
                                        .clone()
                                        .unwrap_or_else(|| {
                                            r.ui.texture(surf.shader)
                                                .name
                                                .to_string_lossy()
                                                .into_owned()
                                        });
                                    cached_deformed_props.push(CachedDeformedPropInput {
                                        vertices: verts.clone(),
                                        indices: idxs.clone(),
                                        bounds,
                                        shader_name,
                                    });
                                }
                                deformed_props.push(DeformedProp {
                                    vertices: verts,
                                    indices: idxs,
                                    bounds,
                                    shader: surf.shader,
                                });
                            }
                        }
                    }
                    if cache_key.is_some() {
                        cached_static_props.push(CachedStaticPropPlacement {
                            mesh_id: mesh_id as u32,
                            matrix,
                            world_bounds,
                            color_offset,
                        });
                    }
                    static_props.push(StaticPropPlacement {
                        mesh_id,
                        matrix,
                        color_offset,
                    });
                    prop_bounds.push(world_bounds);
                }
                static_meshes.drop_cpu_geometry();
                let prop_colors = PropColors::new(&device, color_table.as_slice());
                let cached_prop_colors = if cache_key.is_some() {
                    color_table.colors
                } else {
                    Vec::new()
                };
                crate::log(&format!(
                    "wgpu world: {} terrain groups, {} unique static meshes, {} prop placements, {} leaf references\n",
                    bsp.terrain.len(),
                    static_meshes.meshes().len(),
                    static_props.len(),
                    static_models.references.len()
                ));
                if timing {
                    crate::emit_timing(
                        "wgpu_static_props",
                        props_start.elapsed(),
                        &format!(
                            "{} unique meshes, {} placements",
                            static_meshes.meshes().len(),
                            static_props.len()
                        ),
                    );
                }

                // Step 7: Register skybox faces & BSP shaders (hitting prewarmed GPU textures!).
                let mut sky_entries = Vec::with_capacity(sky_specs.len());
                let mut cached_skies = Vec::with_capacity(sky_specs.len());

                for (index, parms, has_stages, name) in sky_specs {
                    let mut faces = [None; 6];
                    let mut farbox_paths: [Option<String>; 6] = Default::default();
                    if let Some(base) = &parms.farbox {
                        let box_paths = crate::sky::box_images(base);
                        for (fi, face_path) in box_paths.into_iter().enumerate() {
                            let lower = face_path.to_ascii_lowercase();
                            let key: PrewarmedTexKey = (lower.clone(), false, true, true);
                            if let Some(pw) = r.prewarmed_textures.get_mut(&key) {
                                let bytes = if pw.claimed {
                                    0
                                } else {
                                    pw.claimed = true;
                                    pw.bytes
                                };
                                let groups = pw.groups.clone();
                                let logical_size = (pw.logical_w, pw.logical_h);
                                faces[fi] = r.ui.store_prewarmed_group(
                                    &face_path,
                                    logical_size,
                                    groups,
                                    bytes,
                                    None,
                                );
                                if faces[fi].is_some() {
                                    farbox_paths[fi] = Some(face_path);
                                }
                            } else if !r.prewarmed_missing.contains(&lower)
                                && let Some(img) = assets::decode(&ri, &face_path, r.image_options)
                            {
                                let (tw, th) = img.dimensions();
                                if let Some(chain) =
                                    crate::mipgen::generate_cpu_chain(img.as_raw(), tw, th, true)
                                {
                                    faces[fi] = r.ui.upload_mip_chain(
                                        &face_path,
                                        chain.width,
                                        chain.height,
                                        chain.mip_count,
                                        &chain.data,
                                        &chain.mip_offsets,
                                        true,
                                        (tw, th),
                                        None,
                                    );
                                    if faces[fi].is_some() {
                                        farbox_paths[fi] = Some(face_path);
                                    }
                                }
                            }
                        }
                    }
                    let clouds = has_stages.then(|| {
                        let (vs, idxs) = crate::sky::static_cloud_layer(&parms);
                        let cloud_mesh =
                            Mesh::new(&device, &vs, &idxs).map(|m| (m, idxs.len() as u32));
                        SkyClouds {
                            parms: parms.clone(),
                            shader: r.shader(&ri, &name),
                            mesh: cloud_mesh,
                        }
                    });
                    if cache_key.is_some() {
                        cached_skies.push(CachedSky {
                            bsp_shader_idx: index as u32,
                            farbox_paths,
                            clouds: has_stages.then_some((parms, name)),
                        });
                    }
                    sky_entries.push((index, Sky { faces, clouds }));
                }
                let (skies, sky_for_shader) = pack_skies(bsp.shaders.len(), sky_entries);
                let skybox_mesh = (!skies.is_empty())
                    .then(|| {
                        let (vs, idxs) = crate::sky::static_skybox();
                        Mesh::new(&device, &vs, &idxs)
                    })
                    .flatten();

                let mut registered_shaders = 0usize;
                let mut skipped_shaders = 0usize;
                let shaders: Vec<_> = bsp
                    .shaders
                    .iter()
                    .enumerate()
                    .map(|(i, name)| match kinds[i] {
                        crate::sky::SurfaceKind::Hidden => {
                            skipped_shaders += 1;
                            0
                        }
                        crate::sky::SurfaceKind::Sky => {
                            let sky_slot = sky_for_shader[i];
                            if sky_slot != u32::MAX
                                && let Some(clouds) = skies[sky_slot as usize].clouds.as_ref()
                            {
                                registered_shaders += 1;
                                clouds.shader
                            } else if sky_has_stages[i] {
                                registered_shaders += 1;
                                r.shader(&ri, name)
                            } else {
                                skipped_shaders += 1;
                                0
                            }
                        }
                        crate::sky::SurfaceKind::OpaqueCandidate => {
                            registered_shaders += 1;
                            r.shader(&ri, name)
                        }
                    })
                    .collect();
                if timing {
                    crate::emit_timing(
                        "wgpu_bsp_shaders",
                        shaders_start.elapsed(),
                        &format!("{registered_shaders} registered, {skipped_shaders} skipped"),
                    );
                }

                // Step 8 & 9: Parallel lightmap color shift + RGB -> RGBA8 expansion, single 2D
                // padded atlas packing, and world geometry upload (`bsp.vertices` stays untouched).
                let lm_start = std::time::Instant::now();
                let lm_count = bsp.maps.len() / MAP_BYTES;
                const LM_RGBA_BYTES: usize = 128 * 128 * 4;
                let mut lm_rgba_pages = vec![255u8; lm_count * LM_RGBA_BYTES];
                if lm_count >= 2 {
                    bsp.maps
                        .par_chunks_exact(MAP_BYTES)
                        .zip(lm_rgba_pages.par_chunks_exact_mut(LM_RGBA_BYTES))
                        .for_each(|(rgb, rgba)| {
                            for (dst, &src) in rgba
                                .as_chunks_mut::<4>()
                                .0
                                .iter_mut()
                                .zip(rgb.as_chunks::<3>().0)
                            {
                                dst[..3].copy_from_slice(&color_shift_lighting_bytes(src));
                            }
                        });
                } else {
                    for (rgb, rgba) in bsp
                        .maps
                        .as_chunks::<MAP_BYTES>()
                        .0
                        .iter()
                        .zip(lm_rgba_pages.as_chunks_mut::<LM_RGBA_BYTES>().0)
                    {
                        for (dst, &src) in rgba
                            .as_chunks_mut::<4>()
                            .0
                            .iter_mut()
                            .zip(rgb.as_chunks::<3>().0)
                        {
                            dst[..3].copy_from_slice(&color_shift_lighting_bytes(src));
                        }
                    }
                }
                bsp.maps = Vec::new();
                let upload_start = std::time::Instant::now();
                let lm_build =
                    build_lightmaps_and_world_mesh(r, &bsp, &kinds, &shaders, lm_count, |page| {
                        lm_rgba_pages.get(page * LM_RGBA_BYTES..(page + 1) * LM_RGBA_BYTES)
                    })?;
                if timing {
                    crate::emit_timing(
                        "wgpu_lightmaps",
                        lm_start.elapsed(),
                        &format!(
                            "{lm_count} lightmaps (atlas={}, fallback={})",
                            u8::from(lm_build.atlas.is_some()),
                            lm_build.maps.iter().filter(|m| m.is_some()).count(),
                        ),
                    );
                }
                let batched_mips = r.ui.gpu.flush_upload_batch();
                if timing {
                    crate::emit_timing(
                        "wgpu_gpu_upload",
                        upload_start.elapsed(),
                        &format!(
                            "{} verts, {} indices, {} mipgen textures",
                            bsp.vertices.len(),
                            bsp.indices.len(),
                            batched_mips
                        ),
                    );
                }

                // Release temporary world prewarmed map and begin recording entity/weapon
                // textures loaded between LoadWorld and EndRegistration (+ first 3D frame).
                r.prewarmed_textures.clear();
                r.prewarmed_missing.clear();

                if let Some(key) = cache_key {
                    let (loose_dirs, loose_files) = loose_tracker
                        .as_ref()
                        .map(LooseTracker::finalize)
                        .unwrap_or_default();
                    let build = WorldCacheBuild {
                        config_hash: key.config_hash,
                        loose_dirs,
                        loose_files,
                        version: bsp.version,
                        shaders: bsp.shaders.clone(),
                        shader_flags: bsp.shader_flags.clone(),
                        shader_contents: bsp.shader_contents.clone(),
                        vertices: bsp.vertices.clone(),
                        indices: bsp.indices.clone(),
                        faces: bsp.faces.clone(),
                        terrain: bsp.terrain.clone(),
                        models: bsp.models.clone(),
                        model_bounds: bsp.model_bounds.clone(),
                        planes: bsp.planes.clone(),
                        nodes: bsp.nodes.clone(),
                        leaves: bsp.leaves.clone(),
                        marks: bsp.marks.clone(),
                        vis: bsp.vis.clone(),
                        row_bytes: bsp.row_bytes,
                        lighting: bsp.lighting.clone(),
                        grid: bsp.grid.clone(),
                        lm_count: lm_count as u32,
                        lm_rgba_pages,
                        kinds: kinds.clone(),
                        portals: portals.clone(),
                        skies: cached_skies,
                        static_meshes: cached_mesh_inputs,
                        static_props: cached_static_props,
                        deformed_props: cached_deformed_props,
                        prop_colors: cached_prop_colors,
                        textures: decoded_chains_vec,
                        missing_images,
                    };
                    let mcache_path = key.mcache_path.clone();
                    let max_bytes = r.cache_max_bytes;
                    r.cache_writers.spawn(move || {
                        if let Some(blob) = serialize_mcache(&build) {
                            let _ = write_atomic_and_prune(&mcache_path, &blob, max_bytes);
                        }
                    });
                    // Pre-warm .tcache if one already exists for this config, else record one.
                    let _ = prewarm_tcache(r, &ri, &key);
                }

                let deformed_bounds: Vec<Bounds> =
                    deformed_props.iter().map(|dp| dp.bounds).collect();
                let accel = WorldAccel::build_with_kinds(
                    &bsp,
                    Some(&kinds),
                    &prop_bounds,
                    &deformed_bounds,
                );
                let bsp_shader_canon = build_bsp_shader_canon(&kinds, &shaders);
                let (prop_surfaces, mesh_surf_ranges) = build_prop_surface_table(&static_meshes);
                let static_prop_hot =
                    build_static_prop_hot(&static_props, &prop_bounds, &mesh_surf_ranges);
                let terrain_cull = build_terrain_cull_blocks(&bsp.terrain, &kinds);
                let inline_model_bounds = build_inline_model_bounds(&bsp, &kinds);

                r.map = Some(Map {
                    accel,
                    static_meshes,
                    prop_surfaces,
                    static_prop_hot,
                    static_props,
                    deformed_props,
                    prop_colors,
                    kinds,
                    skybox_mesh,
                    skies,
                    sky_for_shader,
                    portals,
                    bsp: *bsp,
                    mesh: lm_build.mesh,
                    shaders,
                    bsp_shader_canon,
                    lightmap_atlas: lm_build.atlas,
                    lightmap_layout: lm_build.layout,
                    face_uses_atlas: lm_build.face_uses_atlas,
                    terrain_uses_atlas: lm_build.terrain_uses_atlas,
                    terrain_cull,
                    inline_model_bounds,
                    maps: lm_build.maps,
                });
                r.awaiting_first_3d_frame = true;
                if timing {
                    crate::emit_timing(
                        "wgpu_load_world",
                        load_start.elapsed(),
                        &format!("{path} (cache_hit=0)"),
                    );
                }
                Ok(())
                    })(),
                };
                if !was_batching {
                    r.ui.gpu.end_upload_batch();
                } else if outcome.is_err() {
                    r.ui.gpu.flush_upload_batch();
                }
                Some(outcome)
            }),
        };
        if let Some(Err(error)) = result {
            crate::log(&format!("Loading {path} failed: {error}\n"));
            if let Some(drop_client) = ri.Error {
                unsafe { drop_client(1, c"wgpu: could not load BSP (see console)".as_ptr()) };
            }
        }
    });
}
pub extern "C" fn SetWorldVisData(vis: *const u8) {
    guard_void(|| with(|r| r.pending_vis = vis));
}
pub extern "C" fn MapVersion() -> i32 {
    guard(0, || with(|r| r.map.as_ref().map_or(0, |m| m.bsp.version)))
}
pub unsafe extern "C" fn inPVS(a: *const f32, b: *const f32) -> qboolean {
    guard(0, || {
        let (Some(a), Some(b)) = (unsafe { a.cast::<V3>().as_ref() }, unsafe {
            b.cast::<V3>().as_ref()
        }) else {
            return 0;
        };
        with(|r| {
            r.map
                .as_ref()
                .is_some_and(|m| m.bsp.pvs(m.bsp.cluster(*a), m.bsp.cluster(*b)))
                as qboolean
        })
    })
}
fn register(name: *const c_char, how: Registration) -> Option<Registered> {
    let name = assets::name(name);
    let kind = ModelName::parse(&name)?;
    let ri = IMPORTS.get();
    let engine = unsafe { Engine::new(&ri) };
    if matches!(kind, ModelName::Tiki) {
        enum Lookup {
            Unavailable,
            Hit(Registered),
            Miss,
        }
        match with(|r| {
            Some(match r.models.lookup_existing(&name, how) {
                Some(reg) => Lookup::Hit(reg),
                None => Lookup::Miss,
            })
        })
        .unwrap_or(Lookup::Unavailable)
        {
            Lookup::Unavailable => return None,
            Lookup::Hit(reg) => return Some(reg),
            Lookup::Miss => {}
        }
        let cname = CString::new(name.as_str()).ok()?;
        // Invoke `TIKI_RegisterTikiFlags` outside `with()` because it can re-entrantly call
        // `UI_LoadResource() -> SCR_UpdateScreen() -> LoadFont()` while loading maps/demos.
        let tiki = engine.register(&cname, how != Registration::Server)?;
        return with(|r| {
            let reg = r.models.insert_tiki(&name, tiki, how)?;
            if let Some(t) = r.models.tiki(reg.handle) {
                TIKI_BY_PTR.with(|map| map.borrow_mut().insert(t.as_ptr() as usize, t));
            }
            Some(reg)
        });
    }
    with(|r| {
        let other = match kind {
            ModelName::Sprite(stem) => {
                let shader = r.shader(&ri, stem);
                let model = r.sprite_model(shader)?;
                let handle = (1 << 30) | shader;
                r.sprites.insert(handle, model);
                Some(handle)
            }
            ModelName::Inline(i) => r
                .map
                .as_ref()
                .is_some_and(|m| i < m.bsp.models.len())
                .then_some(i as i32),
            ModelName::Tiki => None,
        };
        let reg = r.models.register(engine, &name, how, |_| other)?;
        if let Some(t) = r.models.tiki(reg.handle) {
            TIKI_BY_PTR.with(|map| map.borrow_mut().insert(t.as_ptr() as usize, t));
        }
        Some(reg)
    })
}
fn register_init(name: *const c_char, how: Registration) -> i32 {
    let ri = IMPORTS.get();
    let Some(reg) = register(name, how) else {
        return 0;
    };
    reg.initialize(unsafe { Engine::new(&ri) });
    reg.handle
}
pub extern "C" fn RegisterModel(name: *const c_char) -> i32 {
    guard(0, || register_init(name, Registration::Client))
}
pub extern "C" fn RegisterServerModel(name: *const c_char) -> i32 {
    guard(0, || register_init(name, Registration::Server))
}
pub extern "C" fn UnregisterServerModel(h: i32) {
    guard_void(|| {
        let ri = IMPORTS.get();
        if let Some(t) = with(|r| r.models.unregister_server(h)) {
            SKINNED_CACHE.with(|c| c.borrow_mut().remove(t));
            TIKI_BY_PTR.with(|m| m.borrow_mut().remove(&(t.as_ptr() as usize)));
            unsafe { Engine::new(&ri) }.end(t)
        }
    });
}
pub extern "C" fn FreeModels() {
    guard_void(|| {
        SKINNED_CACHE.with(|c| c.borrow_mut().clear());
        TIKI_BY_PTR.with(|m| m.borrow_mut().clear());
        RENDER_SCRATCH.with(|cell| cell.borrow_mut().reset_map());
        crate::tiki::invalidate_pose_cache();
        let ri = IMPORTS.get();
        let models = with(|r| r.models.clear());
        for t in models {
            unsafe { Engine::new(&ri) }.end(t)
        }
    });
}
pub unsafe extern "C" fn SpawnEffectModel(
    name: *const c_char,
    pos: *mut f32,
    axis: *mut V3,
) -> i32 {
    guard(0, || {
        let ri = IMPORTS.get();
        let Some(pos) = (unsafe { pos.cast::<V3>().as_ref() }) else {
            return 0;
        };
        let Some(reg) = register(name, Registration::Effect) else {
            return 0;
        };
        reg.spawn_effect(
            unsafe { Engine::new(&ri) },
            *pos,
            unsafe { axis.cast::<[V3; 3]>().as_ref() }.copied(),
        );
        reg.handle
    })
}
pub extern "C" fn R_Model_GetHandle(h: i32) -> *mut dtiki_t {
    guard(ptr::null_mut(), || {
        with(|r| r.models.tiki(h)).map_or(ptr::null_mut(), |t| t.as_ptr())
    })
}
pub extern "C" fn ModelRadius(h: i32) -> f32 {
    guard(0., || {
        let ri = IMPORTS.get();
        with(|r| {
            if let Some(t) = r.models.tiki(h) {
                return unsafe { Engine::new(&ri) }.radius(t);
            }
            if let Some(sprite) = r.sprites.get(&h) {
                return sprite.half_size[0].max(sprite.half_size[1]);
            }
            r.map
                .as_ref()
                .and_then(|m| m.bsp.model_bounds.get(h as usize))
                .map_or(0., |b| {
                    (0..3)
                        .map(|i| b.0[i].abs().max(b.1[i].abs()).powi(2))
                        .sum::<f32>()
                        .sqrt()
                })
        })
    })
}
pub extern "C" fn GetModelName(h: i32) -> *const c_char {
    guard(c"".as_ptr(), || {
        with(|r| Some(r.models.name(h).as_ptr())).unwrap_or(c"".as_ptr())
    })
}
pub unsafe extern "C" fn ForceUpdatePose(e: *mut refEntity_t) {
    guard_void(|| {
        if let Some(e) = unsafe { e.as_ref() } {
            unsafe { Engine::new(&IMPORTS.get()).pose(Entity::from_engine(e)) };
        }
    });
}
pub unsafe extern "C" fn TIKI_Orientation(e: *mut refEntity_t, tag: i32) -> orientation_t {
    guard(crate::stubs::identity(), || unsafe {
        e.as_ref().map_or_else(crate::stubs::identity, |e| {
            Engine::new(&IMPORTS.get()).orientation(Entity::from_engine(e), tag)
        })
    })
}
pub unsafe extern "C" fn TIKI_IsOnGround(
    e: *mut refEntity_t,
    tag: i32,
    threshold: f32,
) -> qboolean {
    guard(0, || unsafe {
        e.as_ref()
            .is_some_and(|e| {
                Engine::new(&IMPORTS.get()).on_ground(Entity::from_engine(e), tag, threshold)
            })
            .into()
    })
}
pub unsafe extern "C" fn AddRefSpriteToScene(ent: *const refEntity_t) {
    guard_void(|| {
        let Some(e) = (unsafe { ent.as_ref() }) else {
            return;
        };
        if e.renderfx & (RF_SKYENTITY | RF_SHADOW_PLANE) as i32 != 0 {
            return;
        }
        with(|r| {
            if r.submission.sprites.len() >= MAX_SPRITES as usize {
                return;
            }
            let Some(mut model) = (if e.hModel > 0 {
                r.sprites.get(&e.hModel).copied()
            } else {
                None
            })
            .or_else(|| {
                if e.customShader > 0 {
                    r.sprite_model(e.customShader)
                } else {
                    None
                }
            }) else {
                return;
            };
            if e.customShader > 0 {
                model.shader = e.customShader;
            }
            r.submission.sprites.push(Sprite {
                shader_time: e.shaderTime,
                renderfx: e.renderfx,
                model,
                origin: e.origin,
                axis: e.axis,
                scale: e.scale,
                color: e.shaderRGBA,
            });
        });
    });
}
pub extern "C" fn ClearScene() {
    guard_void(|| {
        with(|r| r.submission.clear());
        ENTITY_LOOKUP.with(|cell| cell.borrow_mut().reset_sub());
    });
}
pub const ENTITY_LIMIT: usize = ENTITYNUM_WORLD as usize;
pub unsafe extern "C" fn AddRefEntityToScene(ent: *const refEntity_t, parent: i32) {
    guard_void(|| {
        let Some(mut e) = (unsafe { ent.as_ref() }).copied() else {
            return;
        };
        with(|r| {
            if r.frame_entities.len() >= ENTITY_LIMIT {
                return;
            }
            let frame_len = r.frame_entities.len();
            let sub_len = r.submission.entities.len();
            e.parentEntity = if parent == ENTITYNUM_NONE as i32 {
                ENTITYNUM_NONE as i32
            } else {
                ENTITY_LOOKUP.with(|cell| {
                    let mut lookup = cell.borrow_mut();
                    lookup.sync_sub(sub_len);
                    match lookup.find_sub(parent, sub_len) {
                        Some(found) => found.map_or(ENTITYNUM_NONE as i32, |i| i as i32),
                        None => r
                            .submission
                            .entities
                            .iter()
                            .position(|&i| r.frame_entities[i].entityNumber == parent)
                            .map_or(ENTITYNUM_NONE as i32, |i| i as i32),
                    }
                })
            };
            if e.reType == refEntityType_t_RT_MODEL
                && e.renderfx & (RF_THIRD_PERSON | RF_SHADOW_PLANE) as i32 == 0
            {
                let mut tiki_token = if e.hModel > 0 {
                    r.models.tiki(e.hModel)
                } else {
                    None
                };
                if e.tiki.is_null() {
                    e.tiki = tiki_token.map_or(ptr::null_mut(), |t| t.as_ptr());
                } else if tiki_token.is_none_or(|t| t.as_ptr() != e.tiki) {
                    tiki_token = TIKI_BY_PTR.with(|m| m.borrow().get(&(e.tiki as usize)).copied());
                }
                if !e.tiki.is_null() {
                    let ri = IMPORTS.get();
                    let (ambient, cap_hint) = r.map.as_ref().map_or_else(
                        || (crate::lighting::ModelLighting::ambient([255.; 3]), None),
                        |m| {
                            let origin = e.lightingOrigin;
                            let trace_origin = r
                                .submission
                                .entities
                                .get(e.parentEntity as usize)
                                .map_or(origin, |&index| r.frame_entities[index].lightingOrigin);
                            let scale = unsafe { r.entity_light_scale.as_ref() }
                                .map_or(1.3, |v| v.value)
                                * 2.;
                            let grid = m.accel.light_at(&m.bsp, origin);
                            RENDER_SCRATCH.with(|cell| {
                                let mut scratch = cell.borrow_mut();
                                let lit = m.accel.light_accel.sample_cached(
                                    &mut scratch.lighting_cache,
                                    &ri,
                                    origin,
                                    trace_origin,
                                    grid,
                                    scale,
                                );
                                (lit, Some(scratch.cap_hints[0]))
                            })
                        },
                    );
                    let engine = unsafe { Engine::new(&ri) };
                    let mut gpu_submitted = false;
                    if let Some(tiki) = tiki_token {
                        let bones_before = r.submission.bones.len();
                        let morphs_before = r.submission.morph_weights.len();
                        if r.submission.bones.capacity() == 0
                            && let Some(hint) = cap_hint
                        {
                            if hint.bones > 0 {
                                r.submission.bones.reserve(hint.bones);
                            }
                            if hint.entity_lights > 0 && r.submission.entity_lights.capacity() == 0
                            {
                                r.submission.entity_lights.reserve(hint.entity_lights);
                            }
                            if hint.morph_weights > 0 && r.submission.morph_weights.capacity() == 0
                            {
                                r.submission.morph_weights.reserve(hint.morph_weights);
                            }
                        }
                        let tiki_key = tiki.as_ptr() as u64;
                        enum SkinnedEval {
                            CacheMiss,
                            Fallback,
                            Ready(SkinnedMeshGpu, crate::tiki::PoseEvalEx, f32),
                        }
                        let eval_cached = |r: &mut Renderer| -> SkinnedEval {
                            SKINNED_CACHE.with(|cell| {
                                let mut state = cell.borrow_mut();
                                if !state.known_keys.contains(tiki_key) {
                                    return SkinnedEval::CacheMiss;
                                }
                                let Some(mesh) = state.cache.get_or_extract(
                                    &r.ui.gpu.device,
                                    engine,
                                    tiki,
                                    |_| 0,
                                ) else {
                                    return SkinnedEval::Fallback;
                                };
                                if !mesh.can_gpu_skin_full() {
                                    return SkinnedEval::Fallback;
                                }
                                mesh.resolve_passes(&e, &mut r.submission.skinned_pass_scratch);
                                if r.submission
                                    .skinned_pass_scratch
                                    .iter()
                                    .any(|&(_, sh)| r.shader_meta(sh).has_cpu_deform)
                                {
                                    return SkinnedEval::Fallback;
                                }
                                let Ok(pose) = (unsafe {
                                    engine.eval_pose_ex_into(
                                        Entity::from_engine(&e),
                                        &mut r.submission.bones,
                                        &mesh.morph_slots,
                                        &mut r.submission.morph_weights,
                                    )
                                }) else {
                                    return SkinnedEval::Fallback;
                                };
                                let total_scale = pose.load_scale * e.scale;
                                if !total_scale.is_finite() || total_scale <= 0. {
                                    return SkinnedEval::Fallback;
                                }
                                let Some(gpu) = mesh.gpu.clone() else {
                                    return SkinnedEval::Fallback;
                                };
                                SkinnedEval::Ready(gpu, pose, total_scale)
                            })
                        };
                        let eval = match eval_cached(r) {
                            SkinnedEval::CacheMiss => {
                                let device = r.ui.gpu.device.clone();
                                SKINNED_CACHE.with(|cell| {
                                    let mut state = cell.borrow_mut();
                                    let _ = state.cache.get_or_extract(
                                        &device,
                                        engine,
                                        tiki,
                                        |name| r.shader(&ri, name),
                                    );
                                    state.known_keys.insert(tiki_key, 1);
                                });
                                eval_cached(r)
                            }
                            other => other,
                        };
                        if let SkinnedEval::Ready(gpu, pose, total_scale) = eval {
                            let matrix = entity_matrix(e.origin, e.axis, total_scale);
                            let lb = pose.bounds;
                            let has_bounds = (0..3).all(|i| {
                                lb.0[i].is_finite() && lb.1[i].is_finite() && lb.0[i] <= lb.1[i]
                            }) && (0..3)
                                .any(|i| lb.0[i] != 0. || lb.1[i] != 0.);
                            let mut world_bounds = if has_bounds {
                                transform_bounds_fast(lb, matrix)
                            } else {
                                let rad = (pose.radius * total_scale).max(64.);
                                Bounds(e.origin.map(|v| v - rad), e.origin.map(|v| v + rad))
                            };
                            if pose.radius.is_finite() && pose.radius > 0. {
                                let rad = pose.radius * total_scale;
                                for i in 0..3 {
                                    world_bounds.0[i] =
                                        world_bounds.0[i].min(e.origin[i] - rad);
                                    world_bounds.1[i] =
                                        world_bounds.1[i].max(e.origin[i] + rad);
                                }
                            }
                            let pass_start = r.submission.skinned_passes.len() as u32;
                            r.submission.skinned_passes.extend(
                                r.submission
                                    .skinned_pass_scratch
                                    .iter()
                                    .map(|(rng, sh)| (rng.start, rng.end, *sh)),
                            );
                            let pass_end = r.submission.skinned_passes.len() as u32;
                            let light_offset = r.submission.entity_lights.len() as u32;
                            r.submission.entity_lights.push(
                                GpuEntityLighting::from_model_lighting(&ambient, e.shaderRGBA),
                            );
                            let morph_offset = pose.morph_offset.unwrap_or(u32::MAX);
                            let morph_count = if pose.morph_offset.is_some() {
                                (r.submission.morph_weights.len() - morphs_before) as u32
                            } else {
                                0
                            };
                            r.submission.skinned_models.push(SkinnedSubmission {
                                mesh_id: tiki.as_ptr() as usize,
                                gpu,
                                pass_start,
                                pass_end,
                                matrix,
                                world_bounds,
                                bone_offset: pose.bone_offset,
                                bone_count: pose.bone_count,
                                morph_offset,
                                morph_count,
                                light_offset,
                                shader_rgba: e.shaderRGBA,
                                renderfx: e.renderfx,
                                shader_time: e.shaderTime,
                            });
                            gpu_submitted = true;
                        } else {
                            r.submission.bones.truncate(bones_before);
                            r.submission.morph_weights.truncate(morphs_before);
                        }
                    }
                    if !gpu_submitted {
                        let result = unsafe {
                            engine.skin(Entity::from_engine(&e), &ambient, |name| {
                                r.shader(&ri, name)
                            })
                        };
                        if let Ok(batch) = result {
                            r.submission.models.push((batch, e.renderfx, e.shaderRGBA));
                        }
                    }
                }
            }
            ENTITY_LOOKUP.with(|cell| {
                let mut lookup = cell.borrow_mut();
                lookup.sync_frame(frame_len);
                lookup.sync_sub(sub_len);
                lookup.record_frame(e.entityNumber, frame_len);
                lookup.record_sub(e.entityNumber, sub_len);
            });
            r.submission.entities.push(frame_len);
            r.frame_entities.push(e);
        });
    });
}
pub extern "C" fn GetRenderEntity(number: i32) -> *mut refEntity_t {
    guard(ptr::null_mut(), || {
        with(|r| {
            let len = r.frame_entities.len();
            if len == 0 {
                return None;
            }
            let cached = ENTITY_LOOKUP.with(|cell| cell.borrow().find_frame(number, len));
            match cached {
                Some(Some(idx)) => r
                    .frame_entities
                    .get_mut(idx)
                    .filter(|e| e.entityNumber == number)
                    .map(|e| e as *mut _),
                Some(None) => None,
                None => r
                    .frame_entities
                    .iter_mut()
                    .find(|e| e.entityNumber == number)
                    .map(|e| e as *mut _),
            }
        })
        .unwrap_or(ptr::null_mut())
    })
}
pub unsafe extern "C" fn ModelBounds(model: i32, mins: *mut f32, maxs: *mut f32) {
    guard_void(|| {
        let ri = IMPORTS.get();
        let bounds = with(|r| {
            if let Some(t) = r.models.tiki(model) {
                return Some(unsafe { Engine::new(&ri) }.bounds(t));
            }
            if let Some(sprite) = r.sprites.get(&model) {
                let [w, h] = sprite.half_size;
                return Some(Bounds([-w, -h, 0.], [w, h, 0.]));
            }
            r.map
                .as_ref()?
                .bsp
                .model_bounds
                .get(model as usize)
                .copied()
        })
        .unwrap_or(Bounds([0.; 3], [0.; 3]));
        if !mins.is_null() {
            unsafe {
                mins.cast::<V3>().write(bounds.0);
            }
        }
        if !maxs.is_null() {
            unsafe {
                maxs.cast::<V3>().write(bounds.1);
            }
        }
    });
}
pub unsafe extern "C" fn AddPolyToScene(
    shader: i32,
    n: i32,
    v: *const polyVert_t,
    _renderfx: i32,
) -> qboolean {
    guard(0, || {
        if v.is_null() || !(3..=65536).contains(&n) {
            return 0;
        }
        with(|r| {
            if r.submission.verts + n as usize > 1_048_576 {
                return 0;
            }
            let v = unsafe { std::slice::from_raw_parts(v, n as usize) };
            let start = r.submission.poly_verts.len() as u32;
            r.submission.poly_verts.extend(v.iter().map(|v| Vertex {
                xyz: v.xyz,
                uv: v.st,
                lm: [0.; 2],
                color: v.modulate,
            }));
            let end = r.submission.poly_verts.len() as u32;
            r.submission.verts += n as usize;
            r.submission.polys.push((shader, start..end));
            1
        })
    })
}
pub unsafe extern "C" fn AddTerrainMarkToScene(
    terrain_index: i32,
    shader: qhandle_t,
    num_verts: i32,
    verts: *const polyVert_t,
    _renderfx: i32,
) {
    guard_void(|| {
        if verts.is_null() || !(3..=65536).contains(&num_verts) {
            return;
        }
        let slice = unsafe { std::slice::from_raw_parts(verts, num_verts as usize) };
        with(|r| {
            r.submission
                .terrain_marks
                .push_poly_verts(terrain_index, shader, slice);
        });
    });
}
pub unsafe extern "C" fn AddLightToScene(
    org: *const f32,
    radius: f32,
    r: f32,
    g: f32,
    b: f32,
    _kind: i32,
) {
    guard_void(|| {
        let Some(&[x, y, z]) = (unsafe { org.cast::<V3>().as_ref() }) else {
            return;
        };
        if ![x, y, z, r, g, b, radius].iter().all(|v| v.is_finite()) || radius <= 0. {
            return;
        }
        with(|s| {
            if s.submission.lights.len() < 32 {
                s.submission.lights.push(Light {
                    position_radius: [x, y, z, radius],
                    color: [r, g, b, 1.],
                });
            }
        });
    });
}
pub unsafe extern "C" fn AddAdditiveLightToScene(
    org: *const f32,
    radius: f32,
    r: f32,
    g: f32,
    b: f32,
) {
    unsafe { AddLightToScene(org, radius, r, g, b, 0) }
}

pub unsafe extern "C" fn GetLightingForSmoke(light: *mut vec_t, origin: *const vec_t) {
    guard_void(|| {
        if light.is_null() {
            return;
        }
        let rgb = if let Some(&org) = unsafe { origin.cast::<V3>().as_ref() }
            && org.iter().all(|v| v.is_finite())
        {
            with(|r| {
                let m = r.map.as_ref()?;
                let grid = m.accel.light_at(&m.bsp, org).map(f32::from);
                Some(
                    m.accel
                        .light_accel
                        .lighting_for_smoke_lights(org, grid, &r.submission.lights),
                )
            })
            .unwrap_or([1.0; 3])
        } else {
            [1.0; 3]
        };
        unsafe { light.cast::<V3>().write(rgb) };
    });
}

pub unsafe extern "C" fn GetLightingForDecal(
    light: *mut vec_t,
    facing: *const vec_t,
    origin: *const vec_t,
) {
    guard_void(|| {
        if light.is_null() {
            return;
        }
        let rgb = if let Some(&org) = unsafe { origin.cast::<V3>().as_ref() }
            && org.iter().all(|v| v.is_finite())
        {
            let dir = unsafe { facing.cast::<V3>().as_ref() }
                .copied()
                .filter(|v| v.iter().all(|c| c.is_finite()))
                .unwrap_or([0.; 3]);
            with(|r| {
                let m = r.map.as_ref()?;
                let grid = m.accel.light_at(&m.bsp, org).map(f32::from);
                Some(
                    m.accel
                        .light_accel
                        .lighting_for_decal_lights(dir, org, grid, &r.submission.lights),
                )
            })
            .unwrap_or([255.0; 3])
        } else {
            [255.0; 3]
        };
        unsafe { light.cast::<V3>().write(rgb) };
    });
}

pub unsafe extern "C" fn LightForPoint(
    point: *mut vec_t,
    ambient_light: *mut vec_t,
    directed_light: *mut vec_t,
    light_dir: *mut vec_t,
) -> i32 {
    guard(0, || {
        let sampled = if let Some(&pt) = unsafe { point.cast::<V3>().as_ref() }
            && pt.iter().all(|v| v.is_finite())
        {
            with(|r| {
                let m = r.map.as_ref()?;
                let grid = m.accel.light_at(&m.bsp, pt).map(f32::from);
                Some(m.accel.light_accel.light_for_point(pt, grid))
            })
        } else {
            None
        };
        if let Some((ambient, directed, dir)) = sampled {
            unsafe {
                if !ambient_light.is_null() {
                    ambient_light.cast::<V3>().write(ambient);
                }
                if !directed_light.is_null() {
                    directed_light.cast::<V3>().write(directed);
                }
                if !light_dir.is_null() {
                    light_dir.cast::<V3>().write(dir);
                }
            }
            1
        } else {
            unsafe {
                if !ambient_light.is_null() {
                    ambient_light.cast::<V3>().write([0.; 3]);
                }
                if !directed_light.is_null() {
                    directed_light.cast::<V3>().write([0.; 3]);
                }
                if !light_dir.is_null() {
                    light_dir.cast::<V3>().write([0.; 3]);
                }
            }
            0
        }
    })
}

pub unsafe extern "C" fn R_GatherLightSources(
    pos: *const vec_t,
    light_pos: *mut vec3_t,
    light_intensity: *mut vec3_t,
    max_lights: i32,
) -> i32 {
    guard(0, || {
        if pos.is_null() || light_pos.is_null() || light_intensity.is_null() || max_lights <= 0 {
            return 0;
        }
        let origin = unsafe { *pos.cast::<V3>() };
        if !origin.iter().all(|v| v.is_finite()) {
            return 0;
        }
        let limit = (max_lights as usize).min(8);
        let ri = IMPORTS.get();
        let (sources, count) = with(|r| {
            let Some(m) = r.map.as_ref() else {
                return ([([0.0f32; 3], [0.0f32; 3]); 8], 0usize);
            };
            let sun_test = |sun_end: V3| -> bool {
                let Some(cast) = ri.CM_BoxTrace else {
                    return true;
                };
                let mut hit: trace_t = unsafe { std::mem::zeroed() };
                let zero = [0.; 3];
                unsafe {
                    cast(
                        &mut hit,
                        origin.as_ptr(),
                        sun_end.as_ptr(),
                        zero.as_ptr(),
                        zero.as_ptr(),
                        0,
                        0x2001,
                        0,
                    )
                };
                hit.surfaceFlags & 4 != 0 || hit.fraction >= 1.
            };
            m.accel.light_accel.gather_light_sources_lights(
                origin,
                &r.submission.lights,
                limit,
                sun_test,
            )
        });
        let count = count.min(limit);
        for (i, &(p, intensity)) in sources.iter().take(count).enumerate() {
            unsafe {
                light_pos.add(i).write(p);
                light_intensity.add(i).write(intensity);
            }
        }
        count as i32
    })
}

unsafe fn write_mark_results(
    pts: &[V3],
    frags: &[crate::marks::MarkFragment],
    max_points: usize,
    point_buffer: *mut vec_t,
    max_fragments: usize,
    fragment_buffer: *mut markFragment_t,
) -> i32 {
    let written_pts = pts.len().min(max_points);
    let dst_pts = point_buffer.cast::<V3>();
    for (i, &p) in pts.iter().take(written_pts).enumerate() {
        unsafe { dst_pts.add(i).write(p) };
    }
    let mut written_frags = 0usize;
    for frag in frags {
        if written_frags >= max_fragments {
            break;
        }
        let Ok(first) = usize::try_from(frag.first_point) else {
            continue;
        };
        let Ok(num) = usize::try_from(frag.num_points) else {
            continue;
        };
        if num < 3 || first.checked_add(num).is_none_or(|end| end > written_pts) {
            continue;
        }
        unsafe {
            fragment_buffer.add(written_frags).write(markFragment_t {
                firstPoint: frag.first_point,
                numPoints: frag.num_points,
                iIndex: frag.index,
            });
        }
        written_frags += 1;
    }
    written_frags as i32
}

pub unsafe extern "C" fn MarkFragments(
    num_points: i32,
    points: *const vec3_t,
    projection: *const vec_t,
    max_points: i32,
    point_buffer: *mut vec_t,
    max_fragments: i32,
    fragment_buffer: *mut markFragment_t,
    radius_sq: f32,
) -> i32 {
    guard(0, || {
        if num_points < 3
            || points.is_null()
            || projection.is_null()
            || max_points < 3
            || point_buffer.is_null()
            || max_fragments <= 0
            || fragment_buffer.is_null()
        {
            return 0;
        }
        let n = (num_points as usize).min(64);
        let pts = unsafe { std::slice::from_raw_parts(points, n) };
        let proj = unsafe { *projection.cast::<V3>() };
        with(|r| {
            let Some(m) = r.map.as_ref() else {
                return 0;
            };
            RENDER_SCRATCH.with(|cell| {
                let mut scratch = cell.borrow_mut();
                crate::marks::mark_fragments_with_scratch(
                    &m.bsp,
                    None,
                    [0.; 3],
                    None,
                    pts,
                    proj,
                    max_points as usize,
                    max_fragments as usize,
                    radius_sq,
                    &mut scratch.mark_scratch,
                );
                unsafe {
                    write_mark_results(
                        &scratch.mark_scratch.out_points,
                        &scratch.mark_scratch.out_fragments,
                        max_points as usize,
                        point_buffer,
                        max_fragments as usize,
                        fragment_buffer,
                    )
                }
            })
        })
    })
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn MarkFragmentsForInlineModel(
    bmodel: clipHandle_t,
    angles: *const vec_t,
    origin: *const vec_t,
    num_points: i32,
    points: *const vec3_t,
    projection: *const vec_t,
    max_points: i32,
    point_buffer: *mut vec_t,
    max_fragments: i32,
    fragment_buffer: *mut markFragment_t,
    radius_sq: f32,
) -> i32 {
    guard(0, || {
        if bmodel <= 0
            || num_points < 3
            || points.is_null()
            || projection.is_null()
            || max_points < 3
            || point_buffer.is_null()
            || max_fragments <= 0
            || fragment_buffer.is_null()
        {
            return 0;
        }
        let n = (num_points as usize).min(64);
        let pts = unsafe { std::slice::from_raw_parts(points, n) };
        let proj = unsafe { *projection.cast::<V3>() };
        let model_origin = unsafe { origin.cast::<V3>().as_ref() }
            .copied()
            .unwrap_or([0.; 3]);
        let model_axis = unsafe { angles.cast::<V3>().as_ref() }
            .copied()
            .filter(|a| a.iter().all(|v| v.is_finite()) && (a[0] != 0. || a[1] != 0. || a[2] != 0.))
            .map(crate::marks::angle_vectors_left);
        with(|r| {
            let Some(m) = r.map.as_ref() else {
                return 0;
            };
            let Some(faces) = m.bsp.models.get(bmodel as usize).cloned() else {
                return 0;
            };
            RENDER_SCRATCH.with(|cell| {
                let mut scratch = cell.borrow_mut();
                crate::marks::mark_fragments_with_scratch(
                    &m.bsp,
                    Some(faces),
                    model_origin,
                    model_axis,
                    pts,
                    proj,
                    max_points as usize,
                    max_fragments as usize,
                    radius_sq,
                    &mut scratch.mark_scratch,
                );
                unsafe {
                    write_mark_results(
                        &scratch.mark_scratch.out_points,
                        &scratch.mark_scratch.out_fragments,
                        max_points as usize,
                        point_buffer,
                        max_fragments as usize,
                        fragment_buffer,
                    )
                }
            })
        })
    })
}

pub unsafe extern "C" fn SwipeBegin(this_time: f32, life: f32, shader: qhandle_t) {
    guard_void(|| {
        with(|r| {
            if let Some(prev) = r.submission.active_swipe.take()
                && prev.points.len() >= 2
                && r.submission.swipes.len() < 32
            {
                r.submission.swipes.push(prev);
            }
            if shader > 0
                && life > 0.
                && life.is_finite()
                && this_time.is_finite()
                && r.submission.swipes.len() < 32
            {
                r.submission.active_swipe = Some(Swipe {
                    time: this_time,
                    life,
                    shader,
                    points: Vec::new(),
                });
            }
        });
    });
}

pub unsafe extern "C" fn SwipePoint(point1: *mut vec_t, point2: *mut vec_t, time: f32) {
    guard_void(|| {
        let (Some(&p1), Some(&p2)) = (unsafe { point1.cast::<V3>().as_ref() }, unsafe {
            point2.cast::<V3>().as_ref()
        }) else {
            return;
        };
        if !time.is_finite() || !p1.iter().chain(&p2).all(|v| v.is_finite()) {
            return;
        }
        with(|r| {
            if let Some(swipe) = r.submission.active_swipe.as_mut()
                && swipe.points.len() < 1024
            {
                swipe.points.push((p1, p2, time));
            }
        });
    });
}

pub unsafe extern "C" fn SwipeEnd() {
    guard_void(|| {
        with(|r| {
            if let Some(swipe) = r.submission.active_swipe.take()
                && swipe.points.len() >= 2
                && r.submission.swipes.len() < 32
            {
                r.submission.swipes.push(swipe);
            }
        });
    });
}

fn apply_noworldmodel_lighting_slices(
    skinned_lights: impl IntoIterator<Item = (u32, [u8; 4])>,
    entity_lights: &mut [GpuEntityLighting],
    models: &mut [(crate::tiki::Batch, i32, [u8; 4])],
) {
    for (light_offset, shader_rgba) in skinned_lights {
        if let Some(lit) = entity_lights.get_mut(light_offset as usize) {
            *lit = GpuEntityLighting::unlit(shader_rgba);
        }
    }
    for (batch, _, shader_rgba) in models {
        batch.set_unlit_color(*shader_rgba);
    }
}

fn apply_noworldmodel_lighting(input: &mut Submission) {
    apply_noworldmodel_lighting_slices(
        input
            .skinned_models
            .iter()
            .map(|sub| (sub.light_offset, sub.shader_rgba)),
        &mut input.entity_lights,
        &mut input.models,
    );
}

pub unsafe extern "C" fn RenderScene(rd: *const refdef_t) {
    guard_void(|| {
        if let Some(rd) = unsafe { rd.as_ref() } {
            with(|r| {
                if r.awaiting_first_3d_frame && r.first_3d_scene_start.is_none() {
                    r.first_3d_scene_start = Some(std::time::Instant::now());
                }
                r.ui.gpu.flush_upload_batch();
                let mut input = std::mem::take(&mut r.submission);
                ENTITY_LOOKUP.with(|cell| cell.borrow_mut().reset_sub());
                if rd.rdflags & 1 != 0 {
                    apply_noworldmodel_lighting(&mut input);
                }
                let mut debug_lines = if rd.rdflags & 1 == 0 {
                    std::mem::take(&mut r.debug_lines)
                } else {
                    Vec::new()
                };
                let mut sky_input = RENDER_SCRATCH.with(|cell| {
                    let mut s = std::mem::take(&mut cell.borrow_mut().sky_submission);
                    s.clear();
                    s
                });
                let has_sky_models = input
                    .models
                    .iter()
                    .any(|(_, fx, _)| fx & RF_SKYENTITY as i32 != 0);
                if has_sky_models {
                    for item in input
                        .models
                        .extract_if(.., |(_, fx, _)| *fx & RF_SKYENTITY as i32 != 0)
                    {
                        sky_input.models.push(item);
                    }
                }
                let has_sky_skinned = input
                    .skinned_models
                    .iter()
                    .any(|m| m.renderfx & RF_SKYENTITY as i32 != 0);
                if has_sky_skinned {
                    for mut m in input
                        .skinned_models
                        .extract_if(.., |m| m.renderfx & RF_SKYENTITY as i32 != 0)
                    {
                        let pass_start = sky_input.skinned_passes.len() as u32;
                        if let Some(slice) = input
                            .skinned_passes
                            .get(m.pass_start as usize..m.pass_end as usize)
                        {
                            sky_input.skinned_passes.extend_from_slice(slice);
                            m.pass_start = pass_start;
                            m.pass_end = sky_input.skinned_passes.len() as u32;
                        }
                        let bone_start = sky_input.bones.len() as u32;
                        let bone_end = m.bone_offset.saturating_add(m.bone_count) as usize;
                        if let Some(slice) = input.bones.get(m.bone_offset as usize..bone_end) {
                            sky_input.bones.extend_from_slice(slice);
                            m.bone_offset = bone_start;
                        }
                        if m.morph_offset != u32::MAX && m.morph_count > 0 {
                            let morph_start = sky_input.morph_weights.len() as u32;
                            let morph_end = m.morph_offset.saturating_add(m.morph_count) as usize;
                            if let Some(slice) =
                                input.morph_weights.get(m.morph_offset as usize..morph_end)
                            {
                                sky_input.morph_weights.extend_from_slice(slice);
                                m.morph_offset = morph_start;
                            }
                        }
                        let light_idx = sky_input.entity_lights.len() as u32;
                        if let Some(&lit) = input.entity_lights.get(m.light_offset as usize) {
                            sky_input.entity_lights.push(lit);
                            m.light_offset = light_idx;
                        }
                        sky_input.skinned_models.push(m);
                    }
                }
                if let Some((scene, portal)) = render(r, &mut input, &debug_lines, rd, false) {
                    if portal && rd.sky_portal != 0 {
                        let mut sky = *rd;
                        sky.vieworg = rd.sky_origin;
                        sky.viewaxis = array::from_fn(|i| {
                            array::from_fn(|j| {
                                (0..3).map(|k| rd.viewaxis[i][k] * rd.sky_axis[k][j]).sum()
                            })
                        });
                        sky.farplane_distance = rd.skybox_farplane as f32;
                        sky.farplane_bias = if rd.farplane_distance > 0. {
                            rd.farplane_bias * sky.farplane_distance / rd.farplane_distance
                        } else {
                            0.
                        };
                        sky.farclipOverride = 0.;
                        if let Some((background, _)) = render(r, &mut sky_input, &[], &sky, true) {
                            r.ui.push_scene(background);
                        }
                    }
                    r.ui.push_scene(scene);
                }
                // Preserve Submission & debug_lines Vec capacities across frames.
                sky_input.clear();
                RENDER_SCRATCH.with(|cell| cell.borrow_mut().sky_submission = sky_input);
                if rd.rdflags & 1 == 0 {
                    debug_lines.clear();
                    r.debug_lines = debug_lines;
                }
                input.clear();
                r.submission = input;
            });
        }
    });
}
fn viewport(rd: &refdef_t, logical: [i32; 2], drawable: [u32; 2]) -> Option<[u32; 4]> {
    let edge = |x: i64, i: usize| {
        ((x as f64 * drawable[i] as f64 / logical[i].max(1) as f64).round())
            .clamp(0., drawable[i] as f64) as u32
    };
    let x = edge(rd.x.into(), 0);
    let y = edge(rd.y.into(), 1);
    let right = edge(i64::from(rd.x) + i64::from(rd.width), 0);
    let bottom = edge(i64::from(rd.y) + i64::from(rd.height), 1);
    (right > x && bottom > y).then(|| [x, y, right - x, bottom - y])
}
fn center_distance(b: Bounds, rd: &refdef_t) -> f32 {
    dot(
        array::from_fn(|i| (b.0[i] + b.1[i]) * 0.5 - rd.vieworg[i]),
        rd.viewaxis[0],
    )
}

#[inline]
fn push_poly_indexed(
    vs: &mut Vec<Vertex>,
    indices: &mut Vec<u32>,
    vertices: &[Vertex],
) -> Range<u32> {
    let start = indices.len() as u32;
    let n = vertices.len();
    if n < 3 {
        return start..start;
    }
    let base = vs.len() as u32;
    vs.extend_from_slice(vertices);
    if n == 4 {
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    } else {
        indices.reserve((n - 2) * 3);
        for i in 1..n as u32 - 1 {
            indices.extend_from_slice(&[base, base + i, base + i + 1]);
        }
    }
    start..indices.len() as u32
}

fn swipe_quads(swipe: &Swipe) -> Vec<[Vertex; 4]> {
    if swipe.life <= 0. || !swipe.life.is_finite() || swipe.points.len() < 2 {
        return Vec::new();
    }
    let oo_life = 1. / swipe.life;
    let valid: Vec<(V3, V3, u8)> = swipe
        .points
        .iter()
        .filter_map(|&(p1, p2, t)| {
            let f = 1. - (swipe.time - t) * oo_life;
            (f > 0. && swipe.time >= t).then(|| {
                let a = (f.clamp(0., 1.) * 255.).round() as u8;
                (p1, p2, a)
            })
        })
        .collect();
    if valid.len() < 2 {
        return Vec::new();
    }
    let denom = (valid.len() - 1) as f32;
    let mut quads = Vec::with_capacity(valid.len() - 1);
    for i in 0..valid.len() - 1 {
        let (a1, a2, ca) = valid[i];
        let (b1, b2, cb) = valid[i + 1];
        let u0 = i as f32 / denom;
        let u1 = (i + 1) as f32 / denom;
        quads.push([
            Vertex {
                xyz: a1,
                uv: [u0, 0.],
                lm: [0.; 2],
                color: [ca; 4],
            },
            Vertex {
                xyz: a2,
                uv: [u0, 1.],
                lm: [0.; 2],
                color: [ca; 4],
            },
            Vertex {
                xyz: b2,
                uv: [u1, 1.],
                lm: [0.; 2],
                color: [cb; 4],
            },
            Vertex {
                xyz: b1,
                uv: [u1, 0.],
                lm: [0.; 2],
                color: [cb; 4],
            },
        ]);
    }
    quads
}

fn debug_line_quad(line: &FrameDebugLine, rd: &refdef_t) -> Option<[Vertex; 4]> {
    let axis: V3 = array::from_fn(|i| line.end[i] - line.start[i]);
    if dot(axis, axis) <= f32::EPSILON {
        return None;
    }
    let mid: V3 = array::from_fn(|i| 0.5 * (line.start[i] + line.end[i]));
    let eye: V3 = array::from_fn(|i| rd.vieworg[i] - mid[i]);
    let side = normalize(cross(axis, eye)).or_else(|| normalize(rd.viewaxis[1]))?;
    let dist = dot(array::from_fn(|i| mid[i] - rd.vieworg[i]), rd.viewaxis[0])
        .abs()
        .max(1.);
    let half_w = (dist * 0.0025).clamp(0.15, 4.);
    let color = line.color.map(|c| (c.clamp(0., 1.) * 255.).round() as u8);
    let offset = |p: V3, sign: f32| array::from_fn(|i| p[i] + side[i] * sign * half_w);
    Some([
        Vertex {
            xyz: offset(line.start, -1.),
            uv: [0., 0.],
            lm: [0.; 2],
            color,
        },
        Vertex {
            xyz: offset(line.end, -1.),
            uv: [1., 0.],
            lm: [0.; 2],
            color,
        },
        Vertex {
            xyz: offset(line.end, 1.),
            uv: [1., 1.],
            lm: [0.; 2],
            color,
        },
        Vertex {
            xyz: offset(line.start, 1.),
            uv: [0., 1.],
            lm: [0.; 2],
            color,
        },
    ])
}

fn compute_vertex_normals_into(vs: &[Vertex], indices: &[u32], out: &mut Vec<V3>) {
    out.clear();
    out.resize(vs.len(), [0.0f32; 3]);
    for &[i0, i1, i2] in indices.as_chunks::<3>().0 {
        let (a, b, c) = (
            vs[i0 as usize].xyz,
            vs[i1 as usize].xyz,
            vs[i2 as usize].xyz,
        );
        let e1 = [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
        let e2 = [c[0] - b[0], c[1] - b[1], c[2] - b[2]];
        let n = cross(e1, e2);
        for idx in [i0, i1, i2] {
            let dst = &mut out[idx as usize];
            dst[0] += n[0];
            dst[1] += n[1];
            dst[2] += n[2];
        }
    }
    for n in out.iter_mut() {
        *n = normalize(*n).unwrap_or([0., 0., 1.]);
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_deforms_cpu_with_scratch(
    vs: &mut Vec<Vertex>,
    indices: &mut Vec<u32>,
    normals: &mut Vec<V3>,
    alt_vs: &mut Vec<Vertex>,
    alt_indices: &mut Vec<u32>,
    deforms: &[Deform],
    seconds: f64,
    rd: &refdef_t,
) -> bool {
    let mut force_two_sided = false;
    for deform in deforms {
        match *deform {
            Deform::Move { dir, wave } => {
                let scale = wave.eval(seconds);
                let delta = dir.map(|c| c * scale);
                for v in vs.iter_mut() {
                    for (dst, d) in v.xyz.iter_mut().zip(delta) {
                        *dst += d;
                    }
                }
            }
            Deform::Wave { div, wave } => {
                compute_vertex_normals_into(vs, indices, normals);
                let spread = if div != 0. && div.is_finite() {
                    1. / div
                } else {
                    100.
                };
                if wave.frequency == 0. {
                    let scale = wave.eval(seconds);
                    for (v, n) in vs.iter_mut().zip(normals.iter()) {
                        for (dst, &nk) in v.xyz.iter_mut().zip(n) {
                            *dst += nk * scale;
                        }
                    }
                } else {
                    for (v, n) in vs.iter_mut().zip(normals.iter()) {
                        let off = (v.xyz[0] + v.xyz[1] + v.xyz[2]) * spread;
                        let mut w = wave;
                        w.phase += off;
                        let scale = w.eval(seconds);
                        for (dst, &nk) in v.xyz.iter_mut().zip(n) {
                            *dst += nk * scale;
                        }
                    }
                }
            }
            Deform::Bulge {
                width,
                height,
                speed,
            } => {
                compute_vertex_normals_into(vs, indices, normals);
                let now = seconds as f32 * speed;
                for (v, n) in vs.iter_mut().zip(normals.iter()) {
                    let phase = (v.uv[0] * width + now).rem_euclid(1.) * std::f32::consts::TAU;
                    let scale = phase.sin() * height;
                    for (dst, &nk) in v.xyz.iter_mut().zip(n) {
                        *dst += nk * scale;
                    }
                }
            }
            Deform::AutoSprite => {
                force_two_sided = true;
                alt_vs.clear();
                alt_indices.clear();
                let quads = indices.len() / 6;
                alt_vs.reserve(quads * 4);
                alt_indices.reserve(quads * 6);
                for pair in indices.as_chunks::<6>().0 {
                    let mut ids = *pair;
                    ids.sort_unstable();
                    let mut unique = ids
                        .into_iter()
                        .enumerate()
                        .filter_map(|(i, id)| (i == 0 || ids[i - 1] != id).then_some(id));
                    let [Some(a), Some(b), Some(c), Some(d)] = array::from_fn(|_| unique.next())
                    else {
                        continue;
                    };
                    if unique.next().is_some() {
                        continue;
                    }
                    let corners = [a, b, c, d].map(|i| vs[i as usize].xyz);
                    let color = vs[a as usize].color;
                    let center: V3 =
                        array::from_fn(|i| corners.iter().map(|v| v[i]).sum::<f32>() * 0.25);
                    let delta = array::from_fn(|i| corners[0][i] - center[i]);
                    let radius = dot(delta, delta).sqrt() * std::f32::consts::FRAC_1_SQRT_2;
                    let base = alt_vs.len() as u32;
                    for uv in [[0., 0.], [1., 0.], [1., 1.], [0., 1.]] {
                        alt_vs.push(Vertex {
                            xyz: array::from_fn(|i| {
                                center[i]
                                    + radius
                                        * ((1. - 2. * uv[0]) * rd.viewaxis[1][i]
                                            + (1. - 2. * uv[1]) * rd.viewaxis[2][i])
                            }),
                            uv,
                            lm: [0.; 2],
                            color,
                        });
                    }
                    alt_indices.extend_from_slice(&[
                        base,
                        base + 1,
                        base + 2,
                        base,
                        base + 2,
                        base + 3,
                    ]);
                }
                if !alt_indices.is_empty() {
                    std::mem::swap(vs, alt_vs);
                    std::mem::swap(indices, alt_indices);
                }
            }
            Deform::AutoSprite2 => {
                force_two_sided = true;
                const EDGE_VERTS: [[usize; 2]; 6] =
                    [[0, 1], [0, 3], [0, 2], [1, 3], [1, 2], [3, 2]];
                alt_vs.clear();
                alt_indices.clear();
                let quads = indices.len() / 6;
                alt_vs.reserve(quads * 4);
                alt_indices.reserve(quads * 6);
                for pair in indices.as_chunks::<6>().0 {
                    let mut uniq = [0u32; 4];
                    let mut uniq_len = 0usize;
                    let mut local_idx = [0u32; 6];
                    let mut valid = true;
                    for (slot, &id) in pair.iter().enumerate() {
                        if let Some(pos) = uniq[..uniq_len].iter().position(|&u| u == id) {
                            local_idx[slot] = pos as u32;
                        } else if uniq_len < 4 {
                            uniq[uniq_len] = id;
                            local_idx[slot] = uniq_len as u32;
                            uniq_len += 1;
                        } else {
                            valid = false;
                            break;
                        }
                    }
                    if !valid || uniq_len != 4 {
                        continue;
                    }
                    let mut quad = uniq.map(|i| vs[i as usize]);
                    let mut short_nums = [0usize; 2];
                    let mut short_lens = [f32::INFINITY; 2];
                    let mut long_nums = [0usize; 2];
                    let mut long_lens = [0.0f32; 2];
                    for (j, &[ea, eb]) in EDGE_VERTS.iter().enumerate() {
                        let d: V3 = array::from_fn(|k| quad[ea].xyz[k] - quad[eb].xyz[k]);
                        let len_sq = dot(d, d);
                        if len_sq < short_lens[0] {
                            short_nums[1] = short_nums[0];
                            short_lens[1] = short_lens[0];
                            short_nums[0] = j;
                            short_lens[0] = len_sq;
                        } else if len_sq < short_lens[1] {
                            short_nums[1] = j;
                            short_lens[1] = len_sq;
                        }
                        if len_sq > long_lens[0] {
                            long_nums[1] = long_nums[0];
                            long_lens[1] = long_lens[0];
                            long_nums[0] = j;
                            long_lens[0] = len_sq;
                        } else if len_sq > long_lens[1] {
                            long_nums[1] = j;
                            long_lens[1] = len_sq;
                        }
                    }
                    let e_s0 = EDGE_VERTS[short_nums[0]];
                    let e_s1 = EDGE_VERTS[short_nums[1]];
                    let e_l0 = EDGE_VERTS[long_nums[0]];
                    let e_l1 = EDGE_VERTS[long_nums[1]];
                    let mid0: V3 =
                        array::from_fn(|k| 0.5 * (quad[e_s0[0]].xyz[k] + quad[e_s0[1]].xyz[k]));
                    let mid1: V3 =
                        array::from_fn(|k| 0.5 * (quad[e_s1[0]].xyz[k] + quad[e_s1[1]].xyz[k]));
                    let major: V3 = array::from_fn(|k| mid1[k] - mid0[k]);
                    if let Some(minor) = normalize(cross(major, rd.viewaxis[0])) {
                        let first_on_left = e_s0[0] == e_l0[0] || e_s0[0] == e_l0[1];
                        let second_on_left = e_s1[0] == e_l1[0] || e_s1[0] == e_l1[1];
                        let (i1, i2) = (e_s0[0], e_s0[1]);
                        let (i3, i4) = if first_on_left == second_on_left {
                            (e_s1[0], e_s1[1])
                        } else {
                            (e_s1[1], e_s1[0])
                        };
                        let half0 = short_lens[0].sqrt() * 0.5;
                        let half1 = short_lens[1].sqrt() * 0.5;
                        for k in 0..3 {
                            quad[i1].xyz[k] = mid0[k] - half0 * minor[k];
                            quad[i2].xyz[k] = mid0[k] + half0 * minor[k];
                            quad[i3].xyz[k] = mid1[k] - half1 * minor[k];
                            quad[i4].xyz[k] = mid1[k] + half1 * minor[k];
                        }
                    }
                    let base = alt_vs.len() as u32;
                    alt_vs.extend_from_slice(&quad);
                    alt_indices.extend(local_idx.into_iter().map(|i| base + i));
                }
                if !alt_indices.is_empty() {
                    std::mem::swap(vs, alt_vs);
                    std::mem::swap(indices, alt_indices);
                }
            }
        }
    }
    force_two_sided
}

#[cfg(test)]
fn apply_deforms_cpu(
    vs: &mut Vec<Vertex>,
    indices: &mut Vec<u32>,
    deforms: &[Deform],
    seconds: f64,
    rd: &refdef_t,
) -> bool {
    let mut normals = Vec::new();
    let mut alt_vs = Vec::new();
    let mut alt_indices = Vec::new();
    apply_deforms_cpu_with_scratch(
        vs,
        indices,
        &mut normals,
        &mut alt_vs,
        &mut alt_indices,
        deforms,
        seconds,
        rd,
    )
}

struct StageEmitSpec {
    layer: Layer,
    shader: i32,
    shader_start: f32,
    lm: LmSource,
    indices: Range<u32>,
    cull_override: Option<CullMode>,
    force_polygon_offset: bool,
    blend_override: Option<Blend>,
}

struct EmitCtx<'a> {
    r: &'a Renderer,
    map: Option<&'a Map>,
    white: &'a wgpu::BindGroup,
    rd_seconds: f64,
    draws: Vec<Draw>,
    instances: Vec<DrawInstance>,
    has_skinned_draws: bool,
}

impl<'a> EmitCtx<'a> {
    fn emit_stages(
        &mut self,
        spec: StageEmitSpec,
        mut push_instances: impl FnMut(
            &mut Vec<DrawInstance>,
            [f32; 4],
            [f32; 4],
            TcGen,
        ) -> (DrawSource, Range<u32>),
    ) {
        if spec.indices.is_empty() {
            return;
        }
        let meta = self.r.shader_meta(spec.shader);
        let seconds = (self.rd_seconds - f64::from(spec.shader_start)).max(0.);
        let cull = if matches!(spec.layer, Layer::Sky | Layer::ShadowFinish) {
            CullMode::None
        } else {
            spec.cull_override.unwrap_or(meta.cull)
        };
        let polygon_offset = spec.force_polygon_offset || meta.polygon_offset;
        let lm_bind: Option<&wgpu::BindGroup> = match spec.lm {
            LmSource::None => None,
            LmSource::Atlas(_) => self.map.and_then(|m| m.lightmap_atlas.as_ref()),
            LmSource::Page(i) => self.map.and_then(|m| m.maps.get(i).and_then(Option::as_ref)),
        };

        if let Some(stages) = self.r.shader_stages(spec.shader) {
            for stage in stages {
                let def = &stage.definition;
                let h = stage.handles[def.frame(seconds, stage.handles.len())];
                let (uv_row0, uv_row1) =
                    DrawInstance::uv_rows(def.uv_matrix(seconds), def.turb(seconds));
                let use_lm = def.lightmap && lm_bind.is_some();
                let lightmap = if use_lm { lm_bind.unwrap() } else { self.white }.clone();
                let (source, inst_range) =
                    push_instances(&mut self.instances, uv_row0, uv_row1, def.tc_gen);
                if matches!(source, DrawSource::Skinned(_)) {
                    self.has_skinned_draws = true;
                }
                self.draws.push(Draw {
                    uv_row0,
                    uv_row1,
                    tc_gen: def.tc_gen,
                    cull,
                    polygon_offset,
                    layer: spec.layer,
                    source,
                    indices: spec.indices.clone(),
                    instance_range: Some(inst_range),
                    diffuse: self.r.diffuse_group(h).clone(),
                    lightmap,
                    has_lightmap: use_lm,
                    blend: spec.blend_override.unwrap_or(def.blend),
                    alpha: def.test,
                });
            }
        } else {
            let blend = spec.blend_override.unwrap_or(Blend::OPAQUE);
            let use_lm = lm_bind.is_some();
            let lightmap = lm_bind.unwrap_or(self.white).clone();
            let (source, inst_range) = push_instances(
                &mut self.instances,
                DrawInstance::IDENTITY_UV_ROW0,
                DrawInstance::IDENTITY_UV_ROW1,
                TcGen::Base,
            );
            if matches!(source, DrawSource::Skinned(_)) {
                self.has_skinned_draws = true;
            }
            self.draws.push(Draw {
                uv_row0: DrawInstance::IDENTITY_UV_ROW0,
                uv_row1: DrawInstance::IDENTITY_UV_ROW1,
                tc_gen: TcGen::Base,
                cull,
                polygon_offset,
                layer: spec.layer,
                source,
                indices: spec.indices,
                instance_range: Some(inst_range),
                diffuse: self.r.diffuse_group(spec.shader).clone(),
                lightmap,
                has_lightmap: use_lm,
                blend,
                alpha: AlphaTest::None,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_surface_list(
        &mut self,
        list: &[Surface],
        is_transparent: bool,
        rd: &refdef_t,
        dynamic_vs: &mut Vec<Vertex>,
        dynamic_staging_indices: &[u32],
        dynamic_final_indices: &mut Vec<u32>,
        world_merged_indices: &mut Vec<u32>,
        deform_scratch: &mut DeformScratch,
    ) {
        let mut idx = 0;
        while idx < list.len() {
            let s = &list[idx];
            let meta = self.r.shader_meta(s.shader);
            let single_stage_or_opaque = !is_transparent
                || self
                    .r
                    .shader_stages(s.shader)
                    .is_none_or(|st| st.len() <= 1);

            // Coalesce consecutive Dynamic surfaces sharing render state (even after depth sorting).
            if matches!(s.source, SurfaceSource::Dynamic)
                && !meta.has_cpu_deform
                && single_stage_or_opaque
            {
                let start = dynamic_final_indices.len() as u32;
                if let Some(slice) =
                    dynamic_staging_indices.get(s.range.start as usize..s.range.end as usize)
                {
                    dynamic_final_indices.extend_from_slice(slice);
                }
                let start_bits = s.shader_start.to_bits();
                let mut next = idx + 1;
                while next < list.len() {
                    let n = &list[next];
                    if matches!(n.source, SurfaceSource::Dynamic)
                        && n.layer == s.layer
                        && n.shader == s.shader
                        && n.shader_start.to_bits() == start_bits
                        && n.cull_override == s.cull_override
                        && n.force_polygon_offset == s.force_polygon_offset
                        && n.blend_override == s.blend_override
                    {
                        if let Some(slice) = dynamic_staging_indices
                            .get(n.range.start as usize..n.range.end as usize)
                        {
                            dynamic_final_indices.extend_from_slice(slice);
                        }
                        next += 1;
                    } else {
                        break;
                    }
                }
                let end = dynamic_final_indices.len() as u32;
                let move_delta = (meta.has_any_deform && !meta.has_cpu_deform).then(|| {
                    let secs = (self.rd_seconds - f64::from(s.shader_start)).max(0.);
                    eval_move_deform(&meta.deforms, secs)
                });
                let spec = StageEmitSpec {
                    layer: s.layer,
                    shader: s.shader,
                    shader_start: s.shader_start,
                    lm: s.lm,
                    indices: start..end,
                    cull_override: s.cull_override,
                    force_polygon_offset: s.force_polygon_offset,
                    blend_override: s.blend_override,
                };
                self.emit_stages(spec, |instances, uv0, uv1, tc| {
                    let i = instances.len() as u32;
                    if let Some(delta) = move_delta {
                        instances.push(DrawInstance::transformed(
                            translation_matrix(delta),
                            uv0,
                            uv1,
                            tc,
                        ));
                    } else {
                        instances.push(DrawInstance::world(uv0, uv1, tc));
                    }
                    (DrawSource::Dynamic, i..i + 1)
                });
                idx = next;
                continue;
            }

            // Coalesce consecutive non-deformed World surfaces (e.g. adjacent transparent BSP faces).
            if matches!(s.source, SurfaceSource::World)
                && !meta.has_any_deform
                && single_stage_or_opaque
                && let Some(m) = self.map
            {
                let lm_slot = s.lm.bucket_slot();
                let start_bits = s.shader_start.to_bits();
                let mut next = idx + 1;
                while next < list.len() {
                    let n = &list[next];
                    if matches!(n.source, SurfaceSource::World)
                        && n.layer == s.layer
                        && n.shader == s.shader
                        && n.lm.bucket_slot() == lm_slot
                        && n.shader_start.to_bits() == start_bits
                        && n.cull_override == s.cull_override
                        && n.force_polygon_offset == s.force_polygon_offset
                        && n.blend_override == s.blend_override
                    {
                        next += 1;
                    } else {
                        break;
                    }
                }
                if next > idx + 1 {
                    let merged_start = world_merged_indices.len() as u32;
                    for item in &list[idx..next] {
                        if let Some(slice) =
                            m.bsp.indices.get(item.range.start as usize..item.range.end as usize)
                        {
                            world_merged_indices.extend_from_slice(slice);
                        }
                    }
                    let merged_end = world_merged_indices.len() as u32;
                    let spec = StageEmitSpec {
                        layer: s.layer,
                        shader: s.shader,
                        shader_start: s.shader_start,
                        lm: s.lm,
                        indices: merged_start..merged_end,
                        cull_override: s.cull_override,
                        force_polygon_offset: s.force_polygon_offset,
                        blend_override: s.blend_override,
                    };
                    self.emit_stages(spec, |instances, uv0, uv1, tc| {
                        let i = instances.len() as u32;
                        instances.push(DrawInstance::world(uv0, uv1, tc));
                        (DrawSource::WorldMerged, i..i + 1)
                    });
                } else {
                    let spec = StageEmitSpec {
                        layer: s.layer,
                        shader: s.shader,
                        shader_start: s.shader_start,
                        lm: s.lm,
                        indices: s.range.clone(),
                        cull_override: s.cull_override,
                        force_polygon_offset: s.force_polygon_offset,
                        blend_override: s.blend_override,
                    };
                    self.emit_stages(spec, |instances, uv0, uv1, tc| {
                        let i = instances.len() as u32;
                        instances.push(DrawInstance::world(uv0, uv1, tc));
                        (DrawSource::World, i..i + 1)
                    });
                }
                idx = next;
                continue;
            }

            // General single-surface path (handles CPU deforms, Deform::Move, InlineModel, StaticProp, Skinned).
            let seconds = (self.rd_seconds - f64::from(s.shader_start)).max(0.);
            let mut cull_override = s.cull_override;

            if meta.has_cpu_deform {
                let extracted = match &s.source {
                    SurfaceSource::World => self
                        .map
                        .map(|m| (m.bsp.vertices.as_slice(), m.bsp.indices.as_slice(), None, true)),
                    SurfaceSource::InlineModel { matrix } => self.map.map(|m| {
                        (
                            m.bsp.vertices.as_slice(),
                            m.bsp.indices.as_slice(),
                            Some(*matrix),
                            true,
                        )
                    }),
                    SurfaceSource::Dynamic => {
                        Some((dynamic_vs.as_slice(), dynamic_staging_indices, None, false))
                    }
                    SurfaceSource::StaticProp { .. } | SurfaceSource::Skinned { .. } => None,
                };
                if let Some((src_vs, src_indices, xform, from_bsp)) = extracted
                    && let Some(idx_slice) =
                        src_indices.get(s.range.start as usize..s.range.end as usize)
                {
                    let atlas_remap = if from_bsp
                        && let LmSource::Atlas(lm_idx) = s.lm
                        && let Some(layout) = self.map.and_then(|m| m.lightmap_layout)
                    {
                        Some((layout, lm_idx))
                    } else {
                        None
                    };
                    let DeformScratch {
                        vs: local_vs,
                        indices: local_indices,
                        remap,
                        normals,
                        alt_vs,
                        alt_indices,
                    } = deform_scratch;
                    local_vs.clear();
                    local_indices.clear();
                    local_indices.reserve(idx_slice.len());
                    remap.reset();
                    for &vi in idx_slice {
                        let mapped = remap.get_or_insert_with(u64::from(vi), || {
                            let mut v = src_vs[vi as usize];
                            if let Some(mat) = xform {
                                v.xyz = transform_point(mat, v.xyz);
                            }
                            if let Some((layout, lm_idx)) = atlas_remap {
                                v.lm = layout.remap_uv(lm_idx, v.lm);
                            }
                            let id = local_vs.len() as u32;
                            local_vs.push(v);
                            id
                        });
                        local_indices.push(mapped);
                    }
                    let force_two_sided = apply_deforms_cpu_with_scratch(
                        local_vs,
                        local_indices,
                        normals,
                        alt_vs,
                        alt_indices,
                        &meta.deforms,
                        seconds,
                        rd,
                    );
                    if force_two_sided {
                        cull_override = Some(CullMode::None);
                    }
                    if !local_indices.is_empty() {
                        let base = dynamic_vs.len() as u32;
                        let start = dynamic_final_indices.len() as u32;
                        dynamic_vs.extend_from_slice(local_vs);
                        dynamic_final_indices.extend(local_indices.iter().map(|&i| base + i));
                        let end = dynamic_final_indices.len() as u32;
                        let spec = StageEmitSpec {
                            layer: s.layer,
                            shader: s.shader,
                            shader_start: s.shader_start,
                            lm: s.lm,
                            indices: start..end,
                            cull_override,
                            force_polygon_offset: s.force_polygon_offset,
                            blend_override: s.blend_override,
                        };
                        self.emit_stages(spec, |instances, uv0, uv1, tc| {
                            let i = instances.len() as u32;
                            instances.push(DrawInstance::world(uv0, uv1, tc));
                            (DrawSource::Dynamic, i..i + 1)
                        });
                        idx += 1;
                        continue;
                    }
                }
            }

            let move_delta = (meta.has_any_deform && !meta.has_cpu_deform)
                .then(|| eval_move_deform(&meta.deforms, seconds));

            match &s.source {
                SurfaceSource::World => {
                    let spec = StageEmitSpec {
                        layer: s.layer,
                        shader: s.shader,
                        shader_start: s.shader_start,
                        lm: s.lm,
                        indices: s.range.clone(),
                        cull_override,
                        force_polygon_offset: s.force_polygon_offset,
                        blend_override: s.blend_override,
                    };
                    self.emit_stages(spec, |instances, uv0, uv1, tc| {
                        let i = instances.len() as u32;
                        if let Some(delta) = move_delta {
                            instances.push(DrawInstance::transformed(
                                translation_matrix(delta),
                                uv0,
                                uv1,
                                tc,
                            ));
                        } else {
                            instances.push(DrawInstance::world(uv0, uv1, tc));
                        }
                        (DrawSource::World, i..i + 1)
                    });
                }
                SurfaceSource::Dynamic => {
                    let start = dynamic_final_indices.len() as u32;
                    if let Some(slice) =
                        dynamic_staging_indices.get(s.range.start as usize..s.range.end as usize)
                    {
                        dynamic_final_indices.extend_from_slice(slice);
                    }
                    let end = dynamic_final_indices.len() as u32;
                    let spec = StageEmitSpec {
                        layer: s.layer,
                        shader: s.shader,
                        shader_start: s.shader_start,
                        lm: s.lm,
                        indices: start..end,
                        cull_override,
                        force_polygon_offset: s.force_polygon_offset,
                        blend_override: s.blend_override,
                    };
                    self.emit_stages(spec, |instances, uv0, uv1, tc| {
                        let i = instances.len() as u32;
                        if let Some(delta) = move_delta {
                            instances.push(DrawInstance::transformed(
                                translation_matrix(delta),
                                uv0,
                                uv1,
                                tc,
                            ));
                        } else {
                            instances.push(DrawInstance::world(uv0, uv1, tc));
                        }
                        (DrawSource::Dynamic, i..i + 1)
                    });
                }
                SurfaceSource::InlineModel { matrix } => {
                    let mut mat = *matrix;
                    if let Some(delta) = move_delta {
                        for k in 0..3 {
                            mat[3][k] += delta[k];
                        }
                    }
                    let spec = StageEmitSpec {
                        layer: s.layer,
                        shader: s.shader,
                        shader_start: s.shader_start,
                        lm: s.lm,
                        indices: s.range.clone(),
                        cull_override,
                        force_polygon_offset: s.force_polygon_offset,
                        blend_override: s.blend_override,
                    };
                    self.emit_stages(spec, |instances, uv0, uv1, tc| {
                        let i = instances.len() as u32;
                        instances.push(DrawInstance::transformed(mat, uv0, uv1, tc));
                        (DrawSource::World, i..i + 1)
                    });
                }
                SurfaceSource::StaticProp {
                    mesh,
                    vertex_base,
                    matrix,
                    color_offset,
                } => {
                    let mut mat = *matrix;
                    if let Some(delta) = move_delta {
                        for k in 0..3 {
                            mat[3][k] += delta[k];
                        }
                    }
                    let spec = StageEmitSpec {
                        layer: s.layer,
                        shader: s.shader,
                        shader_start: s.shader_start,
                        lm: LmSource::None,
                        indices: s.range.clone(),
                        cull_override,
                        force_polygon_offset: s.force_polygon_offset,
                        blend_override: s.blend_override,
                    };
                    self.emit_stages(spec, |instances, uv0, uv1, tc| {
                        let i = instances.len() as u32;
                        instances.push(DrawInstance::static_prop_with_base(
                            mat,
                            *color_offset,
                            *vertex_base,
                            uv0,
                            uv1,
                            tc,
                        ));
                        (DrawSource::Mesh(mesh.clone()), i..i + 1)
                    });
                }
                SurfaceSource::Skinned {
                    mesh,
                    matrix,
                    morph_offset,
                    bone_offset,
                    light_offset,
                } => {
                    let mut mat = *matrix;
                    if let Some(delta) = move_delta {
                        for k in 0..3 {
                            mat[3][k] += delta[k];
                        }
                    }
                    let spec = StageEmitSpec {
                        layer: s.layer,
                        shader: s.shader,
                        shader_start: s.shader_start,
                        lm: LmSource::None,
                        indices: s.range.clone(),
                        cull_override,
                        force_polygon_offset: s.force_polygon_offset,
                        blend_override: s.blend_override,
                    };
                    self.emit_stages(spec, |instances, uv0, uv1, tc| {
                        let i = instances.len() as u32;
                        instances.push(DrawInstance::skinned_with_morphs(
                            mat,
                            *morph_offset,
                            *bone_offset,
                            *light_offset,
                            uv0,
                            uv1,
                            tc,
                        ));
                        (DrawSource::Skinned(mesh.clone()), i..i + 1)
                    });
                }
            }
            idx += 1;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn push_classified_surface(
    r: &Renderer,
    surf: Surface,
    other_solid_world: &mut Vec<Surface>,
    other_alpha_world: &mut Vec<Surface>,
    trans_world: &mut Vec<Surface>,
    vm_solid: &mut Vec<Surface>,
    vm_alpha: &mut Vec<Surface>,
    vm_trans: &mut Vec<Surface>,
) {
    let pass = classify_world_pass(r, surf.shader, surf.blend_override);
    match (surf.layer, pass) {
        (Layer::Viewmodel, WorldPass::SolidOpaque) => vm_solid.push(surf),
        (Layer::Viewmodel, WorldPass::AlphaTestOpaque) => vm_alpha.push(surf),
        (Layer::Viewmodel, WorldPass::Transparent) => vm_trans.push(surf),
        (_, WorldPass::SolidOpaque) => other_solid_world.push(surf),
        (_, WorldPass::AlphaTestOpaque) => other_alpha_world.push(surf),
        (_, WorldPass::Transparent) => trans_world.push(surf),
    }
}

fn render(
    r: &Renderer,
    input: &mut Submission,
    debug_lines: &[FrameDebugLine],
    rd: &refdef_t,
    portal_view: bool,
) -> Option<(Scene, bool)> {
    if !r.ui.visible {
        return None;
    }
    let mut view = *rd;
    let fog = r.fog.apply(&mut view, portal_view);
    let rd = &view;
    let camera = Camera::new(rd, r.fog.near())?;
    let viewport = viewport(rd, r.ui.gpu.logical, r.ui.gpu.drawable())?;
    let map = r.map.as_ref();
    let world = map.filter(|_| rd.rdflags & 1 == 0);
    let pvs_slot = usize::from(portal_view);

    RENDER_SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        scratch.begin_render();
        let cap_slot = if rd.rdflags & 1 != 0 {
            2
        } else if portal_view {
            1
        } else {
            0
        };
        let hint = scratch.cap_hints[cap_slot];
        let RenderScratch {
            pvs_cache,
            vis,
            cap_hints,
            vis_faces,
            vis_props,
            vis_deformed,
            world_stamp,
            world_shader_cache,
            world_direct_slots,
            world_page_map,
            world_buckets,
            world_face_nodes,
            active_solid_world_buckets,
            active_alpha_world_buckets,
            face_sort_buf,
            prop_stamp,
            prop_slots,
            prop_inst_nodes,
            active_solid_prop_surfs,
            active_alpha_prop_surfs,
            prop_sort_buf,
            skinned_batch_table,
            skinned_batches,
            skinned_inst_nodes,
            active_skinned_batches,
            skinned_sort_buf,
            other_solid_world,
            other_alpha_world,
            trans_world,
            vm_solid,
            vm_alpha,
            vm_trans,
            dynamic_staging_indices,
            deform_scratch,
            ..
        } = &mut *scratch;
        let world_stamp = *world_stamp;
        let prop_stamp = *prop_stamp;

        if let Some(m) = world {
            m.accel
                .compute_visible_leaves(&m.bsp, rd, &camera, pvs_slot, pvs_cache, vis);
        }

        let is_visible = |b: Bounds, vis: &mut VisScratch| -> bool {
            camera.sees(b)
                && world.is_none_or(|m| {
                    m.accel.intersects_visible_leaf_stamped(
                        b,
                        &vis.visible_leaves,
                        &vis.node_vis_stamp,
                        vis.frame_stamp,
                        &mut vis.stack,
                    )
                })
        };

        let mut dynamic_vs: Vec<Vertex> = if hint.dynamic_vertices > 0 {
            Vec::with_capacity(hint.dynamic_vertices)
        } else {
            Vec::new()
        };
        let mut total_world_merged_indices: usize = 0;
        let mut sky_index: Option<u32> = None;
        let mut portal = false;

        // 1. Collect visible BSP faces & terrain chunks into flat-indexed WorldMerged buckets
        //    (opaque, non-deformed) or per-surface lists (transparent / deformed).
        if let Some(m) = world {
            let num_bsp_sh = m.bsp.shaders.len();
            if world_shader_cache.len() < num_bsp_sh {
                world_shader_cache.resize(num_bsp_sh, (0, 0));
            }
            if world_direct_slots.len() < num_bsp_sh * 2 {
                world_direct_slots.resize(num_bsp_sh * 2, (0, 0));
            }
            m.accel.collect_visible_faces(&camera, vis, vis_faces);
            let mut add_world_face = |f: &crate::world::Face, uses_atlas: bool| {
                let bsp_sh = f.shader;
                let kind = m.kinds[bsp_sh];
                if kind != crate::sky::SurfaceKind::OpaqueCandidate {
                    if kind == crate::sky::SurfaceKind::Sky {
                        portal |= m.portals[bsp_sh];
                        let sky_slot = m.sky_for_shader[bsp_sh];
                        if sky_slot != u32::MAX {
                            sky_index = Some(sky_slot);
                        }
                    }
                    return;
                }
                if f.indices.is_empty() {
                    return;
                }
                let eff_sh = m.bsp_shader_canon[bsp_sh] as usize;
                let shader = m.shaders[eff_sh];
                let cache_entry = &mut world_shader_cache[eff_sh];
                let sh_tag = if cache_entry.0 == world_stamp {
                    cache_entry.1
                } else {
                    let pass = classify_world_pass(r, shader, None);
                    let has_deform = r.shader_meta(shader).has_any_deform;
                    let tag = match (pass, has_deform) {
                        (WorldPass::Transparent, _) => WORLD_SH_TRANS,
                        (WorldPass::SolidOpaque, false) => WORLD_SH_SOLID_BUCKET,
                        (WorldPass::AlphaTestOpaque, false) => WORLD_SH_ALPHA_BUCKET,
                        (WorldPass::SolidOpaque, true) => WORLD_SH_SOLID_DEFORM,
                        (WorldPass::AlphaTestOpaque, true) => WORLD_SH_ALPHA_DEFORM,
                    };
                    *cache_entry = (world_stamp, tag);
                    tag
                };
                if sh_tag == WORLD_SH_SOLID_BUCKET || sh_tag == WORLD_SH_ALPHA_BUCKET {
                    let dist_key = bounds_dist_sq_key(f.bounds, rd.vieworg);
                    let idx_count = f.indices.end - f.indices.start;
                    total_world_merged_indices += idx_count as usize;
                    let bucket_idx = match f.lightmap {
                        None => {
                            let slot = &mut world_direct_slots[eff_sh << 1];
                            if slot.0 == world_stamp {
                                slot.1 as usize
                            } else {
                                let idx = world_buckets.len();
                                world_buckets.push(WorldBucket {
                                    shader,
                                    lm: LmSource::None,
                                    min_dist_key: dist_key,
                                    head: u32::MAX,
                                    count: 0,
                                    total_indices: 0,
                                });
                                if sh_tag == WORLD_SH_SOLID_BUCKET {
                                    active_solid_world_buckets.push(idx as u32);
                                } else {
                                    active_alpha_world_buckets.push(idx as u32);
                                }
                                *slot = (world_stamp, idx as u32);
                                idx
                            }
                        }
                        Some(lm_idx) if uses_atlas => {
                            let slot = &mut world_direct_slots[(eff_sh << 1) | 1];
                            if slot.0 == world_stamp {
                                slot.1 as usize
                            } else {
                                let idx = world_buckets.len();
                                world_buckets.push(WorldBucket {
                                    shader,
                                    lm: LmSource::Atlas(lm_idx),
                                    min_dist_key: dist_key,
                                    head: u32::MAX,
                                    count: 0,
                                    total_indices: 0,
                                });
                                if sh_tag == WORLD_SH_SOLID_BUCKET {
                                    active_solid_world_buckets.push(idx as u32);
                                } else {
                                    active_alpha_world_buckets.push(idx as u32);
                                }
                                *slot = (world_stamp, idx as u32);
                                idx
                            }
                        }
                        Some(lm_idx) => {
                            let page_key = ((eff_sh as u64) << 32) | (lm_idx as u64);
                            world_page_map.get_or_insert_with(page_key, || {
                                let idx = world_buckets.len() as u32;
                                world_buckets.push(WorldBucket {
                                    shader,
                                    lm: LmSource::Page(lm_idx),
                                    min_dist_key: dist_key,
                                    head: u32::MAX,
                                    count: 0,
                                    total_indices: 0,
                                });
                                if sh_tag == WORLD_SH_SOLID_BUCKET {
                                    active_solid_world_buckets.push(idx);
                                } else {
                                    active_alpha_world_buckets.push(idx);
                                }
                                idx
                            }) as usize
                        }
                    };
                    let bucket = &mut world_buckets[bucket_idx];
                    if dist_key < bucket.min_dist_key {
                        bucket.min_dist_key = dist_key;
                    }
                    let node_idx = world_face_nodes.len() as u32;
                    world_face_nodes.push(WorldFaceNode {
                        dist_key,
                        start: f.indices.start,
                        end: f.indices.end,
                        next: bucket.head,
                    });
                    bucket.head = node_idx;
                    bucket.count += 1;
                    bucket.total_indices += idx_count;
                } else {
                    let lm = match f.lightmap {
                        Some(i) if uses_atlas => LmSource::Atlas(i),
                        Some(i) => LmSource::Page(i),
                        None => LmSource::None,
                    };
                    let surf = Surface {
                        shader_start: 0.,
                        range: f.indices.clone(),
                        shader,
                        lm,
                        layer: Layer::World,
                        source: SurfaceSource::World,
                        cull_override: None,
                        force_polygon_offset: false,
                        blend_override: None,
                        distance: center_distance(f.bounds, rd),
                    };
                    match sh_tag {
                        WORLD_SH_SOLID_DEFORM => other_solid_world.push(surf),
                        WORLD_SH_ALPHA_DEFORM => other_alpha_world.push(surf),
                        _ => trans_world.push(surf),
                    }
                }
            };
            for &fi in vis_faces.iter() {
                add_world_face(&m.bsp.faces[fi], m.face_uses_atlas[fi]);
            }
            if rd.renderTerrain != 0 {
                for (block_idx, blk) in m.terrain_cull.iter().enumerate() {
                    let mut mask =
                        camera.sees_4(blk.cx, blk.cy, blk.cz, blk.ex, blk.ey, blk.ez)
                            & blk.valid_mask;
                    let base = block_idx * 4;
                    while mask != 0 {
                        let lane = mask.trailing_zeros() as usize;
                        mask &= mask - 1;
                        let ti = base + lane;
                        add_world_face(&m.bsp.terrain[ti], m.terrain_uses_atlas[ti]);
                    }
                }
            }

            // 2. Collect visible static props via inverted leaf CSR + 4-wide NEON frustum culling,
            //    grouping directly by dense preassigned `prop_surf_id` into one contiguous arena.
            m.accel.collect_visible_props(&camera, vis, vis_props);
            let num_prop_surfs = m.prop_surfaces.len();
            if prop_slots.len() < num_prop_surfs {
                prop_slots.resize(num_prop_surfs, PropSlotState::default());
            }
            let mega_mesh = m.static_meshes.mega_mesh();
            for &pi in vis_props.iter() {
                let hot = m.static_prop_hot[pi];
                if hot.surf_start >= hot.surf_end {
                    continue;
                }
                let prop_dist_key = dist_sq_key(hot.center, rd.vieworg);
                let surf_start = hot.surf_start as usize;
                let surf_end = hot.surf_end as usize;
                for (offset, slot) in prop_slots[surf_start..surf_end].iter_mut().enumerate() {
                    let surf_flat_id = surf_start + offset;
                    if slot.stamp != prop_stamp {
                        let meta = &m.prop_surfaces[surf_flat_id];
                        let kind = if r.shader_meta(meta.shader).has_cpu_deform {
                            PROP_KIND_SKIP
                        } else {
                            match classify_world_pass(r, meta.shader, None) {
                                WorldPass::SolidOpaque => PROP_KIND_SOLID,
                                WorldPass::AlphaTestOpaque => PROP_KIND_ALPHA,
                                WorldPass::Transparent => PROP_KIND_TRANS,
                            }
                        };
                        *slot = PropSlotState {
                            stamp: prop_stamp,
                            kind,
                            head: u32::MAX,
                            count: 0,
                            min_dist_key: u32::MAX,
                        };
                    }
                    match slot.kind {
                        PROP_KIND_SKIP => {}
                        PROP_KIND_TRANS => {
                            let meta = &m.prop_surfaces[surf_flat_id];
                            let p = &m.static_props[pi];
                            let gpu_mesh = match mega_mesh {
                                Some(mega) => mega.clone(),
                                None => match m
                                    .static_meshes
                                    .get(meta.mesh_id as usize)
                                    .and_then(|sm| sm.gpu.as_ref())
                                {
                                    Some(gpu) => gpu.clone(),
                                    None => continue,
                                },
                            };
                            let b = transform_bounds_fast(meta.bounds, p.matrix);
                            trans_world.push(Surface {
                                shader_start: 0.,
                                range: meta.indices.clone(),
                                shader: meta.shader,
                                lm: LmSource::None,
                                layer: Layer::World,
                                source: SurfaceSource::StaticProp {
                                    mesh: gpu_mesh,
                                    vertex_base: meta.vertex_base,
                                    matrix: p.matrix,
                                    color_offset: p.color_offset,
                                },
                                cull_override: None,
                                force_polygon_offset: false,
                                blend_override: None,
                                distance: center_distance(b, rd),
                            });
                        }
                        kind => {
                            if slot.count == 0 {
                                if kind == PROP_KIND_SOLID {
                                    active_solid_prop_surfs.push(surf_flat_id as u32);
                                } else {
                                    active_alpha_prop_surfs.push(surf_flat_id as u32);
                                }
                            }
                            if prop_dist_key < slot.min_dist_key {
                                slot.min_dist_key = prop_dist_key;
                            }
                            let node_idx = prop_inst_nodes.len() as u32;
                            prop_inst_nodes.push(PropInstNode {
                                dist_key: prop_dist_key,
                                placement_idx: pi as u32,
                                next: slot.head,
                            });
                            slot.head = node_idx;
                            slot.count += 1;
                        }
                    }
                }
            }

            // 3. Collect visible CPU-deformed static props via inverted leaf CSR.
            m.accel
                .collect_visible_deformed_props(&camera, vis, vis_deformed);
            for &di in vis_deformed.iter() {
                let dp = &m.deformed_props[di];
                if !dp.indices.is_empty() {
                    let base = dynamic_vs.len() as u32;
                    let start = dynamic_staging_indices.len() as u32;
                    dynamic_vs.extend_from_slice(&dp.vertices);
                    dynamic_staging_indices.extend(dp.indices.iter().map(|&i| base + i));
                    push_classified_surface(
                        r,
                        Surface {
                            shader_start: 0.,
                            range: start..dynamic_staging_indices.len() as u32,
                            shader: dp.shader,
                            lm: LmSource::None,
                            layer: Layer::World,
                            source: SurfaceSource::Dynamic,
                            cull_override: None,
                            force_polygon_offset: false,
                            blend_override: None,
                            distance: center_distance(dp.bounds, rd),
                        },
                        other_solid_world,
                        other_alpha_world,
                        trans_world,
                        vm_solid,
                        vm_alpha,
                        vm_trans,
                    );
                }
            }
        }

        // 4. Collect GPU-skinned entities (batching opaque identical meshes into instanced draws).
        for (sub_idx, sub) in input.skinned_models.iter().enumerate() {
            if sub.renderfx & RF_SHADOW_PLANE as i32 != 0
                || (portal_view && sub.renderfx & RF_FIRST_PERSON as i32 != 0)
            {
                continue;
            }
            let always_visible = sub.renderfx & (RF_DEPTHHACK | RF_FIRST_PERSON) as i32 != 0;
            if !always_visible && !camera.sees(sub.world_bounds) {
                continue;
            }
            let layer = entity_layer(sub.renderfx);
            let dist_key = bounds_dist_sq_key(sub.world_bounds, rd.vieworg);
            let passes = &input.skinned_passes[sub.pass_start as usize..sub.pass_end as usize];
            for &(idx_start, idx_end, shader) in passes {
                if idx_start >= idx_end {
                    continue;
                }
                let pass = classify_world_pass(r, shader, None);
                if pass == WorldPass::Transparent {
                    let surf = Surface {
                        shader_start: sub.shader_time,
                        range: idx_start..idx_end,
                        shader,
                        lm: LmSource::None,
                        layer,
                        source: SurfaceSource::Skinned {
                            mesh: sub.gpu.clone(),
                            matrix: sub.matrix,
                            morph_offset: sub.morph_offset,
                            bone_offset: sub.bone_offset,
                            light_offset: sub.light_offset,
                        },
                        cull_override: None,
                        force_polygon_offset: false,
                        blend_override: None,
                        distance: center_distance(sub.world_bounds, rd),
                    };
                    if layer == Layer::Viewmodel {
                        vm_trans.push(surf);
                    } else {
                        trans_world.push(surf);
                    }
                } else {
                    let slot_idx = usize::from(layer == Layer::Viewmodel) * 2
                        + usize::from(pass == WorldPass::AlphaTestOpaque);
                    let key = SkinnedBatchKey {
                        mesh_id: sub.mesh_id,
                        idx_start,
                        idx_end,
                        shader,
                        shader_time_bits: sub.shader_time.to_bits(),
                        layer_pass: slot_idx as u8,
                    };
                    let inst = SkinnedInst {
                        matrix: sub.matrix,
                        morph_offset: sub.morph_offset,
                        bone_offset: sub.bone_offset,
                        light_offset: sub.light_offset,
                    };
                    let batch_idx = skinned_batch_table.get_or_insert_with(key, || {
                        let idx = skinned_batches.len() as u32;
                        skinned_batches.push(SkinnedBatch {
                            sample_sub_idx: sub_idx as u32,
                            key,
                            shader_time: sub.shader_time,
                            min_dist_key: dist_key,
                            head: u32::MAX,
                            count: 0,
                        });
                        active_skinned_batches[slot_idx].push(idx);
                        idx
                    }) as usize;
                    let batch = &mut skinned_batches[batch_idx];
                    if dist_key < batch.min_dist_key {
                        batch.min_dist_key = dist_key;
                    }
                    let node_idx = skinned_inst_nodes.len() as u32;
                    skinned_inst_nodes.push(SkinnedInstNode {
                        dist_key,
                        inst,
                        next: batch.head,
                    });
                    batch.head = node_idx;
                    batch.count += 1;
                }
            }
        }

        // 5. Collect CPU-skinned fallback models, polys, terrain marks, swipes, debug lines, sprites, inline models.
        for (batch, fx, _) in input.models.drain(..) {
            if fx & RF_SHADOW_PLANE as i32 != 0
                || (portal_view && fx & RF_FIRST_PERSON as i32 != 0)
            {
                continue;
            }
            let layer = entity_layer(fx);
            if let Ok(parts) = batch.append_to(&mut dynamic_vs, dynamic_staging_indices) {
                for part in parts {
                    if camera.sees(part.bounds) {
                        push_classified_surface(
                            r,
                            Surface {
                                shader_start: 0.,
                                range: part.indices,
                                shader: part.shader,
                                lm: LmSource::None,
                                layer,
                                source: SurfaceSource::Dynamic,
                                cull_override: None,
                                force_polygon_offset: false,
                                blend_override: None,
                                distance: center_distance(part.bounds, rd),
                            },
                            other_solid_world,
                            other_alpha_world,
                            trans_world,
                            vm_solid,
                            vm_alpha,
                            vm_trans,
                        );
                    }
                }
            }
        }
        for &(shader, ref range) in &input.polys {
            let verts = &input.poly_verts[range.start as usize..range.end as usize];
            let b = Bounds::of(verts);
            if is_visible(b, vis) {
                push_classified_surface(
                    r,
                    Surface {
                        shader_start: 0.,
                        range: push_poly_indexed(&mut dynamic_vs, dynamic_staging_indices, verts),
                        shader,
                        lm: LmSource::None,
                        layer: Layer::World,
                        source: SurfaceSource::Dynamic,
                        cull_override: Some(CullMode::None),
                        force_polygon_offset: true,
                        blend_override: None,
                        distance: center_distance(b, rd),
                    },
                    other_solid_world,
                    other_alpha_world,
                    trans_world,
                    vm_solid,
                    vm_alpha,
                    vm_trans,
                );
            }
        }
        if !portal_view && rd.rdflags & 1 == 0 {
            for (_terrain_index, shader, verts) in input.terrain_marks.iter_spans() {
                let b = Bounds::of(verts);
                if camera.sees(b) {
                    push_classified_surface(
                        r,
                        Surface {
                            shader_start: 0.,
                            range: push_poly_indexed(
                                &mut dynamic_vs,
                                dynamic_staging_indices,
                                verts,
                            ),
                            shader,
                            lm: LmSource::None,
                            layer: Layer::World,
                            source: SurfaceSource::Dynamic,
                            cull_override: Some(CullMode::None),
                            force_polygon_offset: true,
                            blend_override: None,
                            distance: center_distance(b, rd),
                        },
                        other_solid_world,
                        other_alpha_world,
                        trans_world,
                        vm_solid,
                        vm_alpha,
                        vm_trans,
                    );
                }
            }
            if let Some(active) = input.active_swipe.take()
                && active.points.len() >= 2
            {
                input.swipes.push(active);
            }
            for swipe in input.swipes.drain(..) {
                let quads = swipe_quads(&swipe);
                if quads.is_empty() {
                    continue;
                }
                let start = dynamic_staging_indices.len() as u32;
                let mut b = Bounds([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
                for quad in &quads {
                    push_poly_indexed(&mut dynamic_vs, dynamic_staging_indices, quad);
                    let qb = Bounds::of(quad);
                    for k in 0..3 {
                        b.0[k] = b.0[k].min(qb.0[k]);
                        b.1[k] = b.1[k].max(qb.1[k]);
                    }
                }
                push_classified_surface(
                    r,
                    Surface {
                        shader_start: 0.,
                        range: start..dynamic_staging_indices.len() as u32,
                        shader: swipe.shader,
                        lm: LmSource::None,
                        layer: Layer::World,
                        source: SurfaceSource::Dynamic,
                        cull_override: Some(CullMode::None),
                        force_polygon_offset: false,
                        blend_override: None,
                        distance: center_distance(b, rd),
                    },
                    other_solid_world,
                    other_alpha_world,
                    trans_world,
                    vm_solid,
                    vm_alpha,
                    vm_trans,
                );
            }
            if !debug_lines.is_empty() {
                let start = dynamic_staging_indices.len() as u32;
                for line in debug_lines {
                    if let Some(quad) = debug_line_quad(line, rd) {
                        push_poly_indexed(&mut dynamic_vs, dynamic_staging_indices, &quad);
                    }
                }
                let end = dynamic_staging_indices.len() as u32;
                if end > start {
                    trans_world.push(Surface {
                        shader_start: 0.,
                        range: start..end,
                        shader: 0,
                        lm: LmSource::None,
                        layer: Layer::World,
                        source: SurfaceSource::Dynamic,
                        cull_override: Some(CullMode::None),
                        force_polygon_offset: false,
                        blend_override: Some(Blend::ALPHA),
                        distance: 0.,
                    });
                }
            }
        }
        for sprite in &input.sprites {
            if let Some(vertices) = sprite.quad(rd) {
                let b = Bounds::of(&vertices);
                if is_visible(b, vis) {
                    push_classified_surface(
                        r,
                        Surface {
                            shader_start: sprite.shader_time,
                            range: push_poly_indexed(
                                &mut dynamic_vs,
                                dynamic_staging_indices,
                                &vertices,
                            ),
                            shader: sprite.model.shader,
                            lm: LmSource::None,
                            layer: entity_layer(sprite.renderfx),
                            source: SurfaceSource::Dynamic,
                            cull_override: Some(CullMode::None),
                            force_polygon_offset: false,
                            blend_override: None,
                            distance: center_distance(b, rd),
                        },
                        other_solid_world,
                        other_alpha_world,
                        trans_world,
                        vm_solid,
                        vm_alpha,
                        vm_trans,
                    );
                }
            }
        }
        for &index in &input.entities {
            let e = &r.frame_entities[index];
            if e.renderfx & RF_THIRD_PERSON as i32 != 0 {
                continue;
            }
            if e.reType == refEntityType_t_RT_MODEL {
                let Some(m) = map else { continue };
                if e.hModel <= 0 {
                    continue;
                }
                let model_idx = e.hModel as usize;
                let Some(faces) = m.bsp.models.get(model_idx) else {
                    continue;
                };
                let Some(model_bounds) = m
                    .inline_model_bounds
                    .get(model_idx)
                    .copied()
                    .flatten()
                else {
                    continue;
                };
                let scale = if e.scale == 0. { 1. } else { e.scale };
                let matrix = entity_matrix(e.origin, e.axis, scale);
                if !is_visible(transform_bounds_fast(model_bounds, matrix), vis) {
                    continue;
                }
                let layer = entity_layer(e.renderfx);
                for fi in faces.clone() {
                    let f = &m.bsp.faces[fi];
                    if f.indices.is_empty()
                        || m.kinds[f.shader] == crate::sky::SurfaceKind::Hidden
                    {
                        continue;
                    }
                    let b = transform_bounds_fast(f.bounds, matrix);
                    if !is_visible(b, vis) {
                        continue;
                    }
                    let lm = match f.lightmap {
                        Some(i) if m.face_uses_atlas[fi] => LmSource::Atlas(i),
                        Some(i) => LmSource::Page(i),
                        None => LmSource::None,
                    };
                    push_classified_surface(
                        r,
                        Surface {
                            shader_start: e.shaderTime,
                            range: f.indices.clone(),
                            shader: if e.customShader != 0 {
                                e.customShader
                            } else {
                                m.shaders[f.shader]
                            },
                            lm,
                            layer,
                            source: SurfaceSource::InlineModel { matrix },
                            cull_override: None,
                            force_polygon_offset: false,
                            blend_override: None,
                            distance: center_distance(b, rd),
                        },
                        other_solid_world,
                        other_alpha_world,
                        trans_world,
                        vm_solid,
                        vm_alpha,
                        vm_trans,
                    );
                }
            } else if let Some(vertices) = entity_quad(e, rd) {
                let b = Bounds::of(&vertices);
                if is_visible(b, vis) {
                    push_classified_surface(
                        r,
                        Surface {
                            shader_start: e.shaderTime,
                            range: push_poly_indexed(
                                &mut dynamic_vs,
                                dynamic_staging_indices,
                                &vertices,
                            ),
                            shader: e.customShader,
                            lm: LmSource::None,
                            layer: entity_layer(e.renderfx),
                            source: SurfaceSource::Dynamic,
                            cull_override: Some(CullMode::None),
                            force_polygon_offset: false,
                            blend_override: None,
                            distance: center_distance(b, rd),
                        },
                        other_solid_world,
                        other_alpha_world,
                        trans_world,
                        vm_solid,
                        vm_alpha,
                        vm_trans,
                    );
                }
            }
        }

        // 6. Emit draws in Early-Z optimal order:
        //    Phase 0: Solid Opaque World (WorldMerged -> PropMegaMesh -> Skinned -> Other, front-to-back)
        //    Phase 1: Alpha-Tested Opaque World (WorldMerged -> PropMegaMesh -> Skinned -> Other, front-to-back)
        //    Phase 2: Sky (Static GPU Skybox -> Static GPU Cloud Layer, Early-Z rejected behind opaque!)
        //    Phase 3: Transparent World (strictly back-to-front, coalescing consecutive Dynamic/World draws)
        //    Phase 4: Viewmodel (Solid -> AlphaTest -> Transparent)
        //    Phase 5: ShadowFinish
        let world_merged_cap = if total_world_merged_indices == 0 && trans_world.is_empty() {
            0
        } else {
            total_world_merged_indices.max(hint.world_merged_indices)
        };
        let mut world_merged_indices: Vec<u32> = if world_merged_cap > 0 {
            Vec::with_capacity(world_merged_cap)
        } else {
            Vec::new()
        };
        let dyn_idx_cap = if dynamic_staging_indices.is_empty() && hint.dynamic_indices == 0 {
            0
        } else {
            dynamic_staging_indices.len().max(hint.dynamic_indices)
        };
        let mut dynamic_final_indices: Vec<u32> = if dyn_idx_cap > 0 {
            Vec::with_capacity(dyn_idx_cap)
        } else {
            Vec::new()
        };

        let other_surface_count = other_solid_world.len()
            + other_alpha_world.len()
            + trans_world.len()
            + vm_solid.len()
            + vm_alpha.len()
            + vm_trans.len();
        let est_draws = (world_buckets.len()
            + active_solid_prop_surfs.len()
            + active_alpha_prop_surfs.len()
            + skinned_batches.len()
            + other_surface_count
            + 16)
        .max(hint.draws);
        let est_instances = (world_buckets.len()
            + prop_inst_nodes.len()
            + skinned_inst_nodes.len()
            + other_surface_count
            + 16)
        .max(hint.instances);

        let white = &r.ui.texture(0).group.world;
        let rd_seconds = f64::from(rd.time) / 1000.;
        let mut ctx = EmitCtx {
            r,
            map,
            white,
            rd_seconds,
            draws: Vec::with_capacity(est_draws),
            instances: Vec::with_capacity(est_instances),
            has_skinned_draws: false,
        };

        let emit_world_buckets = |ctx: &mut EmitCtx<'_>,
                                  active: &mut Vec<u32>,
                                  buckets: &[WorldBucket],
                                  face_nodes: &[WorldFaceNode],
                                  sort_buf: &mut Vec<(u32, u32, u32)>,
                                  merged: &mut Vec<u32>| {
            let Some(m) = world else { return };
            if active.is_empty() {
                return;
            }
            if active.len() > 1 {
                active.sort_unstable_by_key(|&bi| buckets[bi as usize].min_dist_key);
            }
            let bsp_indices = m.bsp.indices.as_slice();
            for &bi in active.iter() {
                let b = &buckets[bi as usize];
                let start = merged.len() as u32;
                merged.reserve(b.total_indices as usize);
                if b.count == 1 {
                    let node = face_nodes[b.head as usize];
                    if let Some(slice) = bsp_indices.get(node.start as usize..node.end as usize) {
                        merged.extend_from_slice(slice);
                    }
                } else {
                    sort_buf.clear();
                    sort_buf.reserve(b.count as usize);
                    let mut cur = b.head;
                    while cur != u32::MAX {
                        let node = face_nodes[cur as usize];
                        sort_buf.push((node.dist_key, node.start, node.end));
                        cur = node.next;
                    }
                    sort_buf.sort_unstable_by_key(|&(d, _, _)| d);
                    for &(_, f_start, f_end) in sort_buf.iter() {
                        if let Some(slice) = bsp_indices.get(f_start as usize..f_end as usize) {
                            merged.extend_from_slice(slice);
                        }
                    }
                }
                let end = merged.len() as u32;
                if end == start {
                    continue;
                }
                let spec = StageEmitSpec {
                    layer: Layer::World,
                    shader: b.shader,
                    shader_start: 0.,
                    lm: b.lm,
                    indices: start..end,
                    cull_override: None,
                    force_polygon_offset: false,
                    blend_override: None,
                };
                ctx.emit_stages(spec, |instances, uv0, uv1, tc| {
                    let i = instances.len() as u32;
                    instances.push(DrawInstance::world(uv0, uv1, tc));
                    (DrawSource::WorldMerged, i..i + 1)
                });
            }
        };

        let emit_prop_batches = |ctx: &mut EmitCtx<'_>,
                                 sort_instances: bool,
                                 active: &mut Vec<u32>,
                                 slots: &[PropSlotState],
                                 inst_nodes: &[PropInstNode],
                                 sort_buf: &mut Vec<(u32, u32)>| {
            let Some(m) = world else { return };
            if active.is_empty() {
                return;
            }
            if active.len() > 1 {
                active.sort_unstable_by_key(|&id| slots[id as usize].min_dist_key);
            }
            let mega_mesh = m.static_meshes.mega_mesh();
            let seconds = ctx.rd_seconds.max(0.);
            for &surf_flat_id in active.iter() {
                let slot = &slots[surf_flat_id as usize];
                let meta = &m.prop_surfaces[surf_flat_id as usize];
                let gpu_mesh_ref = match mega_mesh {
                    Some(mega) => mega,
                    None => match m
                        .static_meshes
                        .get(meta.mesh_id as usize)
                        .and_then(|sm| sm.gpu.as_ref())
                    {
                        Some(gpu) => gpu,
                        None => continue,
                    },
                };
                let shader_meta = r.shader_meta(meta.shader);
                let move_delta = (shader_meta.has_any_deform && !shader_meta.has_cpu_deform)
                    .then(|| eval_move_deform(&shader_meta.deforms, seconds));
                let use_sorted = sort_instances && slot.count > 1;
                if use_sorted {
                    sort_buf.clear();
                    sort_buf.reserve(slot.count as usize);
                    let mut cur = slot.head;
                    while cur != u32::MAX {
                        let node = inst_nodes[cur as usize];
                        sort_buf.push((node.dist_key, node.placement_idx));
                        cur = node.next;
                    }
                    sort_buf.sort_unstable_by_key(|&(d, _)| d);
                }
                let spec = StageEmitSpec {
                    layer: Layer::World,
                    shader: meta.shader,
                    shader_start: 0.,
                    lm: LmSource::None,
                    indices: meta.indices.clone(),
                    cull_override: None,
                    force_polygon_offset: false,
                    blend_override: None,
                };
                let vertex_base = meta.vertex_base;
                let inst_count = slot.count as usize;
                let head = slot.head;
                ctx.emit_stages(spec, |instances, uv0, uv1, tc| {
                    let start = instances.len() as u32;
                    instances.reserve(inst_count);
                    if use_sorted {
                        if let Some(delta) = move_delta {
                            for &(_, pi) in sort_buf.iter() {
                                let p = &m.static_props[pi as usize];
                                let mut mat = p.matrix;
                                mat[3][0] += delta[0];
                                mat[3][1] += delta[1];
                                mat[3][2] += delta[2];
                                instances.push(DrawInstance::static_prop_with_base(
                                    mat,
                                    p.color_offset,
                                    vertex_base,
                                    uv0,
                                    uv1,
                                    tc,
                                ));
                            }
                        } else {
                            for &(_, pi) in sort_buf.iter() {
                                let p = &m.static_props[pi as usize];
                                instances.push(DrawInstance::static_prop_with_base(
                                    p.matrix,
                                    p.color_offset,
                                    vertex_base,
                                    uv0,
                                    uv1,
                                    tc,
                                ));
                            }
                        }
                    } else if let Some(delta) = move_delta {
                        let mut cur = head;
                        while cur != u32::MAX {
                            let node = inst_nodes[cur as usize];
                            let p = &m.static_props[node.placement_idx as usize];
                            let mut mat = p.matrix;
                            mat[3][0] += delta[0];
                            mat[3][1] += delta[1];
                            mat[3][2] += delta[2];
                            instances.push(DrawInstance::static_prop_with_base(
                                mat,
                                p.color_offset,
                                vertex_base,
                                uv0,
                                uv1,
                                tc,
                            ));
                            cur = node.next;
                        }
                    } else {
                        let mut cur = head;
                        while cur != u32::MAX {
                            let node = inst_nodes[cur as usize];
                            let p = &m.static_props[node.placement_idx as usize];
                            instances.push(DrawInstance::static_prop_with_base(
                                p.matrix,
                                p.color_offset,
                                vertex_base,
                                uv0,
                                uv1,
                                tc,
                            ));
                            cur = node.next;
                        }
                    }
                    let end = instances.len() as u32;
                    (DrawSource::Mesh(gpu_mesh_ref.clone()), start..end)
                });
            }
        };

        let skinned_models = &input.skinned_models;
        let emit_skinned_batches = |ctx: &mut EmitCtx<'_>,
                                    layer: Layer,
                                    sort_instances: bool,
                                    active: &mut Vec<u32>,
                                    batches: &[SkinnedBatch],
                                    inst_nodes: &[SkinnedInstNode],
                                    sort_buf: &mut Vec<(u32, SkinnedInst)>| {
            if active.is_empty() {
                return;
            }
            if active.len() > 1 {
                active.sort_unstable_by_key(|&bi| batches[bi as usize].min_dist_key);
            }
            for &bi in active.iter() {
                let b = &batches[bi as usize];
                let meta = r.shader_meta(b.key.shader);
                let move_delta = (meta.has_any_deform && !meta.has_cpu_deform).then(|| {
                    let secs = (ctx.rd_seconds - f64::from(b.shader_time)).max(0.);
                    eval_move_deform(&meta.deforms, secs)
                });
                let use_sorted = sort_instances && b.count > 1;
                if use_sorted {
                    sort_buf.clear();
                    sort_buf.reserve(b.count as usize);
                    let mut cur = b.head;
                    while cur != u32::MAX {
                        let node = inst_nodes[cur as usize];
                        sort_buf.push((node.dist_key, node.inst));
                        cur = node.next;
                    }
                    sort_buf.sort_unstable_by_key(|&(d, _)| d);
                }
                let gpu_ref = &skinned_models[b.sample_sub_idx as usize].gpu;
                let spec = StageEmitSpec {
                    layer,
                    shader: b.key.shader,
                    shader_start: b.shader_time,
                    lm: LmSource::None,
                    indices: b.key.idx_start..b.key.idx_end,
                    cull_override: None,
                    force_polygon_offset: false,
                    blend_override: None,
                };
                let inst_count = b.count as usize;
                let head = b.head;
                ctx.emit_stages(spec, |instances, uv0, uv1, tc| {
                    let start = instances.len() as u32;
                    instances.reserve(inst_count);
                    if use_sorted {
                        if let Some(delta) = move_delta {
                            for &(_, inst) in sort_buf.iter() {
                                let mut mat = inst.matrix;
                                mat[3][0] += delta[0];
                                mat[3][1] += delta[1];
                                mat[3][2] += delta[2];
                                instances.push(DrawInstance::skinned_with_morphs(
                                    mat,
                                    inst.morph_offset,
                                    inst.bone_offset,
                                    inst.light_offset,
                                    uv0,
                                    uv1,
                                    tc,
                                ));
                            }
                        } else {
                            for &(_, inst) in sort_buf.iter() {
                                instances.push(DrawInstance::skinned_with_morphs(
                                    inst.matrix,
                                    inst.morph_offset,
                                    inst.bone_offset,
                                    inst.light_offset,
                                    uv0,
                                    uv1,
                                    tc,
                                ));
                            }
                        }
                    } else if let Some(delta) = move_delta {
                        let mut cur = head;
                        while cur != u32::MAX {
                            let node = inst_nodes[cur as usize];
                            let inst = node.inst;
                            let mut mat = inst.matrix;
                            mat[3][0] += delta[0];
                            mat[3][1] += delta[1];
                            mat[3][2] += delta[2];
                            instances.push(DrawInstance::skinned_with_morphs(
                                mat,
                                inst.morph_offset,
                                inst.bone_offset,
                                inst.light_offset,
                                uv0,
                                uv1,
                                tc,
                            ));
                            cur = node.next;
                        }
                    } else {
                        let mut cur = head;
                        while cur != u32::MAX {
                            let node = inst_nodes[cur as usize];
                            let inst = node.inst;
                            instances.push(DrawInstance::skinned_with_morphs(
                                inst.matrix,
                                inst.morph_offset,
                                inst.bone_offset,
                                inst.light_offset,
                                uv0,
                                uv1,
                                tc,
                            ));
                            cur = node.next;
                        }
                    }
                    let end = instances.len() as u32;
                    (DrawSource::Skinned(gpu_ref.clone()), start..end)
                });
            }
        };

        // Phase 0: Solid Opaque World (front-to-back).
        emit_world_buckets(
            &mut ctx,
            active_solid_world_buckets,
            world_buckets,
            world_face_nodes,
            face_sort_buf,
            &mut world_merged_indices,
        );
        emit_prop_batches(
            &mut ctx,
            false,
            active_solid_prop_surfs,
            prop_slots,
            prop_inst_nodes,
            prop_sort_buf,
        );
        emit_skinned_batches(
            &mut ctx,
            Layer::World,
            false,
            &mut active_skinned_batches[0],
            skinned_batches,
            skinned_inst_nodes,
            skinned_sort_buf,
        );
        if other_solid_world.len() > 1 {
            other_solid_world.sort_unstable_by(|a, b| a.distance.total_cmp(&b.distance));
        }
        ctx.emit_surface_list(
            other_solid_world,
            false,
            rd,
            &mut dynamic_vs,
            dynamic_staging_indices,
            &mut dynamic_final_indices,
            &mut world_merged_indices,
            deform_scratch,
        );

        // Phase 1: Alpha-Tested Opaque World (front-to-back).
        emit_world_buckets(
            &mut ctx,
            active_alpha_world_buckets,
            world_buckets,
            world_face_nodes,
            face_sort_buf,
            &mut world_merged_indices,
        );
        emit_prop_batches(
            &mut ctx,
            true,
            active_alpha_prop_surfs,
            prop_slots,
            prop_inst_nodes,
            prop_sort_buf,
        );
        emit_skinned_batches(
            &mut ctx,
            Layer::World,
            true,
            &mut active_skinned_batches[1],
            skinned_batches,
            skinned_inst_nodes,
            skinned_sort_buf,
        );
        if other_alpha_world.len() > 1 {
            other_alpha_world.sort_unstable_by(|a, b| a.distance.total_cmp(&b.distance));
        }
        ctx.emit_surface_list(
            other_alpha_world,
            false,
            rd,
            &mut dynamic_vs,
            dynamic_staging_indices,
            &mut dynamic_final_indices,
            &mut world_merged_indices,
            deform_scratch,
        );

        // Phase 2: Sky (Static GPU Skybox faces FIRST, then Static GPU Cloud Layer) AFTER Opaque!
        if let Some(m) = world
            && let Some(sky_slot) = sky_index
        {
            let sky = &m.skies[sky_slot as usize];
            let sky_mat = translation_matrix(rd.vieworg);
            let seconds = rd_seconds.max(0.);
            for (face_idx, texture) in sky.faces.into_iter().enumerate() {
                let Some(shader) = texture else { continue };
                let meta = r.shader_meta(shader);
                if let Some(sb_mesh) = m.skybox_mesh.as_ref()
                    && !meta.has_cpu_deform
                {
                    let mut mat = sky_mat;
                    if meta.has_any_deform {
                        let delta = eval_move_deform(&meta.deforms, seconds);
                        for k in 0..3 {
                            mat[3][k] += delta[k];
                        }
                    }
                    let start = face_idx as u32 * 6;
                    let spec = StageEmitSpec {
                        layer: Layer::Sky,
                        shader,
                        shader_start: 0.,
                        lm: LmSource::None,
                        indices: start..start + 6,
                        cull_override: Some(CullMode::None),
                        force_polygon_offset: false,
                        blend_override: None,
                    };
                    ctx.emit_stages(spec, |instances, uv0, uv1, tc| {
                        let i = instances.len() as u32;
                        instances.push(DrawInstance::transformed(mat, uv0, uv1, tc));
                        (DrawSource::Mesh(sb_mesh.clone()), i..i + 1)
                    });
                } else {
                    let quad = crate::sky::skybox(rd.vieworg)[face_idx];
                    let range = push_poly_indexed(&mut dynamic_vs, &mut dynamic_final_indices, &quad);
                    let spec = StageEmitSpec {
                        layer: Layer::Sky,
                        shader,
                        shader_start: 0.,
                        lm: LmSource::None,
                        indices: range,
                        cull_override: Some(CullMode::None),
                        force_polygon_offset: false,
                        blend_override: None,
                    };
                    ctx.emit_stages(spec, |instances, uv0, uv1, tc| {
                        let i = instances.len() as u32;
                        instances.push(DrawInstance::world(uv0, uv1, tc));
                        (DrawSource::Dynamic, i..i + 1)
                    });
                }
            }
            if let Some(SkyClouds {
                parms,
                shader,
                mesh: cloud_mesh_opt,
            }) = &sky.clouds
            {
                let meta = r.shader_meta(*shader);
                if let Some((cloud_mesh, index_count)) = cloud_mesh_opt
                    && !meta.has_cpu_deform
                {
                    let mut mat = sky_mat;
                    if meta.has_any_deform {
                        let delta = eval_move_deform(&meta.deforms, seconds);
                        for k in 0..3 {
                            mat[3][k] += delta[k];
                        }
                    }
                    let spec = StageEmitSpec {
                        layer: Layer::Sky,
                        shader: *shader,
                        shader_start: 0.,
                        lm: LmSource::None,
                        indices: 0..*index_count,
                        cull_override: Some(CullMode::None),
                        force_polygon_offset: false,
                        blend_override: None,
                    };
                    ctx.emit_stages(spec, |instances, uv0, uv1, tc| {
                        let i = instances.len() as u32;
                        instances.push(DrawInstance::transformed(mat, uv0, uv1, tc));
                        (DrawSource::Mesh(cloud_mesh.clone()), i..i + 1)
                    });
                } else {
                    let (vs, idx) = crate::sky::cloud_layer(rd.vieworg, parms);
                    let base = dynamic_vs.len() as u32;
                    let start = dynamic_final_indices.len() as u32;
                    dynamic_vs.extend(vs);
                    dynamic_final_indices.extend(idx.into_iter().map(|i| i + base));
                    let end = dynamic_final_indices.len() as u32;
                    let spec = StageEmitSpec {
                        layer: Layer::Sky,
                        shader: *shader,
                        shader_start: 0.,
                        lm: LmSource::None,
                        indices: start..end,
                        cull_override: Some(CullMode::None),
                        force_polygon_offset: false,
                        blend_override: None,
                    };
                    ctx.emit_stages(spec, |instances, uv0, uv1, tc| {
                        let i = instances.len() as u32;
                        instances.push(DrawInstance::world(uv0, uv1, tc));
                        (DrawSource::Dynamic, i..i + 1)
                    });
                }
            }
        }

        // Phase 3: Transparent World (strictly back-to-front!).
        if trans_world.len() > 1 {
            trans_world.sort_by(|a, b| b.distance.total_cmp(&a.distance));
        }
        ctx.emit_surface_list(
            trans_world,
            true,
            rd,
            &mut dynamic_vs,
            dynamic_staging_indices,
            &mut dynamic_final_indices,
            &mut world_merged_indices,
            deform_scratch,
        );

        // Phase 4: Viewmodel (Solid -> AlphaTest -> Transparent back-to-front).
        emit_skinned_batches(
            &mut ctx,
            Layer::Viewmodel,
            false,
            &mut active_skinned_batches[2],
            skinned_batches,
            skinned_inst_nodes,
            skinned_sort_buf,
        );
        if vm_solid.len() > 1 {
            vm_solid.sort_unstable_by(|a, b| a.distance.total_cmp(&b.distance));
        }
        ctx.emit_surface_list(
            vm_solid,
            false,
            rd,
            &mut dynamic_vs,
            dynamic_staging_indices,
            &mut dynamic_final_indices,
            &mut world_merged_indices,
            deform_scratch,
        );
        emit_skinned_batches(
            &mut ctx,
            Layer::Viewmodel,
            true,
            &mut active_skinned_batches[3],
            skinned_batches,
            skinned_inst_nodes,
            skinned_sort_buf,
        );
        if vm_alpha.len() > 1 {
            vm_alpha.sort_unstable_by(|a, b| a.distance.total_cmp(&b.distance));
        }
        ctx.emit_surface_list(
            vm_alpha,
            false,
            rd,
            &mut dynamic_vs,
            dynamic_staging_indices,
            &mut dynamic_final_indices,
            &mut world_merged_indices,
            deform_scratch,
        );
        if vm_trans.len() > 1 {
            vm_trans.sort_by(|a, b| b.distance.total_cmp(&a.distance));
        }
        ctx.emit_surface_list(
            vm_trans,
            true,
            rd,
            &mut dynamic_vs,
            dynamic_staging_indices,
            &mut dynamic_final_indices,
            &mut world_merged_indices,
            deform_scratch,
        );

        // Phase 5: ShadowFinish (stencil overlay).
        let shadow_mode = unsafe { r.shadows.as_ref() }.map_or(0, |cv| cv.integer);
        if shadow_mode == 2 && r.stencil_bits >= 4 {
            // RB_RenderDrawSurfList runs RB_ShadowFinish before and after the flares.
            // Its quad is ten units from the eye, so foreground viewmodels retain their color.
            let [forward, left, up] = rd.viewaxis;
            let quad = [[-100., 100.], [100., 100.], [100., -100.], [-100., -100.]].map(
                |[x, y]| Vertex {
                    xyz: array::from_fn(|i| {
                        rd.vieworg[i] + 10. * forward[i] - x * left[i] + y * up[i]
                    }),
                    ..Default::default()
                },
            );
            let range = push_poly_indexed(&mut dynamic_vs, &mut dynamic_final_indices, &quad);
            let inst_idx = ctx.instances.len() as u32;
            ctx.instances.push(DrawInstance::world(
                DrawInstance::IDENTITY_UV_ROW0,
                DrawInstance::IDENTITY_UV_ROW1,
                TcGen::Base,
            ));
            for _ in 0..2 {
                ctx.draws.push(Draw {
                    uv_row0: DrawInstance::IDENTITY_UV_ROW0,
                    uv_row1: DrawInstance::IDENTITY_UV_ROW1,
                    tc_gen: TcGen::Base,
                    cull: CullMode::None,
                    polygon_offset: false,
                    layer: Layer::ShadowFinish,
                    source: DrawSource::Dynamic,
                    indices: range.clone(),
                    instance_range: Some(inst_idx..inst_idx + 1),
                    diffuse: white.clone(),
                    lightmap: white.clone(),
                    has_lightmap: false,
                    blend: Blend::FILTER,
                    alpha: AlphaTest::None,
                });
            }
        }

        let mut uniforms = Uniform {
            fog_color: [
                rd.farplane_color[0],
                rd.farplane_color[1],
                rd.farplane_color[2],
                1.,
            ],
            fog: [
                rd.farplane_bias,
                if fog { rd.farplane_distance } else { 0. },
            ],
            foliage: r.ui.foliage_thresholds,
            matrix: camera.matrix,
            lights: [Light::default(); 32],
            counts: [input.lights.len() as u32, 0, 0, 0],
        };
        uniforms.lights[..input.lights.len()].copy_from_slice(&input.lights);
        let skinned_aux = ctx
            .has_skinned_draws
            .then(|| SKINNED_CACHE.with(|c| c.borrow_mut().cache.aux_gpu(&r.ui.gpu.device)))
            .flatten();

        let bones = if input.bones.is_empty() {
            Vec::new()
        } else {
            std::mem::take(&mut input.bones)
        };
        let entity_lights = if input.entity_lights.is_empty() {
            Vec::new()
        } else {
            std::mem::take(&mut input.entity_lights)
        };
        let morph_weights = if input.morph_weights.is_empty() {
            Vec::new()
        } else {
            std::mem::take(&mut input.morph_weights)
        };

        let slot_hint = &mut cap_hints[cap_slot];
        slot_hint.draws = update_cap_hint(slot_hint.draws, ctx.draws.len());
        slot_hint.instances = update_cap_hint(slot_hint.instances, ctx.instances.len());
        slot_hint.world_merged_indices =
            update_cap_hint(slot_hint.world_merged_indices, world_merged_indices.len());
        slot_hint.dynamic_vertices =
            update_cap_hint(slot_hint.dynamic_vertices, dynamic_vs.len());
        slot_hint.dynamic_indices =
            update_cap_hint(slot_hint.dynamic_indices, dynamic_final_indices.len());
        slot_hint.bones = update_cap_hint(slot_hint.bones, bones.len());
        slot_hint.entity_lights = update_cap_hint(slot_hint.entity_lights, entity_lights.len());
        slot_hint.morph_weights = update_cap_hint(slot_hint.morph_weights, morph_weights.len());

        Some((
            Scene {
                camera_pos: Some(rd.vieworg),
                portal_background: portal_view,
                clear_stencil: shadow_mode == 3,
                viewport,
                uniforms,
                draws: ctx.draws,
                instances: ctx.instances,
                bones,
                entity_lights,
                morph_weights,
                skinned_aux,
                prop_colors: world.and_then(|m| m.prop_colors.clone()),
                world: world.and_then(|m| m.mesh.clone()),
                world_merged_indices,
                dynamic: None,
                dynamic_vertices: dynamic_vs,
                dynamic_indices: dynamic_final_indices,
            },
            portal,
        ))
    })
}
fn entity_layer(flags: i32) -> Layer {
    if flags & RF_DEPTHHACK as i32 != 0 {
        Layer::Viewmodel
    } else {
        Layer::World
    }
}

impl Sprite {
    fn quad(&self, rd: &refdef_t) -> Option<[Vertex; 4]> {
        use assets::SpriteGen::*;
        let [forward, left, up] = rd.viewaxis;
        let (right, up): (V3, V3) = match self.model.mode {
            Parallel => (left.map(|v| -v), up),
            Oriented => (self.axis[1], self.axis[2]),
            ParallelOriented => {
                let [_, y, z] = self.axis[1];
                let len = y.hypot(z);
                if len <= f32::EPSILON {
                    return None;
                }
                let (c, s) = (y / len, z / len);
                (
                    array::from_fn(|i| left[i] * c + up[i] * s),
                    array::from_fn(|i| up[i] * c - left[i] * s),
                )
            }
            ParallelUpright => {
                let [x, y, z] = forward;
                let len = x.hypot(y);
                if z.abs() > 0.999 || len <= f32::EPSILON {
                    return None;
                }
                ([y / len, -x / len, 0.], [0., 0., 1.])
            }
        };
        let [w, h] = self.model.half_size.map(|s| s * self.scale);
        Some(
            [[0., 0.], [1., 0.], [1., 1.], [0., 1.]].map(|[u, v]| Vertex {
                xyz: array::from_fn(|i| {
                    self.origin[i] + (2. * u - 1.) * w * right[i] + (1. - 2. * v) * h * up[i]
                }),
                uv: [u, v],
                lm: [0.; 2],
                color: self.color,
            }),
        )
    }
}
#[allow(non_upper_case_globals)] // bindgen preserves the engine enum names
fn entity_quad(e: &refEntity_t, rd: &refdef_t) -> Option<[Vertex; 4]> {
    let positions = match e.reType {
        refEntityType_t_RT_SPRITE => {
            let (sin, cos) = e.rotation.to_radians().sin_cos();
            [(-1., -1.), (1., -1.), (1., 1.), (-1., 1.)].map(|(x, y)| {
                array::from_fn(|i| {
                    e.origin[i]
                        + e.radius
                            * ((x * cos + y * sin) * rd.viewaxis[1][i]
                                + (y * cos - x * sin) * rd.viewaxis[2][i])
                })
            })
        }
        refEntityType_t_RT_BEAM | refEntityType_t_RT_RAIL_CORE | refEntityType_t_RT_LIGHTNING => {
            let axis: V3 = array::from_fn(|i| e.oldorigin[i] - e.origin[i]);
            let eye: V3 = array::from_fn(|i| rd.vieworg[i] - e.origin[i]);
            let side: V3 = array::from_fn(|i| {
                axis[(i + 1) % 3] * eye[(i + 2) % 3] - axis[(i + 2) % 3] * eye[(i + 1) % 3]
            });
            let length = dot(side, side).sqrt();
            if length <= f32::EPSILON {
                return None;
            }
            let radius = if e.radius > 0. {
                e.radius
            } else {
                (e.frame.max(1) as f32) * 0.5
            };
            [
                (e.origin, -1.),
                (e.oldorigin, -1.),
                (e.oldorigin, 1.),
                (e.origin, 1.),
            ]
            .map(|(p, t)| array::from_fn(|i| p[i] + side[i] * t * radius / length))
        }
        _ => return None,
    };
    let tex = [[1., 1.], [0., 1.], [0., 0.], [1., 0.]];
    Some(array::from_fn(|i| Vertex {
        xyz: positions[i],
        uv: tex[i],
        lm: [0.; 2],
        color: e.shaderRGBA,
    }))
}

/// Match `R_ColorShiftLightingBytes` (default LDR shift = 1 with hue-preserving saturation).
pub(crate) fn color_shift_lighting_bytes(src: [u8; 3]) -> [u8; 3] {
    let mut r = u32::from(src[0]) << 1;
    let mut g = u32::from(src[1]) << 1;
    let mut b = u32::from(src[2]) << 1;
    if (r | g | b) > 255 {
        let max = r.max(g).max(b);
        r = r * 255 / max;
        g = g * 255 / max;
        b = b * 255 / max;
    }
    [r as u8, g as u8, b as u8]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lightmap_overbright_shift_matches_engine() {
        assert_eq!(color_shift_lighting_bytes([0, 0, 0]), [0, 0, 0]);
        assert_eq!(color_shift_lighting_bytes([64, 32, 16]), [128, 64, 32]);
        assert_eq!(color_shift_lighting_bytes([128, 64, 32]), [255, 127, 63]);
        assert_eq!(color_shift_lighting_bytes([255, 128, 0]), [255, 128, 0]);
    }

    #[test]
    fn ffi_guard_catches_panics_and_returns_fallback() {
        assert_eq!(guard(42, || 7), 7);
        assert_eq!(guard(42, || panic!("boom")), 42);
        guard_void(|| panic!("void boom"));
    }

    #[test]
    fn lighting_callbacks_return_safe_defaults_without_map() {
        let mut smoke = [0.0f32; 3];
        let origin = [10., 20., 30.];
        unsafe { GetLightingForSmoke(smoke.as_mut_ptr(), origin.as_ptr()) };
        assert_eq!(smoke, [1.0, 1.0, 1.0]);

        let mut decal = [0.0f32; 3];
        let facing = [0., 0., 1.];
        unsafe { GetLightingForDecal(decal.as_mut_ptr(), facing.as_ptr(), origin.as_ptr()) };
        assert_eq!(decal, [255.0, 255.0, 255.0]);

        let mut pt = origin;
        let mut amb = [9.0f32; 3];
        let mut dir_c = [9.0f32; 3];
        let mut dir = [9.0f32; 3];
        let ok = unsafe {
            LightForPoint(
                pt.as_mut_ptr(),
                amb.as_mut_ptr(),
                dir_c.as_mut_ptr(),
                dir.as_mut_ptr(),
            )
        };
        assert_eq!(ok, 0);
        assert_eq!(amb, [0.; 3]);
        assert_eq!(dir_c, [0.; 3]);
        assert_eq!(dir, [0.; 3]);
    }

    #[test]
    fn swipe_quads_fade_and_expire_points() {
        let swipe = Swipe {
            time: 100.,
            life: 50.,
            shader: 5,
            points: vec![
                ([0., 0., 0.], [0., 10., 0.], 40.),    // expired (f = -0.2)
                ([10., 0., 0.], [10., 10., 0.], 75.),  // half life (alpha ~ 128)
                ([20., 0., 0.], [20., 10., 0.], 100.), // full life (alpha = 255)
            ],
        };
        let quads = swipe_quads(&swipe);
        assert_eq!(quads.len(), 1);
        assert_eq!(quads[0][0].xyz, [10., 0., 0.]);
        assert_eq!(quads[0][0].color[3], 128);
        assert_eq!(quads[0][2].xyz, [20., 10., 0.]);
        assert_eq!(quads[0][2].color[3], 255);
    }

    #[test]
    fn deform_move_and_autosprite2_transform_vertices() {
        let mut rd: refdef_t = unsafe { std::mem::zeroed() };
        rd.viewaxis = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
        // Tall vertical rectangle along Z, short edge along X (depth), so AutoSprite2
        // pivots its short edge onto the Y (screen horizontal) axis.
        let mut vs = vec![
            Vertex {
                xyz: [-1., 0., 0.],
                uv: [0., 0.],
                ..Default::default()
            },
            Vertex {
                xyz: [1., 0., 0.],
                uv: [1., 0.],
                ..Default::default()
            },
            Vertex {
                xyz: [1., 0., 20.],
                uv: [1., 1.],
                ..Default::default()
            },
            Vertex {
                xyz: [-1., 0., 20.],
                uv: [0., 1.],
                ..Default::default()
            },
        ];
        let mut indices = vec![0, 1, 2, 0, 2, 3];
        let two_sided = apply_deforms_cpu(
            &mut vs,
            &mut indices,
            &[
                Deform::AutoSprite2,
                Deform::Move {
                    dir: [0., 0., 5.],
                    wave: assets::Wave {
                        shape: assets::WaveShape::Square,
                        base: 1.,
                        amplitude: 0.,
                        phase: 0.,
                        frequency: 0.,
                    },
                },
            ],
            0.,
            &rd,
        );
        assert!(two_sided);
        assert_eq!(vs.len(), 4);
        // After AutoSprite2 pivoting around Z with view forward = +X, minor axis = +/-Y,
        // so all X coordinates collapse to 0 and Y spans [-1, +1], shifted +5 in Z.
        for v in &vs {
            assert!(v.xyz[0].abs() < 1e-4);
            assert!((v.xyz[1].abs() - 1.).abs() < 1e-4);
            assert!((v.xyz[2] - 5.).abs() < 1e-4 || (v.xyz[2] - 25.).abs() < 1e-4);
        }
    }

    #[test]
    fn noworldmodel_lighting_overrides_dark_world_samples_for_skinned_and_cpu_models() {
        let mut entity_lights = vec![
            GpuEntityLighting::default(),
            GpuEntityLighting {
                ambient_count: [10., 20., 30., 2.],
                shader_rgba: [0.5, 0.25, 1., 0.75],
                light_axis: [[1., 0., 0., 0.]; 8],
                light_color: [[40., 40., 40., 0.]; 8],
            },
        ];
        let mut models = vec![(
            crate::tiki::Batch {
                vertices: vec![
                    Vertex {
                        color: [0, 0, 0, 255],
                        ..Default::default()
                    },
                    Vertex {
                        color: [12, 34, 56, 255],
                        ..Default::default()
                    },
                ],
                indices: vec![0, 1],
                surfaces: Vec::new(),
            },
            0,
            [255, 255, 255, 255],
        )];

        apply_noworldmodel_lighting_slices(
            [(0, [255, 255, 255, 255]), (1, [128, 64, 255, 200])],
            &mut entity_lights,
            &mut models,
        );

        assert_eq!(
            entity_lights[0],
            GpuEntityLighting::unlit([255, 255, 255, 255])
        );
        assert_eq!(
            entity_lights[1],
            GpuEntityLighting::unlit([128, 64, 255, 200])
        );
        assert!(
            models[0]
                .0
                .vertices
                .iter()
                .all(|v| v.color == [255, 255, 255, 255])
        );
    }

    #[test]
    fn lightmap_atlas_layout_packing_and_uv_remapping_are_bit_exact() {
        assert!(LightmapAtlasLayout::fit(0, 16384).is_none());
        assert!(LightmapAtlasLayout::fit(1, 129).is_none());
        let single = LightmapAtlasLayout::fit(1, 130).unwrap();
        assert_eq!((single.cols, single.atlas_w, single.atlas_h), (1, 130, 130));
        // 225 tiles of 130x130 fit in 15x15 = 1950x1950 <= 2048; 226 does not fit in 2048.
        let lim = LightmapAtlasLayout::fit(225, 2048).unwrap();
        assert_eq!((lim.cols, lim.atlas_w, lim.atlas_h), (15, 1950, 1950));
        assert!(LightmapAtlasLayout::fit(226, 2048).is_none());

        let layout = LightmapAtlasLayout::fit(3, 4096).unwrap();
        assert_eq!((layout.cols, layout.atlas_w, layout.atlas_h), (2, 260, 260));
        assert_eq!(layout.tile_origin(0), (0, 0));
        assert_eq!(layout.tile_origin(1), (130, 0));
        assert_eq!(layout.tile_origin(2), (0, 130));

        // Verify texel-center and ClampToEdge boundary exactness for tile 1 (ox = 130, oy = 0).
        let eps = 1e-6;
        let uv0 = layout.remap_uv(1, [0.0, 0.0]);
        assert!((uv0[0] * 260.0 - 131.0).abs() < eps);
        assert!((uv0[1] * 260.0 - 1.0).abs() < eps);
        let uv_first_center = layout.remap_uv(1, [0.5 / 128.0, 0.5 / 128.0]);
        assert!((uv_first_center[0] * 260.0 - 131.5).abs() < eps);
        assert!((uv_first_center[1] * 260.0 - 1.5).abs() < eps);
        let uv_last_center = layout.remap_uv(1, [127.5 / 128.0, 127.5 / 128.0]);
        assert!((uv_last_center[0] * 260.0 - 258.5).abs() < eps);
        assert!((uv_last_center[1] * 260.0 - 128.5).abs() < eps);
        let uv1 = layout.remap_uv(1, [1.0, 1.0]);
        assert!((uv1[0] * 260.0 - 259.0).abs() < eps);
        assert!((uv1[1] * 260.0 - 129.0).abs() < eps);
        // Out-of-range UVs clamp identically to [0, 1].
        assert_eq!(layout.remap_uv(1, [-0.5, 1.5]), layout.remap_uv(1, [0.0, 1.0]));

        // Verify 1px repeated border packing (all 4 corners + edges + interior).
        let mut src = vec![0u8; 128 * 128 * 4];
        for y in 0..128 {
            for x in 0..128 {
                let off = (y * 128 + x) * 4;
                src[off] = x as u8;
                src[off + 1] = y as u8;
                src[off + 2] = 200;
                src[off + 3] = 255;
            }
        }
        let mut atlas = vec![0u8; layout.atlas_w as usize * layout.atlas_h as usize * 4];
        layout.pack_tile(2, &src, &mut atlas); // ox = 0, oy = 130
        let px = |x: usize, y: usize| -> [u8; 4] {
            let off = (y * layout.atlas_w as usize + x) * 4;
            atlas[off..off + 4].try_into().unwrap()
        };
        assert_eq!(px(0, 130), [0, 0, 200, 255]); // top-left corner border
        assert_eq!(px(1, 130), [0, 0, 200, 255]); // top edge border
        assert_eq!(px(129, 130), [127, 0, 200, 255]); // top-right corner border
        assert_eq!(px(0, 131), [0, 0, 200, 255]); // left edge border
        assert_eq!(px(1, 131), [0, 0, 200, 255]); // interior (0, 0)
        assert_eq!(px(43, 131 + 19), [42, 19, 200, 255]); // interior (42, 19)
        assert_eq!(px(128, 130 + 128), [127, 127, 200, 255]); // interior (127, 127)
        assert_eq!(px(129, 130 + 129), [127, 127, 200, 255]); // bottom-right corner border
        assert_eq!(px(0, 130 + 129), [0, 127, 200, 255]); // bottom-left corner border
    }

    #[test]
    fn lightmap_atlas_plan_handles_tcgen_lightmap_and_vertex_conflicts() {
        let bsp = World {
            version: 19,
            shaders: vec!["normal".into(), "tcgen_lm".into()],
            shader_flags: vec![0, 0],
            shader_contents: vec![0, 0],
            vertices: vec![Vertex::default(); 14],
            indices: vec![
                0, 1, 2, // face 0: lm 0, normal (clean)
                3, 4, 5, // face 1: lm 1, tcGen lightmap (excluded)
                6, 7, 8, // face 2: lm 0, normal (shares vert 8 with face 3 -> conflict!)
                8, 9, 10, // face 3: lm 1, normal (shares vert 8 with face 2 -> conflict!)
                11, 12, 13, // face 4: lm 0, normal (disjoint -> clean!)
            ],
            faces: vec![
                crate::world::Face {
                    indices: 0..3,
                    shader: 0,
                    lightmap: Some(0),
                    bounds: Bounds([0.; 3], [1.; 3]),
                },
                crate::world::Face {
                    indices: 3..6,
                    shader: 1,
                    lightmap: Some(1),
                    bounds: Bounds([0.; 3], [1.; 3]),
                },
                crate::world::Face {
                    indices: 6..9,
                    shader: 0,
                    lightmap: Some(0),
                    bounds: Bounds([0.; 3], [1.; 3]),
                },
                crate::world::Face {
                    indices: 9..12,
                    shader: 0,
                    lightmap: Some(1),
                    bounds: Bounds([0.; 3], [1.; 3]),
                },
                crate::world::Face {
                    indices: 12..15,
                    shader: 0,
                    lightmap: Some(0),
                    bounds: Bounds([0.; 3], [1.; 3]),
                },
            ],
            terrain: Vec::new(),
            maps: Vec::new(),
            models: std::iter::once(0..5).collect(),
            model_bounds: vec![Bounds([0.; 3], [1.; 3])],
            planes: Vec::new(),
            nodes: Vec::new(),
            leaves: Vec::new(),
            marks: Vec::new(),
            vis: Vec::new(),
            row_bytes: 0,
            lighting: crate::lighting::MapLights::parse(&[], &[]),
            grid: None,
        };
        let kinds = [
            crate::sky::SurfaceKind::OpaqueCandidate,
            crate::sky::SurfaceKind::OpaqueCandidate,
        ];
        let plan = plan_lightmap_atlas(&bsp, &kinds, 2, |sh| sh == 1);
        assert!(plan.any_atlas);
        assert_eq!(plan.face_uses_atlas, vec![true, false, false, false, true]);
        assert_eq!(plan.needs_fallback, vec![true, true]);
        // Clean faces' vertices get remapped to lm 0; excluded/conflicted faces' vertices stay -2.
        assert_eq!(&plan.vert_lm[0..3], &[0, 0, 0]);
        assert_eq!(&plan.vert_lm[3..11], &[-2; 8]);
        assert_eq!(&plan.vert_lm[11..14], &[0, 0, 0]);
    }

    #[test]
    fn entity_lookup_o1_preserves_first_match_and_reset_semantics() {
        let mut lookup = EntityLookup::default();
        lookup.sync_frame(0);
        lookup.sync_sub(0);
        lookup.record_frame(42, 0);
        lookup.record_sub(42, 0);
        // Duplicate entityNumber must preserve first-match index (0), matching iter().find().
        lookup.record_frame(42, 1);
        lookup.record_sub(42, 1);
        // Out-of-range entity numbers use overflow map.
        lookup.record_frame(-7, 2);
        lookup.record_sub(-7, 2);
        lookup.record_frame(2048, 3);
        lookup.record_sub(2048, 3);

        assert_eq!(lookup.find_frame(42, 4), Some(Some(0)));
        assert_eq!(lookup.find_sub(42, 4), Some(Some(0)));
        assert_eq!(lookup.find_frame(-7, 4), Some(Some(2)));
        assert_eq!(lookup.find_frame(2048, 4), Some(Some(3)));
        assert_eq!(lookup.find_frame(99, 4), Some(None));
        // Length mismatch signals out-of-sync fallback (None).
        assert_eq!(lookup.find_frame(42, 5), None);

        // ClearScene resets sub lookup without disturbing frame lookup.
        lookup.reset_sub();
        assert_eq!(lookup.find_sub(42, 0), Some(None));
        assert_eq!(lookup.find_frame(42, 4), Some(Some(0)));

        // BeginFrame sync with len == 0 resets frame lookup via O(1) generation bump.
        lookup.sync_frame(0);
        assert_eq!(lookup.find_frame(42, 0), Some(None));
    }

    #[test]
    fn submission_clear_retains_capacities() {
        let mut sub = Submission::default();
        sub.polys.push((1, 0..3));
        sub.poly_verts.extend_from_slice(&[Vertex::default(); 3]);
        sub.entities.push(0);
        sub.skinned_passes.push((0, 6, 3));
        sub.skinned_pass_scratch.push((0..6, 3));
        sub.bones.push(GpuBone::IDENTITY);
        sub.morph_weights.push(0.5);
        sub.lights.push(Light::default());
        sub.verts = 3;
        sub.clear();
        assert!(sub.polys.is_empty());
        assert!(sub.poly_verts.is_empty());
        assert!(sub.entities.is_empty());
        assert!(sub.skinned_passes.is_empty());
        assert!(sub.skinned_pass_scratch.is_empty());
        assert!(sub.bones.is_empty());
        assert!(sub.morph_weights.is_empty());
        assert!(sub.lights.is_empty());
        assert_eq!(sub.verts, 0);
        assert!(sub.polys.capacity() >= 1);
        assert!(sub.poly_verts.capacity() >= 3);
        assert!(sub.entities.capacity() >= 1);
        assert!(sub.skinned_passes.capacity() >= 1);
        assert!(sub.skinned_pass_scratch.capacity() >= 1);
        assert!(sub.bones.capacity() >= 1);
        assert!(sub.morph_weights.capacity() >= 1);
        assert!(sub.lights.capacity() >= 1);
    }

    #[test]
    fn fast_u64_table_handles_insert_lookup_grow_and_o1_reset() {
        let mut tbl = FastU64Table::default();
        assert!(!tbl.contains(0));
        assert!(!tbl.contains(42));

        // Insert 200 keys to exercise multiple power-of-two table growths (64 -> 128 -> 256 -> 512).
        for k in 0..200u64 {
            let key = (k << 32) | (k.wrapping_mul(7) & 0xFFFF);
            let mut created = false;
            let val = tbl.get_or_insert_with(key, || {
                created = true;
                k as u32 + 10
            });
            assert!(created);
            assert_eq!(val, k as u32 + 10);
        }
        let cap_after_grow = tbl.slots.len();
        assert!(cap_after_grow >= 512 && cap_after_grow.is_power_of_two());

        // Re-querying all keys must hit without invoking `make` or growing.
        for k in 0..200u64 {
            let key = (k << 32) | (k.wrapping_mul(7) & 0xFFFF);
            assert!(tbl.contains(key));
            let val = tbl.get_or_insert_with(key, || panic!("expected cache hit"));
            assert_eq!(val, k as u32 + 10);
        }
        assert!(!tbl.contains(u64::MAX));
        assert_eq!(tbl.slots.len(), cap_after_grow);

        // O(1) reset invalidates all keys while preserving allocated table storage.
        tbl.reset();
        assert_eq!(tbl.slots.len(), cap_after_grow);
        for k in 0..200u64 {
            let key = (k << 32) | (k.wrapping_mul(7) & 0xFFFF);
            assert!(!tbl.contains(key));
        }

        // Re-inserting with new values succeeds with zero growth.
        for k in 0..200u64 {
            let key = (k << 32) | (k.wrapping_mul(7) & 0xFFFF);
            let val = tbl.get_or_insert_with(key, || k as u32 + 500);
            assert_eq!(val, k as u32 + 500);
        }
        assert_eq!(tbl.slots.len(), cap_after_grow);

        // Generation wraparound resets cleanly to stamp 1.
        tbl.stamp = u32::MAX;
        tbl.reset();
        assert_eq!(tbl.stamp, 1);
        assert!(!tbl.contains(0));
        tbl.insert(12345, 77);
        assert!(tbl.contains(12345));
        assert_eq!(tbl.get_or_insert_with(12345, || 0), 77);
    }

    #[test]
    fn fast_skinned_batch_table_groups_and_resets_without_allocation() {
        let mut tbl = FastSkinnedBatchTable::default();
        let make_key = |mesh_id: usize, shader: i32, layer_pass: u8| SkinnedBatchKey {
            mesh_id,
            idx_start: 0,
            idx_end: 36,
            shader,
            shader_time_bits: 0.0f32.to_bits(),
            layer_pass,
        };

        for i in 0..80usize {
            let key = make_key(0x1000 + i * 16, (i % 5) as i32, (i % 4) as u8);
            let idx = tbl.get_or_insert_with(key, || i as u32);
            assert_eq!(idx, i as u32);
        }
        let cap = tbl.slots.len();
        assert!(cap >= 256 && cap.is_power_of_two());

        // Duplicate keys map to their original batch index; differing layer_pass creates a new key.
        let k0 = make_key(0x1000, 0, 0);
        assert_eq!(tbl.get_or_insert_with(k0, || 999), 0);
        let k0_vm = make_key(0x1000, 0, 2);
        assert_eq!(tbl.get_or_insert_with(k0_vm, || 80), 80);

        tbl.reset();
        assert_eq!(tbl.slots.len(), cap);
        assert_eq!(tbl.get_or_insert_with(k0, || 42), 42);
        assert_eq!(tbl.slots.len(), cap);
    }

    #[test]
    fn bsp_shader_canon_merges_duplicate_opaque_handles_only() {
        use crate::sky::SurfaceKind::*;
        let kinds = [
            Hidden,
            OpaqueCandidate,
            Sky,
            OpaqueCandidate,
            OpaqueCandidate,
            OpaqueCandidate,
        ];
        let shaders = [0, 10, 10, 20, 10, 20];
        let canon = build_bsp_shader_canon(&kinds, &shaders);
        assert_eq!(canon, vec![0, 1, 2, 3, 1, 3]);
    }

    #[test]
    fn prop_surface_table_and_hot_placements_build_dense_flat_ids() {
        let s0 = [
            StaticSurface {
                indices: 0..6,
                mega_indices: 100..106,
                bounds: Bounds([0.; 3], [1.; 3]),
                shader: 11,
            },
            StaticSurface {
                indices: 6..6,
                mega_indices: 106..106,
                bounds: Bounds([0.; 3], [1.; 3]),
                shader: 12,
            },
            StaticSurface {
                indices: 6..18,
                mega_indices: 106..118,
                bounds: Bounds([0.; 3], [2.; 3]),
                shader: 13,
            },
        ];
        let s1 = [StaticSurface {
            indices: 0..12,
            mega_indices: 200..212,
            bounds: Bounds([-1.; 3], [1.; 3]),
            shader: 14,
        }];

        // Mega-mesh path packs all non-empty surfaces with mega_indices and vertex_base.
        let (surfs_mega, ranges_mega) = build_prop_surface_entries(
            true,
            [(false, 1000, s0.as_slice()), (false, 2000, s1.as_slice())],
        );
        assert_eq!(ranges_mega, vec![0..2, 2..3]);
        assert_eq!(surfs_mega.len(), 3);
        assert_eq!(surfs_mega[0].indices, 100..106);
        assert_eq!(surfs_mega[0].vertex_base, 1000);
        assert_eq!(surfs_mega[1].shader, 13);
        assert_eq!(surfs_mega[2].indices, 200..212);
        assert_eq!(surfs_mega[2].vertex_base, 2000);

        // Fallback per-mesh path skips meshes lacking a per-mesh GPU buffer and zeros vertex_base.
        let (surfs_fb, ranges_fb) = build_prop_surface_entries(
            false,
            [(true, 1000, s0.as_slice()), (false, 2000, s1.as_slice())],
        );
        assert_eq!(ranges_fb, vec![0..2, 2..2]);
        assert_eq!(surfs_fb.len(), 2);
        assert_eq!(surfs_fb[0].indices, 0..6);
        assert_eq!(surfs_fb[0].vertex_base, 0);

        let placements = [
            StaticPropPlacement {
                mesh_id: 0,
                matrix: translation_matrix([0.; 3]),
                color_offset: BakedColorTable::NONE,
            },
            StaticPropPlacement {
                mesh_id: 1,
                matrix: translation_matrix([0.; 3]),
                color_offset: BakedColorTable::NONE,
            },
        ];
        let bounds = [
            Bounds([10., 20., 30.], [30., 40., 50.]),
            Bounds([-4., -6., -8.], [4., 6., 8.]),
        ];
        let hot = build_static_prop_hot(&placements, &bounds, &ranges_mega);
        assert_eq!(hot.len(), 2);
        assert_eq!((hot[0].surf_start, hot[0].surf_end), (0, 2));
        assert_eq!(hot[0].center, [20., 30., 40.]);
        assert_eq!((hot[1].surf_start, hot[1].surf_end), (2, 3));
        assert_eq!(hot[1].center, [0., 0., 0.]);
    }

    #[test]
    fn terrain_cull_blocks_match_scalar_camera_sees() {
        use crate::sky::SurfaceKind::*;
        let mut rd: refdef_t = unsafe { std::mem::zeroed() };
        rd.width = 800;
        rd.height = 600;
        rd.fov_x = 90.;
        rd.viewaxis = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
        rd.vieworg = [0., 0., 0.];
        let cam = Camera::new(&rd, 4.).unwrap();

        let kinds = [OpaqueCandidate, Hidden, Sky];
        let terrain = [
            crate::world::Face {
                indices: 0..3,
                shader: 0,
                lightmap: None,
                bounds: Bounds([100., -10., -10.], [110., 10., 10.]), // visible
            },
            crate::world::Face {
                indices: 3..6,
                shader: 0,
                lightmap: None,
                bounds: Bounds([-110., -10., -10.], [-100., 10., 10.]), // behind camera
            },
            crate::world::Face {
                indices: 6..9,
                shader: 1, // Hidden
                lightmap: None,
                bounds: Bounds([200., -10., -10.], [210., 10., 10.]),
            },
            crate::world::Face {
                indices: 9..9, // empty opaque
                shader: 0,
                lightmap: None,
                bounds: Bounds([300., -10., -10.], [310., 10., 10.]),
            },
            crate::world::Face {
                indices: 9..12,
                shader: 0,
                lightmap: None,
                bounds: Bounds([400., -10., -10.], [410., 10., 10.]), // visible (block 1)
            },
            crate::world::Face {
                indices: 12..15,
                shader: 0,
                lightmap: None,
                bounds: Bounds([10., 5000., -10.], [20., 5010., 10.]), // outside frustum
            },
            crate::world::Face {
                indices: 15..15,
                shader: 2, // Sky
                lightmap: None,
                bounds: Bounds([500., -10., -10.], [510., 10., 10.]), // visible sky
            },
        ];

        let blocks = build_terrain_cull_blocks(&terrain, &kinds);
        assert_eq!(blocks.len(), 2);
        let mut simd_visible = Vec::new();
        for (block_idx, blk) in blocks.iter().enumerate() {
            let mut mask =
                cam.sees_4(blk.cx, blk.cy, blk.cz, blk.ex, blk.ey, blk.ez) & blk.valid_mask;
            let base = block_idx * 4;
            while mask != 0 {
                let lane = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                simd_visible.push(base + lane);
            }
        }
        assert_eq!(simd_visible, vec![0, 4, 6]);
    }

    #[test]
    fn dist_sq_key_and_transform_bounds_fast_match_reference() {
        let eye = [10., -20., 5.];
        let pts = [
            eye,
            [10.001, -20., 5.],
            [11., -20., 5.],
            [25., 40., -10.],
            [5000., -3000., 1200.],
        ];
        let keys: Vec<u32> = pts.iter().map(|&p| dist_sq_key(p, eye)).collect();
        for w in keys.windows(2) {
            assert!(w[0] < w[1]);
        }
        let b = Bounds([8., -24., 1.], [14., -16., 9.]); // center = [11., -20., 5.]
        assert_eq!(bounds_dist_sq_key(b, eye), dist_sq_key([11., -20., 5.], eye));

        // Compare `transform_bounds_fast` against 8-corner `tiki::transform_bounds`.
        let m = placement_matrix([123.5, -45.25, 67.0], [23.0, 145.0, -37.0], 1.75);
        let local = Bounds([-12.5, 3.0, -8.0], [24.0, 19.5, 42.0]);
        let fast = transform_bounds_fast(local, m);
        let ref_b = transform_bounds(local, m);
        for k in 0..3 {
            assert!((fast.0[k] - ref_b.0[k]).abs() < 1e-4);
            assert!((fast.1[k] - ref_b.1[k]).abs() < 1e-4);
        }
        // Degenerate empty bounds pass through identically.
        let empty = Bounds([5., 0., 0.], [1., 10., 10.]);
        assert_eq!(transform_bounds_fast(empty, m), transform_bounds(empty, m));
    }

    #[test]
    fn inline_model_bounds_pack_skies_and_cap_hint_behave_cleanly() {
        use crate::sky::SurfaceKind::*;
        let bsp = World {
            version: 19,
            shaders: vec!["solid".into(), "hidden".into()],
            shader_flags: vec![0, 0],
            shader_contents: vec![0, 0],
            vertices: Vec::new(),
            indices: vec![0, 1, 2, 0, 1, 2, 0, 1, 2],
            faces: vec![
                crate::world::Face {
                    indices: 0..3,
                    shader: 0,
                    lightmap: None,
                    bounds: Bounds([-10., -5., 0.], [10., 5., 20.]),
                },
                crate::world::Face {
                    indices: 3..6,
                    shader: 0,
                    lightmap: None,
                    bounds: Bounds([5., -20., -4.], [30., 15., 10.]),
                },
                crate::world::Face {
                    indices: 6..9,
                    shader: 1, // Hidden
                    lightmap: None,
                    bounds: Bounds([-999.; 3], [999.; 3]),
                },
            ],
            terrain: Vec::new(),
            maps: Vec::new(),
            models: vec![0..3, 2..3, 0..0],
            model_bounds: Vec::new(),
            planes: Vec::new(),
            nodes: Vec::new(),
            leaves: Vec::new(),
            marks: Vec::new(),
            vis: Vec::new(),
            row_bytes: 0,
            lighting: crate::lighting::MapLights::parse(&[], &[]),
            grid: None,
        };
        let kinds = [OpaqueCandidate, Hidden];
        let im_bounds = build_inline_model_bounds(&bsp, &kinds);
        assert_eq!(
            im_bounds,
            vec![
                Some(Bounds([-10., -20., -4.], [30., 15., 20.])),
                None,
                None,
            ]
        );

        let (skies, sky_for_shader) = pack_skies(
            5,
            [(
                3,
                super::Sky {
                    faces: [None; 6],
                    clouds: None,
                },
            )],
        );
        assert_eq!(skies.len(), 1);
        assert_eq!(
            sky_for_shader,
            vec![u32::MAX, u32::MAX, u32::MAX, 0, u32::MAX]
        );

        // Capacity hint grows with 6.25% headroom and decays smoothly when shrinking/unused.
        assert_eq!(update_cap_hint(0, 0), 0);
        assert_eq!(update_cap_hint(0, 160), 170);
        assert_eq!(update_cap_hint(170, 160), 169);
        assert_eq!(update_cap_hint(16, 0), 14);
    }
}
