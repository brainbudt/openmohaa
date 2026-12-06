//! Engine-owned TIKIs are evaluated synchronously on the client thread. Submit
//! dynamic geometry while the entity's borrowed bone controllers are still live.
//! A Batch owns all resulting vertices, indices and material handles.
use crate::{
    abi::{RefImport, dtiki_t, orientation_t, qboolean, refEntity_t},
    world::{Bounds, Matrix, V3, Vertex},
};
use bytemuck::{Pod, Zeroable};
use rayon::prelude::*;
use std::{
    collections::HashMap,
    ffi::{CStr, CString, c_char},
    ops::Range,
    ptr::{self, NonNull},
};

pub const MAX_BONES: usize = 200;
pub const MAX_TIKI_SHADERS: usize = 4;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct GpuBone {
    pub row0: [f32; 4],
    pub row1: [f32; 4],
    pub row2: [f32; 4],
}
impl GpuBone {
    pub const IDENTITY: Self = Self {
        row0: [1., 0., 0., 0.],
        row1: [0., 1., 0., 0.],
        row2: [0., 0., 1., 0.],
    };
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct GpuMorphDelta {
    pub offset: [f32; 3],
    pub slot: u32,
}
const _: () = assert!(size_of::<GpuMorphDelta>() == 16);
const _: () = assert!(std::mem::offset_of!(GpuMorphDelta, offset) == 0);
const _: () = assert!(std::mem::offset_of!(GpuMorphDelta, slot) == 12);

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct GpuExtraWeight {
    pub offset: [f32; 3],
    pub weight: f32,
    pub bone: u32,
    pub pad: [u32; 3],
}
const _: () = assert!(size_of::<GpuExtraWeight>() == 32);
const _: () = assert!(std::mem::offset_of!(GpuExtraWeight, offset) == 0);
const _: () = assert!(std::mem::offset_of!(GpuExtraWeight, weight) == 12);
const _: () = assert!(std::mem::offset_of!(GpuExtraWeight, bone) == 16);
const _: () = assert!(std::mem::offset_of!(GpuExtraWeight, pad) == 20);

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct SkinnedVertex {
    /// Each weight `[offset.x, offset.y, offset.z, bone_weight]` relative to its bone.
    pub offsets: [[f32; 4]; 4],
    /// Remapped local channel indices (`0..bone_count`).
    pub bones: [u32; 4],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    /// Packed `(start << 8) | count` into the shared `GpuMorphDelta` pool.
    pub morph_span: u32,
    /// Packed `(start << 8) | count` into the shared `GpuExtraWeight` pool.
    pub extra_weight_span: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct GpuEntityLighting {
    /// `xyz` = ambient RGB in `0..=255` scale, `w` = directional light count (`0..=8`).
    pub ambient_count: [f32; 4],
    /// Normalized `0..=1` entity `shaderRGBA`.
    pub shader_rgba: [f32; 4],
    /// World-space directional light axes (`xyz`).
    pub light_axis: [[f32; 4]; 8],
    /// Directional light colors in `0..=255` scale (`xyz`).
    pub light_color: [[f32; 4]; 8],
}
impl GpuEntityLighting {
    pub fn unlit(shader_rgba: [u8; 4]) -> Self {
        Self {
            ambient_count: [255., 255., 255., 0.],
            shader_rgba: shader_rgba.map(|c| f32::from(c) / 255.),
            light_axis: [[0.; 4]; 8],
            light_color: [[0.; 4]; 8],
        }
    }
    pub fn from_model_lighting(
        lighting: &crate::lighting::ModelLighting,
        shader_rgba: [u8; 4],
    ) -> Self {
        let mut dst = Self::default();
        unsafe { wgt_pack_lighting(lighting, shader_rgba.as_ptr(), &mut dst) };
        dst
    }
}

const _: () = assert!(size_of::<GpuBone>() == 48);
const _: () = assert!(size_of::<SkinnedVertex>() == 108);
const _: () = assert!(std::mem::offset_of!(SkinnedVertex, offsets) == 0);
const _: () = assert!(std::mem::offset_of!(SkinnedVertex, bones) == 64);
const _: () = assert!(std::mem::offset_of!(SkinnedVertex, normal) == 80);
const _: () = assert!(std::mem::offset_of!(SkinnedVertex, uv) == 92);
const _: () = assert!(std::mem::offset_of!(SkinnedVertex, morph_span) == 100);
const _: () = assert!(std::mem::offset_of!(SkinnedVertex, extra_weight_span) == 104);
const _: () = assert!(size_of::<GpuEntityLighting>() == 288);

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct Counts {
    vertices: u32,
    indices: u32,
    surfaces: u32,
}
#[repr(C)]
#[derive(Copy, Clone, Default)]
struct NativeSurface {
    first: u32,
    count: u32,
    shader: *const c_char,
    override_handle: i32,
}
#[repr(C)]
struct Output {
    vertices: *mut Vertex,
    indices: *mut u32,
    surfaces: *mut NativeSurface,
    capacity: Counts,
    used: Counts,
}
#[repr(C)]
#[derive(Copy, Clone)]
struct NativeSkinnedSurface {
    first: u32,
    count: u32,
    num_skins: i32,
    default_flags: i32,
    shaders: [*const c_char; MAX_TIKI_SHADERS],
    _has_morphs: u8,
    _gpu_skinnable: u8,
    _pad: [u8; 2],
}
impl Default for NativeSkinnedSurface {
    fn default() -> Self {
        Self {
            first: 0,
            count: 0,
            num_skins: 0,
            default_flags: 0,
            shaders: [ptr::null(); MAX_TIKI_SHADERS],
            _has_morphs: 0,
            _gpu_skinnable: 0,
            _pad: [0; 2],
        }
    }
}
#[repr(C)]
#[derive(Copy, Clone, Default)]
struct NativeSkinnedCounts {
    base: Counts,
    morph_deltas: u32,
    extra_weights: u32,
    morph_slots: u32,
}
const _: () = assert!(size_of::<NativeSkinnedCounts>() == 24);
const _: () = assert!(std::mem::offset_of!(NativeSkinnedCounts, base) == 0);
const _: () = assert!(std::mem::offset_of!(NativeSkinnedCounts, morph_deltas) == 12);
const _: () = assert!(std::mem::offset_of!(NativeSkinnedCounts, extra_weights) == 16);
const _: () = assert!(std::mem::offset_of!(NativeSkinnedCounts, morph_slots) == 20);

#[repr(C)]
struct NativeSkinnedFullOutput {
    vertices: *mut SkinnedVertex,
    indices: *mut u32,
    surfaces: *mut NativeSkinnedSurface,
    morph_deltas: *mut GpuMorphDelta,
    extra_weights: *mut GpuExtraWeight,
    morph_slots: *mut u16,
    capacity: NativeSkinnedCounts,
    used: NativeSkinnedCounts,
    load_scale: f32,
    bone_count: u32,
    all_gpu_skinnable: u8,
    has_any_morphs: u8,
    has_extra_weights: u8,
    _pad: u8,
}
const _: () = assert!(
    std::mem::offset_of!(NativeSkinnedFullOutput, capacity) == 6 * size_of::<*mut u8>()
);
const _: () = assert!(
    std::mem::offset_of!(NativeSkinnedFullOutput, used) == 6 * size_of::<*mut u8>() + 24
);
const _: () = assert!(
    std::mem::offset_of!(NativeSkinnedFullOutput, load_scale) == 6 * size_of::<*mut u8>() + 48
);
const _: () = assert!(
    std::mem::offset_of!(NativeSkinnedFullOutput, bone_count) == 6 * size_of::<*mut u8>() + 52
);
const _: () = assert!(
    std::mem::offset_of!(NativeSkinnedFullOutput, all_gpu_skinnable)
        == 6 * size_of::<*mut u8>() + 56
);
const _: () = assert!(
    std::mem::offset_of!(NativeSkinnedFullOutput, has_any_morphs) == 6 * size_of::<*mut u8>() + 57
);
const _: () = assert!(
    std::mem::offset_of!(NativeSkinnedFullOutput, has_extra_weights)
        == 6 * size_of::<*mut u8>() + 58
);

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct NativePoseResult {
    bone_count: u32,
    has_active_morphs: i32,
    load_scale: f32,
    radius: f32,
    mins: [f32; 3],
    maxs: [f32; 3],
}
const _: () = assert!(size_of::<NativePoseResult>() == 40);
const _: () = assert!(size_of::<Vertex>() == 32 && std::mem::offset_of!(Vertex, color) == 28);

unsafe extern "C" {
    fn wgt_register(ri: &RefImport, name: *const c_char, used: qboolean) -> *mut dtiki_t;
    fn wgt_bounds(ri: &RefImport, t: *mut dtiki_t, mins: *mut f32, maxs: *mut f32);
    fn wgt_radius(ri: &RefImport, t: *mut dtiki_t) -> f32;
    fn wgt_pose(ri: &RefImport, e: &refEntity_t) -> i32;
    fn wgt_orientation(ri: &RefImport, e: &refEntity_t, tag: i32) -> orientation_t;
    fn wgt_on_ground(ri: &RefImport, e: &refEntity_t, tag: i32, threshold: f32) -> qboolean;
    fn wgt_measure(ri: &RefImport, t: *mut dtiki_t, out: &mut Counts) -> i32;
    fn wgt_skin(
        ri: &RefImport,
        e: &refEntity_t,
        ambient: *const crate::lighting::ModelLighting,
        out: &mut Output,
    ) -> i32;
    fn wgt_bake_local(ri: &RefImport, t: *mut dtiki_t, out: &mut Output) -> i32;
    fn wgt_measure_skinned_full(
        ri: &RefImport,
        t: *mut dtiki_t,
        out: &mut NativeSkinnedCounts,
    ) -> i32;
    fn wgt_extract_skinned_full(
        ri: &RefImport,
        t: *mut dtiki_t,
        out: &mut NativeSkinnedFullOutput,
    ) -> i32;
    fn wgt_eval_pose(
        ri: &RefImport,
        e: &refEntity_t,
        bones_out: *mut GpuBone,
        bones_capacity: u32,
        result: &mut NativePoseResult,
    ) -> i32;
    fn wgt_eval_pose_ex(
        ri: &RefImport,
        e: &refEntity_t,
        bones_out: *mut GpuBone,
        bones_capacity: u32,
        result: &mut NativePoseResult,
        query_morphs: i32,
        morph_indices: *const u16,
        num_morph_indices: i32,
        morph_weights_out: *mut f32,
        has_active_morphs_out: *mut i32,
    ) -> i32;
    fn wgt_pack_lighting(
        src: *const crate::lighting::ModelLighting,
        rgba: *const u8,
        dst: *mut GpuEntityLighting,
    );
    fn wgt_set_frame_number(frame_number: i32);
    fn wgt_invalidate_pose_cache();
}

/// Renderer export callback wired into `table::EXPORTS.SetFrameNumber`.
/// Updates the C TIKI bridge's per-frame pose cache generation.
pub extern "C" fn SetFrameNumber(frame: i32) {
    crate::guard_void(|| unsafe { wgt_set_frame_number(frame) });
}

/// Invalidates the C per-frame pose cache and static rest-pose cache.
/// Call whenever TIKI models are freed or unloaded (`FreeModels`, `LoadWorld`).
pub fn invalidate_pose_cache() {
    unsafe { wgt_invalidate_pose_cache() };
}

#[derive(Clone, Copy)]
pub struct Engine<'a>(&'a RefImport);
/// A token for a model in the engine cache. Discard cached tokens on FreeModels.
#[derive(Clone, Copy)]
pub struct Tiki(NonNull<dtiki_t>);
impl Tiki {
    pub fn as_ptr(self) -> *mut dtiki_t {
        self.0.as_ptr()
    }
}
impl<'a> Engine<'a> {
    /// # Safety
    /// Use the live client's initialized imports on its renderer thread. All
    /// tokens supplied to this instance must belong to the current cache
    /// generation and remain valid across calls, including material resolution.
    pub unsafe fn new(ri: &'a RefImport) -> Self {
        Self(ri)
    }

    pub fn register(self, path: &CStr, used: bool) -> Option<Tiki> {
        if path.to_bytes().len() >= 1024 {
            return None;
        }
        NonNull::new(unsafe { wgt_register(self.0, path.as_ptr(), used.into()) }).map(Tiki)
    }
    pub fn end(self, t: Tiki) {
        if let Some(end) = self.0.CG_EndTiki {
            unsafe { end(t.as_ptr()) }
        }
    }
    pub fn bounds(self, t: Tiki) -> Bounds {
        let mut b = Bounds([0.; 3], [0.; 3]);
        unsafe { wgt_bounds(self.0, t.as_ptr(), b.0.as_mut_ptr(), b.1.as_mut_ptr()) };
        b
    }
    pub fn radius(self, t: Tiki) -> f32 {
        unsafe { wgt_radius(self.0, t.as_ptr()) }
    }

    pub fn pose(self, entity: Entity<'_>) -> bool {
        unsafe { wgt_pose(self.0, entity.0) != 0 }
    }
    pub fn orientation(self, entity: Entity<'_>, tag: i32) -> orientation_t {
        unsafe { wgt_orientation(self.0, entity.0, tag) }
    }
    pub fn on_ground(self, entity: Entity<'_>, tag: i32, threshold: f32) -> bool {
        unsafe { wgt_on_ground(self.0, entity.0, tag, threshold) != 0 }
    }
    pub fn skin(
        self,
        entity: Entity<'_>,
        ambient: &crate::lighting::ModelLighting,
        shader: impl FnMut(&str) -> i32,
    ) -> Result<Batch, &'static str> {
        let t = NonNull::new(entity.0.tiki).ok_or("entity has no TIKI")?;
        self.geometry(
            Tiki(t),
            |out| unsafe { wgt_skin(self.0, entity.0, ambient, out) },
            shader,
        )
    }
    /// Bakes a static TIKI rest-pose mesh once in local model space (origin 0, identity
    /// axis, scale 1, white vertex color), preserving exact BSP RGB vertex slot order.
    #[allow(dead_code)]
    pub fn bake_local(
        self,
        t: Tiki,
        shader: impl FnMut(&str) -> i32,
    ) -> Result<Batch, &'static str> {
        self.geometry(
            t,
            |out| unsafe { wgt_bake_local(self.0, t.as_ptr(), out) },
            shader,
        )
    }
    /// Bakes a static TIKI rest-pose mesh without resolving shader handles yet,
    /// returning raw surface shader names so textures can be decoded in parallel.
    pub fn bake_local_raw(self, t: Tiki) -> Result<RawBatch, &'static str> {
        let mut cap = Counts::default();
        if unsafe { wgt_measure(self.0, t.as_ptr(), &mut cap) } == 0 {
            return Err("invalid TIKI mesh");
        }
        fn buffer<T: Clone + Default>(n: u32) -> Result<Vec<T>, &'static str> {
            let mut v = Vec::new();
            v.try_reserve_exact(n as usize)
                .map_err(|_| "TIKI allocation failed")?;
            v.resize(n as usize, T::default());
            Ok(v)
        }
        let mut vertices: Vec<Vertex> = buffer(cap.vertices)?;
        let mut indices: Vec<u32> = buffer(cap.indices)?;
        let mut passes: Vec<NativeSurface> = buffer(cap.surfaces)?;
        let mut out = Output {
            vertices: vertices.as_mut_ptr(),
            indices: indices.as_mut_ptr(),
            surfaces: passes.as_mut_ptr(),
            capacity: cap,
            used: Counts::default(),
        };
        if unsafe { wgt_bake_local(self.0, t.as_ptr(), &mut out) } == 0 {
            return Err("invalid TIKI pose, colors or surface data");
        }
        vertices.truncate(out.used.vertices as usize);
        indices.truncate(out.used.indices as usize);
        let mut surfaces = Vec::new();
        let mut bounds = Bounds([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
        for pass in passes.into_iter().take(out.used.surfaces as usize) {
            let range = pass.first
                ..pass
                    .first
                    .checked_add(pass.count)
                    .ok_or("TIKI surface range overflow")?;
            let mut surf_bounds = Bounds([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
            for &index in indices
                .get(range.start as usize..range.end as usize)
                .ok_or("invalid TIKI surface range")?
            {
                let xyz = vertices
                    .get(index as usize)
                    .ok_or("invalid TIKI surface index")?
                    .xyz;
                for (i, x) in xyz.into_iter().enumerate() {
                    surf_bounds.0[i] = surf_bounds.0[i].min(x);
                    surf_bounds.1[i] = surf_bounds.1[i].max(x);
                }
            }
            for i in 0..3 {
                bounds.0[i] = bounds.0[i].min(surf_bounds.0[i]);
                bounds.1[i] = bounds.1[i].max(surf_bounds.1[i]);
            }
            let shader_name = (!pass.shader.is_null()).then(|| {
                unsafe { CStr::from_ptr(pass.shader) }
                    .to_string_lossy()
                    .into_owned()
            });
            surfaces.push(RawSurface {
                indices: range,
                bounds: surf_bounds,
                shader_name,
                override_handle: pass.override_handle,
            });
        }
        Ok(RawBatch {
            vertices,
            indices,
            bounds,
            surfaces,
        })
    }
    /// Extracts immutable full GPU-skinning geometry, surface metadata, morph target deltas,
    /// and overflow (>4) bone weights for a TIKI.
    pub fn extract_skinned(
        self,
        t: Tiki,
        mut shader: impl FnMut(&str) -> i32,
    ) -> Result<ExtractedSkinned, &'static str> {
        let mut cap = NativeSkinnedCounts::default();
        if unsafe { wgt_measure_skinned_full(self.0, t.as_ptr(), &mut cap) } == 0 {
            return Err("invalid TIKI mesh");
        }
        fn buffer<T: Clone + Default>(n: u32) -> Result<Vec<T>, &'static str> {
            let mut v = Vec::new();
            v.try_reserve_exact(n as usize)
                .map_err(|_| "TIKI allocation failed")?;
            v.resize(n as usize, T::default());
            Ok(v)
        }
        let mut vertices: Vec<SkinnedVertex> = buffer(cap.base.vertices)?;
        let mut indices: Vec<u32> = buffer(cap.base.indices)?;
        let mut raw_surfaces: Vec<NativeSkinnedSurface> = buffer(cap.base.surfaces)?;
        let mut morph_deltas: Vec<GpuMorphDelta> = buffer(cap.morph_deltas)?;
        let mut extra_weights: Vec<GpuExtraWeight> = buffer(cap.extra_weights)?;
        let mut morph_slots: Vec<u16> = buffer(cap.morph_slots)?;
        let mut out = NativeSkinnedFullOutput {
            vertices: vertices.as_mut_ptr(),
            indices: indices.as_mut_ptr(),
            surfaces: raw_surfaces.as_mut_ptr(),
            morph_deltas: morph_deltas.as_mut_ptr(),
            extra_weights: extra_weights.as_mut_ptr(),
            morph_slots: morph_slots.as_mut_ptr(),
            capacity: cap,
            used: NativeSkinnedCounts::default(),
            load_scale: 1.,
            bone_count: 0,
            all_gpu_skinnable: 0,
            has_any_morphs: 0,
            has_extra_weights: 0,
            _pad: 0,
        };
        if unsafe { wgt_extract_skinned_full(self.0, t.as_ptr(), &mut out) } == 0 {
            return Err("failed to extract skinned TIKI mesh");
        }
        vertices.truncate(out.used.base.vertices as usize);
        indices.truncate(out.used.base.indices as usize);
        morph_deltas.truncate(out.used.morph_deltas as usize);
        extra_weights.truncate(out.used.extra_weights as usize);
        morph_slots.truncate(out.used.morph_slots as usize);
        let has_any_morphs = out.has_any_morphs != 0 && !morph_slots.is_empty();
        if !has_any_morphs {
            morph_slots.clear();
            morph_deltas.clear();
        }
        let mut surfaces = Vec::with_capacity(out.used.base.surfaces as usize);
        for raw in raw_surfaces
            .into_iter()
            .take(out.used.base.surfaces as usize)
        {
            let range = raw.first
                ..raw
                    .first
                    .checked_add(raw.count)
                    .ok_or("skinned TIKI surface range overflow")?;
            if range.end as usize > indices.len() {
                return Err("invalid skinned TIKI surface range");
            }
            let mut shaders = [0; MAX_TIKI_SHADERS];
            for (slot, &ptr) in shaders.iter_mut().zip(&raw.shaders) {
                if !ptr.is_null() {
                    *slot = shader(&unsafe { CStr::from_ptr(ptr) }.to_string_lossy());
                }
            }
            surfaces.push(SkinnedSurface {
                indices: range,
                num_skins: raw.num_skins,
                default_flags: raw.default_flags,
                shaders,
            });
        }
        let has_extra_weights = out.has_extra_weights != 0 && !extra_weights.is_empty();
        Ok(ExtractedSkinned {
            vertices,
            indices,
            surfaces,
            morph_deltas,
            extra_weights,
            morph_slots,
            load_scale: out.load_scale,
            bone_count: out.bone_count,
            all_gpu_skinnable: out.all_gpu_skinnable != 0,
            has_any_morphs,
            has_extra_weights,
        })
    }
    /// Evaluates only the bone palette and morph activity for an entity (zero temporary malloc).
    /// Appends the evaluated bones directly onto `bones_out` and returns the slice offset.
    #[allow(dead_code)]
    pub fn eval_pose(self, entity: Entity<'_>, bones_out: &mut Vec<GpuBone>) -> Option<PoseResult> {
        let start = bones_out.len();
        let bone_offset = u32::try_from(start).ok()?;
        bones_out.reserve(MAX_BONES);
        let mut res = NativePoseResult::default();
        let ok = unsafe {
            wgt_eval_pose(
                self.0,
                entity.0,
                bones_out
                    .spare_capacity_mut()
                    .as_mut_ptr()
                    .cast::<GpuBone>(),
                MAX_BONES as u32,
                &mut res,
            )
        };
        if ok == 0 || res.bone_count as usize > MAX_BONES {
            return None;
        }
        let end = start
            .checked_add(res.bone_count as usize)
            .filter(|&e| u32::try_from(e).is_ok())?;
        // SAFETY: `wgt_eval_pose` succeeded and wrote `res.bone_count <= MAX_BONES`
        // initialized `GpuBone` elements into the reserved spare capacity.
        unsafe {
            bones_out.set_len(end);
        }
        Some(PoseResult {
            bone_offset,
            bone_count: res.bone_count,
            has_active_morphs: res.has_active_morphs != 0,
            load_scale: res.load_scale,
            radius: res.radius,
            local_bounds: Bounds(res.mins, res.maxs),
        })
    }
    /// Evaluates an entity's bone palette and (only when `!morph_slots.is_empty()`) its
    /// compact model-local morph weights, appending directly into caller-owned buffers with
    /// zero temporary allocations.
    pub fn eval_pose_ex_into(
        self,
        entity: Entity<'_>,
        bones_out: &mut Vec<GpuBone>,
        morph_slots: &[u16],
        morph_weights_out: &mut Vec<f32>,
    ) -> Result<PoseEvalEx, &'static str> {
        let bone_start = bones_out.len();
        let bone_offset = u32::try_from(bone_start).map_err(|_| "bone buffer offset overflow")?;
        let query_morphs = !morph_slots.is_empty();
        let morph_start = morph_weights_out.len();
        let (morph_indices_ptr, num_morph_indices, morph_weights_ptr) = if query_morphs {
            let count =
                i32::try_from(morph_slots.len()).map_err(|_| "morph slot count overflow")?;
            let _ = morph_start
                .checked_add(morph_slots.len())
                .filter(|&end| end < u32::MAX as usize)
                .ok_or("morph weight buffer overflow")?;
            morph_weights_out.reserve(morph_slots.len());
            (
                morph_slots.as_ptr(),
                count,
                morph_weights_out
                    .spare_capacity_mut()
                    .as_mut_ptr()
                    .cast::<f32>(),
            )
        } else {
            (ptr::null(), 0, ptr::null_mut())
        };

        bones_out.reserve(MAX_BONES);
        let bones_ptr = bones_out
            .spare_capacity_mut()
            .as_mut_ptr()
            .cast::<GpuBone>();

        let mut res = NativePoseResult::default();
        let mut has_active_morphs: i32 = 0;
        let ok = unsafe {
            wgt_eval_pose_ex(
                self.0,
                entity.0,
                bones_ptr,
                MAX_BONES as u32,
                &mut res,
                i32::from(query_morphs),
                morph_indices_ptr,
                num_morph_indices,
                morph_weights_ptr,
                &mut has_active_morphs,
            )
        };
        if ok == 0 || res.bone_count as usize > MAX_BONES {
            return Err("pose evaluation failed");
        }
        let bone_end = bone_start
            .checked_add(res.bone_count as usize)
            .filter(|&end| u32::try_from(end).is_ok())
            .ok_or("bone buffer overflow")?;
        // SAFETY: `wgt_eval_pose_ex` succeeded and wrote `res.bone_count <= MAX_BONES`
        // initialized `GpuBone` elements into `bones_out`'s reserved spare capacity.
        unsafe {
            bones_out.set_len(bone_end);
        }

        let morph_offset = if query_morphs && has_active_morphs != 0 {
            let offset = morph_start as u32;
            // SAFETY: `wgt_eval_pose_ex` succeeded with `query_morphs != 0` and active morphs,
            // writing all `morph_slots.len()` initialized `f32` weights into `morph_weights_out`'s
            // reserved spare capacity.
            unsafe {
                morph_weights_out.set_len(morph_start + morph_slots.len());
            }
            Some(offset)
        } else {
            None
        };

        Ok(PoseEvalEx {
            bone_offset,
            bone_count: res.bone_count,
            morph_offset,
            load_scale: res.load_scale,
            radius: res.radius,
            bounds: Bounds(res.mins, res.maxs),
        })
    }
    fn geometry(
        self,
        t: Tiki,
        fill: impl FnOnce(&mut Output) -> i32,
        mut shader: impl FnMut(&str) -> i32,
    ) -> Result<Batch, &'static str> {
        let mut cap = Counts::default();
        if unsafe { wgt_measure(self.0, t.as_ptr(), &mut cap) } == 0 {
            return Err("invalid TIKI mesh");
        }
        fn buffer<T: Clone + Default>(n: u32) -> Result<Vec<T>, &'static str> {
            let mut v = Vec::new();
            v.try_reserve_exact(n as usize)
                .map_err(|_| "TIKI allocation failed")?;
            v.resize(n as usize, T::default());
            Ok(v)
        }
        let mut vertices: Vec<Vertex> = buffer(cap.vertices)?;
        let mut indices: Vec<u32> = buffer(cap.indices)?;
        let mut passes: Vec<NativeSurface> = buffer(cap.surfaces)?;
        let mut out = Output {
            vertices: vertices.as_mut_ptr(),
            indices: indices.as_mut_ptr(),
            surfaces: passes.as_mut_ptr(),
            capacity: cap,
            used: Counts::default(),
        };
        if fill(&mut out) == 0 {
            return Err("invalid TIKI pose, colors or surface data");
        }
        vertices.truncate(out.used.vertices as usize);
        indices.truncate(out.used.indices as usize);
        let mut surfaces = Vec::new();
        for pass in passes.into_iter().take(out.used.surfaces as usize) {
            let range = pass.first
                ..pass
                    .first
                    .checked_add(pass.count)
                    .ok_or("TIKI surface range overflow")?;
            let mut bounds = Bounds([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
            for &index in indices
                .get(range.start as usize..range.end as usize)
                .ok_or("invalid TIKI surface range")?
            {
                let xyz = vertices
                    .get(index as usize)
                    .ok_or("invalid TIKI surface index")?
                    .xyz;
                for (i, x) in xyz.into_iter().enumerate() {
                    bounds.0[i] = bounds.0[i].min(x);
                    bounds.1[i] = bounds.1[i].max(x);
                }
            }
            let handle = if pass.shader.is_null() {
                pass.override_handle
            } else {
                shader(&unsafe { CStr::from_ptr(pass.shader) }.to_string_lossy())
            };
            surfaces.push(Surface {
                indices: range,
                shader: handle,
                bounds,
            });
        }
        Ok(Batch {
            vertices,
            indices,
            surfaces,
        })
    }
}

/// Live refEntity_t passed by the game. The C pose API borrows its controller
/// arrays until the pose is consumed, so draw-queue entries should own Batch.
#[derive(Clone, Copy)]
pub struct Entity<'a>(&'a refEntity_t);
impl<'a> Entity<'a> {
    /// # Safety
    /// tiki and any non-null bone_tag / bone_quat arrays must be live engine
    /// objects for the duration of evaluation. Never wrap a deferred shallow copy.
    pub unsafe fn from_engine(e: &'a refEntity_t) -> Self {
        Self(e)
    }
}

pub enum ModelName<'a> {
    Tiki,
    Sprite(&'a str),
    Inline(usize),
}
impl<'a> ModelName<'a> {
    pub fn parse(name: &'a str) -> Option<Self> {
        if name.len() >= 128 || name.contains('\0') {
            return None;
        }
        if let Some(s) = name.strip_prefix('*') {
            return s.parse().ok().filter(|i| *i > 0).map(Self::Inline);
        }
        let (stem, ext) = name.rsplit_once('.')?;
        if stem.is_empty() {
            return None;
        }
        if ext.eq_ignore_ascii_case("tik") {
            Some(Self::Tiki)
        } else if ext.eq_ignore_ascii_case("spr") {
            Some(Self::Sprite(stem))
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Registration {
    Client,
    Server,
    Effect,
}
struct Entry {
    name: CString,
    tiki: Option<Tiki>,
    server_only: bool,
}
#[derive(Default)]
pub struct ModelRegistry {
    entries: HashMap<i32, Entry>,
    by_name: HashMap<String, i32>,
    next_tiki: i32,
}
/// Invoke after releasing renderer state: client init commands may reenter registration.
pub struct Registered {
    pub handle: i32,
    pub init: Option<Tiki>,
}
impl Registered {
    pub fn initialize(&self, engine: Engine<'_>) {
        if let (Some(t), Some(init)) = (self.init, engine.0.CG_ProcessInitCommands) {
            unsafe { init(t.as_ptr(), ptr::null_mut()) };
        }
    }
    pub fn spawn_effect(&self, engine: Engine<'_>, origin: V3, axis: Option<[V3; 3]>) {
        if let (Some(t), Some(init)) = (self.init, engine.0.CG_ProcessInitCommands) {
            let mut e: refEntity_t = unsafe { std::mem::zeroed() };
            e.hModel = self.handle;
            e.tiki = t.as_ptr();
            e.scale = 1.;
            e.origin = origin;
            e.shaderRGBA = [255; 4];
            e.axis = axis.unwrap_or([[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]]);
            unsafe { init(t.as_ptr(), &mut e) };
        }
    }
}

impl ModelRegistry {
    /// The existing scene resolver supplies sprite shader handles and validates
    /// inline BSP indices. Their current handle namespaces are preserved.
    pub fn register(
        &mut self,
        engine: Engine<'_>,
        name: &str,
        how: Registration,
        other: impl FnOnce(ModelName<'_>) -> Option<i32>,
    ) -> Option<Registered> {
        let kind = ModelName::parse(name)?;
        let key = name.to_ascii_lowercase();
        if let Some(e) = self
            .by_name
            .get(&key)
            .and_then(|h| self.entries.get_mut(h).map(|e| (*h, e)))
        {
            let (handle, entry) = e;
            entry.server_only &= how == Registration::Server;
            return Some(Registered {
                handle,
                init: entry.tiki.filter(|_| how == Registration::Effect),
            });
        }
        let name = CString::new(name).ok()?;
        let (handle, tiki) = match kind {
            ModelName::Tiki => {
                // Low handles are inline BSP models. Sprites use bit 30.
                if self.next_tiki >= (1 << 29) {
                    return None;
                }
                let t = engine.register(&name, how != Registration::Server)?;
                let h = (1 << 29) + self.next_tiki;
                self.next_tiki += 1;
                (h, Some(t))
            }
            kind => (other(kind).filter(|&h| h > 0)?, None),
        };
        self.entries.entry(handle).or_insert(Entry {
            name,
            tiki,
            server_only: how == Registration::Server,
        });
        self.by_name.insert(key, handle);
        Some(Registered { handle, init: tiki })
    }
    pub fn lookup_existing(&mut self, name: &str, how: Registration) -> Option<Registered> {
        let key = name.to_ascii_lowercase();
        let handle = *self.by_name.get(&key)?;
        let entry = self.entries.get_mut(&handle)?;
        entry.server_only &= how == Registration::Server;
        Some(Registered {
            handle,
            init: entry.tiki.filter(|_| how == Registration::Effect),
        })
    }
    pub fn insert_tiki(&mut self, name: &str, tiki: Tiki, how: Registration) -> Option<Registered> {
        if let Some(existing) = self.lookup_existing(name, how) {
            return Some(existing);
        }
        if self.next_tiki >= (1 << 29) {
            return None;
        }
        let key = name.to_ascii_lowercase();
        let cname = CString::new(name).ok()?;
        let handle = (1 << 29) + self.next_tiki;
        self.next_tiki += 1;
        self.entries.insert(
            handle,
            Entry {
                name: cname,
                tiki: Some(tiki),
                server_only: how == Registration::Server,
            },
        );
        self.by_name.insert(key, handle);
        Some(Registered {
            handle,
            init: Some(tiki),
        })
    }
    pub fn tiki(&self, handle: i32) -> Option<Tiki> {
        self.entries.get(&handle)?.tiki
    }
    pub fn name(&self, handle: i32) -> &CStr {
        self.entries.get(&handle).map_or(c"", |e| e.name.as_c_str())
    }
    /// Run CG_EndTiki on returned tokens outside renderer state borrowing.
    pub fn unregister_server(&mut self, handle: i32) -> Option<Tiki> {
        if !self.entries.get(&handle)?.server_only {
            return None;
        }
        self.by_name.retain(|_, h| *h != handle);
        self.entries.remove(&handle)?.tiki
    }
    pub fn clear(&mut self) -> Vec<Tiki> {
        std::mem::take(self)
            .entries
            .into_values()
            .filter_map(|e| e.tiki)
            .collect()
    }
}

pub struct Placement<'a> {
    pub model: CString,
    pub origin: V3,
    pub angles: V3,
    pub scale: f32,
    pub colors: Option<&'a [u8]>,
}
pub struct StaticModels<'a> {
    pub placements: Vec<Placement<'a>>,
    /// BSP leaf firstStaticModel / numStaticModels index into this list.
    pub references: Vec<u16>,
}

/// Owned static model placements detached from the borrowed BSP file buffer,
/// copying only the compact RGB vertex-color lump so the full BSP can be freed
/// before TIKI/texture VFS allocations begin.
pub struct OwnedPlacement {
    pub model: CString,
    pub origin: V3,
    pub angles: V3,
    pub scale: f32,
    pub color_range: Option<Range<usize>>,
}
pub struct StaticModelsOwned {
    pub colors_lump: Vec<u8>,
    pub placements: Vec<OwnedPlacement>,
    pub references: Vec<u16>,
}
impl StaticModelsOwned {
    pub fn parse(bsp: &[u8]) -> Result<Self, &'static str> {
        let parsed = StaticModels::parse(bsp)?;
        if parsed.placements.is_empty() {
            return Ok(Self {
                colors_lump: Vec::new(),
                placements: Vec::new(),
                references: parsed.references,
            });
        }
        let mut colors_lump = Vec::new();
        let mut placements = Vec::with_capacity(parsed.placements.len());
        for p in parsed.placements {
            let color_range = p.colors.map(|slice| {
                let start = colors_lump.len();
                colors_lump.extend_from_slice(slice);
                start..colors_lump.len()
            });
            placements.push(OwnedPlacement {
                model: p.model,
                origin: p.origin,
                angles: p.angles,
                scale: p.scale,
                color_range,
            });
        }
        Ok(Self {
            colors_lump,
            placements,
            references: parsed.references,
        })
    }
    pub fn color_slice(&self, range: &Option<Range<usize>>) -> Option<&[u8]> {
        range.as_ref().map(|r| &self.colors_lump[r.clone()])
    }
}

pub struct RawSurface {
    pub indices: Range<u32>,
    pub bounds: Bounds,
    pub shader_name: Option<String>,
    pub override_handle: i32,
}

pub struct RawBatch {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub bounds: Bounds,
    pub surfaces: Vec<RawSurface>,
}
impl<'a> StaticModels<'a> {
    pub fn parse(bsp: &'a [u8]) -> Result<Self, &'static str> {
        const HEADER: usize = 12 + 28 * 8;
        const STRIDE: usize = 164; // qfiles.h cStaticModel_t
        if bsp.len() < HEADER || !matches!(&bsp[..4], b"2015" | b"EALA") {
            return Err("invalid BSP header");
        }
        let word = |b: &[u8], at| i32::from_le_bytes(b[at..at + 4].try_into().unwrap());
        let version = word(bsp, 4);
        if !(17..=21).contains(&version) {
            return Err("unsupported BSP version");
        }
        // R_LoadWorldMapFile skips static lumps altogether for the beta format.
        if version == 17 {
            return Ok(Self {
                placements: vec![],
                references: vec![],
            });
        }
        let lump = |slot: usize, stride: usize| -> Result<&'a [u8], &'static str> {
            let at = 12 + 8 * (slot + usize::from(version <= 18 && slot > 12));
            let len =
                usize::try_from(word(bsp, at + 4)).map_err(|_| "negative static lump length")?;
            if len == 0 {
                return Ok(&[]);
            }
            let start =
                usize::try_from(word(bsp, at)).map_err(|_| "negative static lump offset")?;
            if start < HEADER || !len.is_multiple_of(stride) {
                return Err("invalid static lump layout");
            }
            bsp.get(start..start.checked_add(len).ok_or("static lump overflow")?)
                .ok_or("truncated static lump")
        };
        let colors = lump(24, 3)?;
        let mut placements = Vec::new();
        for record in lump(25, STRIDE)?.as_chunks::<STRIDE>().0 {
            let name = record[..128].split(|&c| c == 0).next().unwrap();
            let path = std::str::from_utf8(name).map_err(|_| "invalid static model name")?;
            let path = path.replace('\\', "/");
            let parts: Vec<_> = path.split('/').filter(|s| !s.is_empty()).collect();
            if parts.is_empty() {
                return Err("empty static model name");
            }
            let mut path = parts.join("/");
            if !parts[0].eq_ignore_ascii_case("models") {
                path.insert_str(0, "models/");
            }
            let model = CString::new(path).map_err(|_| "invalid static model path")?;
            let f = |i: usize| f32::from_bits(word(record, 128 + 4 * i) as u32);
            let origin = [f(0), f(1), f(2)];
            let angles = [f(3), f(4), f(5)];
            let scale = f(6);
            if !origin
                .iter()
                .chain(&angles)
                .chain([&scale])
                .all(|v| v.is_finite())
            {
                return Err("nonfinite static placement");
            }
            let start =
                usize::try_from(word(record, 156)).map_err(|_| "negative prop color offset")?;
            let count =
                usize::try_from(word(record, 160)).map_err(|_| "negative prop color count")?;
            let slice = if colors.is_empty() {
                None
            } else {
                let end = count
                    .checked_mul(3)
                    .and_then(|n| start.checked_add(n))
                    .ok_or("prop color overflow")?;
                if start % 3 != 0 {
                    return Err("unaligned prop color offset");
                }
                Some(colors.get(start..end).ok_or("prop colors outside lump")?)
            };
            placements.push(Placement {
                model,
                origin,
                angles,
                scale,
                colors: slice,
            });
        }
        let mut references = Vec::new();
        for bytes in lump(26, 2)?.as_chunks::<2>().0 {
            let i = u16::from_le_bytes(*bytes);
            if usize::from(i) >= placements.len() {
                return Err("invalid static model reference");
            }
            references.push(i);
        }
        Ok(Self {
            placements,
            references,
        })
    }
}

/// Column-major 4x4 world matrix from an entity's origin, basis axes, and uniform scale.
pub fn entity_matrix(origin: V3, axis: [V3; 3], scale: f32) -> Matrix {
    [
        [
            axis[0][0] * scale,
            axis[0][1] * scale,
            axis[0][2] * scale,
            0.,
        ],
        [
            axis[1][0] * scale,
            axis[1][1] * scale,
            axis[1][2] * scale,
            0.,
        ],
        [
            axis[2][0] * scale,
            axis[2][1] * scale,
            axis[2][2] * scale,
            0.,
        ],
        [origin[0], origin[1], origin[2], 1.],
    ]
}

/// Column-major 4x4 world matrix for a BSP static prop placement, matching C `wgt_bake`
/// (`AngleVectorsLeft` + uniform scale + translation).
pub fn placement_matrix(origin: V3, angles: V3, scale: f32) -> Matrix {
    let rad = std::f32::consts::PI / 180.;
    let (sp, cp) = (angles[0] * rad).sin_cos();
    let (sy, cy) = (angles[1] * rad).sin_cos();
    let (sr, cr) = (angles[2] * rad).sin_cos();
    let axis = [
        [cp * cy, cp * sy, -sp],
        [sr * sp * cy - cr * sy, sr * sp * sy + cr * cy, sr * cp],
        [cr * sp * cy + sr * sy, cr * sp * sy - sr * cy, cr * cp],
    ];
    entity_matrix(origin, axis, scale)
}

/// Transforms a local-space AABB by a column-major affine 4x4 matrix into a conservative world AABB.
pub fn transform_bounds(local: Bounds, m: Matrix) -> Bounds {
    if local.0[0] > local.1[0] || local.0[1] > local.1[1] || local.0[2] > local.1[2] {
        return local;
    }
    let mut out = Bounds([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
    for mask in 0..8 {
        let p = [
            if mask & 1 == 0 {
                local.0[0]
            } else {
                local.1[0]
            },
            if mask & 2 == 0 {
                local.0[1]
            } else {
                local.1[1]
            },
            if mask & 4 == 0 {
                local.0[2]
            } else {
                local.1[2]
            },
        ];
        for (i, (min, max)) in out.0.iter_mut().zip(&mut out.1).enumerate() {
            let v = m[0][i] * p[0] + m[1][i] * p[1] + m[2][i] * p[2] + m[3][i];
            *min = min.min(v);
            *max = max.max(v);
        }
    }
    out
}

/// Map-wide table of packed RGBA8 baked vertex colors for instanced static props.
/// Indexed on GPU as `prop_colors[color_offset + vertex_index]`.
#[derive(Default, Clone)]
pub struct BakedColorTable {
    pub colors: Vec<u32>,
}
impl BakedColorTable {
    /// Sentinel offset indicating no baked color table entry (use vertex buffer color).
    pub const NONE: u32 = u32::MAX;

    #[cfg(test)]
    pub fn new() -> Self {
        Self::default()
    }
    pub fn as_slice(&self) -> &[u32] {
        &self.colors
    }
    /// Appends packed RGBA8 colors for one placement's `expected_vertices` vertices.
    /// `shift` transforms each raw `[r, g, b]` triple (e.g. `color_shift_lighting_bytes`).
    pub fn push_rgb(
        &mut self,
        rgb: &[u8],
        expected_vertices: usize,
        shift: impl Fn([u8; 3]) -> [u8; 3],
    ) -> Result<u32, &'static str> {
        let needed = expected_vertices
            .checked_mul(3)
            .ok_or("prop color byte count overflow")?;
        if !rgb.len().is_multiple_of(3) || rgb.len() < needed {
            return Err("truncated static prop RGB slice");
        }
        let offset = u32::try_from(self.colors.len()).map_err(|_| "baked color table overflow")?;
        let end = self
            .colors
            .len()
            .checked_add(expected_vertices)
            .ok_or("baked color table overflow")?;
        if end >= u32::MAX as usize {
            return Err("baked color table exceeds u32");
        }
        self.colors.reserve(expected_vertices);
        for chunk in rgb[..needed].as_chunks::<3>().0 {
            let [r, g, b] = shift(*chunk);
            self.colors.push(u32::from_le_bytes([r, g, b, 255]));
        }
        Ok(offset)
    }
    #[allow(dead_code)]
    pub fn push_optional(
        &mut self,
        rgb: Option<&[u8]>,
        expected_vertices: usize,
        shift: impl Fn([u8; 3]) -> [u8; 3],
    ) -> Result<u32, &'static str> {
        match rgb {
            Some(bytes) => self.push_rgb(bytes, expected_vertices, shift),
            None => Ok(Self::NONE),
        }
    }
    /// Parallel batch shift & pack of baked static prop vertex colors across CPU cores.
    /// Each input entry is `(rgb_slice_opt, expected_vertices)`. Returns a table and
    /// per-entry `Result<u32, &'static str>` offsets matching `push_optional` semantics.
    pub fn build_parallel(
        entries: &[(Option<&[u8]>, usize)],
        shift: impl Fn([u8; 3]) -> [u8; 3] + Sync,
    ) -> (Self, Vec<Result<u32, &'static str>>) {
        let mut results = Vec::with_capacity(entries.len());
        let mut jobs: Vec<(&[u8], usize, usize)> = Vec::new();
        let mut total = 0usize;
        for &(rgb_opt, expected_vertices) in entries {
            let Some(rgb) = rgb_opt else {
                results.push(Ok(Self::NONE));
                continue;
            };
            let Some(needed) = expected_vertices.checked_mul(3) else {
                results.push(Err("prop color byte count overflow"));
                continue;
            };
            if !rgb.len().is_multiple_of(3) || rgb.len() < needed {
                results.push(Err("truncated static prop RGB slice"));
                continue;
            }
            let Ok(offset) = u32::try_from(total) else {
                results.push(Err("baked color table overflow"));
                continue;
            };
            let Some(end) = total.checked_add(expected_vertices) else {
                results.push(Err("baked color table overflow"));
                continue;
            };
            if end >= u32::MAX as usize {
                results.push(Err("baked color table exceeds u32"));
                continue;
            }
            jobs.push((&rgb[..needed], total, expected_vertices));
            total = end;
            results.push(Ok(offset));
        }

        let mut colors = vec![0u32; total];
        if total >= 4096 && jobs.len() >= 4 {
            let shifted_chunks: Vec<(usize, Vec<u32>)> = jobs
                .par_iter()
                .map(|&(rgb, offset, count)| {
                    let mut out = Vec::with_capacity(count);
                    for chunk in rgb.as_chunks::<3>().0 {
                        let [r, g, b] = shift(*chunk);
                        out.push(u32::from_le_bytes([r, g, b, 255]));
                    }
                    (offset, out)
                })
                .collect();
            for (offset, chunk) in shifted_chunks {
                colors[offset..offset + chunk.len()].copy_from_slice(&chunk);
            }
        } else {
            for (rgb, offset, _) in jobs {
                for (dst, chunk) in colors[offset..].iter_mut().zip(rgb.as_chunks::<3>().0) {
                    let [r, g, b] = shift(*chunk);
                    *dst = u32::from_le_bytes([r, g, b, 255]);
                }
            }
        }
        (Self { colors }, results)
    }
}

/// Per-surface metadata for a cached static prop mesh.
#[derive(Clone, Debug, PartialEq)]
pub struct StaticSurface {
    /// Local index range into `StaticMesh::indices` (retained for per-mesh fallback).
    pub indices: Range<u32>,
    /// Rebased index range into `StaticMeshCache::mega_mesh()` (populated by `build_mega_mesh`).
    pub mega_indices: Range<u32>,
    pub bounds: Bounds,
    pub shader: i32,
}
impl From<Surface> for StaticSurface {
    fn from(s: Surface) -> Self {
        Self {
            indices: s.indices,
            mega_indices: 0..0,
            bounds: s.bounds,
            shader: s.shader,
        }
    }
}

/// Immutable local-space geometry baked once per unique static `.tik` model.
pub struct StaticMesh {
    pub gpu: Option<crate::world_gpu::Mesh>,
    /// CPU local-space vertices retained until `StaticMeshCache::drop_cpu_geometry` (for mega-mesh packing and cache serialization).
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub vertex_count: usize,
    /// Base vertex index of this mesh inside `StaticMeshCache::mega_mesh()`.
    pub vertex_base: u32,
    pub bounds: Bounds,
    pub surfaces: Vec<StaticSurface>,
}

struct PackedMegaMesh {
    vertices: Vec<Vertex>,
    indices: Vec<u32>,
    /// Per-mesh `(vertex_base, surface_mega_indices)` matching `meshes` order.
    offsets: Vec<(u32, Vec<Range<u32>>)>,
}

fn pack_mega_mesh(meshes: &[StaticMesh], max_buffer_size: u64) -> Option<PackedMegaMesh> {
    let mut total_verts: usize = 0;
    let mut total_indices: usize = 0;
    for mesh in meshes {
        if mesh.indices.is_empty() {
            if mesh.surfaces.iter().any(|s| !s.indices.is_empty()) {
                return None;
            }
            continue;
        }
        if mesh.vertices.is_empty() {
            return None;
        }
        let vert_len = mesh.vertices.len();
        let idx_len = mesh.indices.len();
        for surf in &mesh.surfaces {
            if surf.indices.start > surf.indices.end || surf.indices.end as usize > idx_len {
                return None;
            }
        }
        if mesh.indices.iter().any(|&i| (i as usize) >= vert_len) {
            return None;
        }
        total_verts = total_verts.checked_add(vert_len)?;
        total_indices = total_indices.checked_add(idx_len)?;
    }
    if total_verts == 0 || total_indices == 0 {
        return None;
    }
    u32::try_from(total_verts).ok()?;
    u32::try_from(total_indices).ok()?;
    let vb_bytes = (total_verts as u64).checked_mul(size_of::<Vertex>() as u64)?;
    let ib_bytes = (total_indices as u64).checked_mul(size_of::<u32>() as u64)?;
    if vb_bytes > max_buffer_size || ib_bytes > max_buffer_size {
        return None;
    }

    let mut vertices = Vec::with_capacity(total_verts);
    let mut indices = Vec::with_capacity(total_indices);
    let mut offsets = Vec::with_capacity(meshes.len());
    for mesh in meshes {
        if mesh.indices.is_empty() || mesh.vertices.is_empty() {
            offsets.push((0, vec![0..0; mesh.surfaces.len()]));
            continue;
        }
        let vertex_base = vertices.len() as u32;
        let index_base = indices.len() as u32;
        vertices.extend_from_slice(&mesh.vertices);
        indices.extend(mesh.indices.iter().map(|&i| vertex_base + i));
        let surf_ranges = mesh
            .surfaces
            .iter()
            .map(|surf| {
                if surf.indices.is_empty() {
                    0..0
                } else {
                    (index_base + surf.indices.start)..(index_base + surf.indices.end)
                }
            })
            .collect();
        offsets.push((vertex_base, surf_ranges));
    }
    Some(PackedMegaMesh {
        vertices,
        indices,
        offsets,
    })
}

/// Caches one local-space `StaticMesh` per unique `.tik` path so all BSP placements
/// of the same prop share a single immutable GPU mesh (optionally packed into one
/// map-wide mega-buffer via `build_mega_mesh`) and draw via GPU instancing.
#[derive(Default)]
pub struct StaticMeshCache {
    by_model: HashMap<String, Option<usize>>,
    meshes: Vec<StaticMesh>,
    mega_mesh: Option<crate::world_gpu::Mesh>,
}
impl StaticMeshCache {
    pub fn new() -> Self {
        Self::default()
    }
    #[allow(dead_code)]
    pub fn get_or_bake(
        &mut self,
        device: &wgpu::Device,
        engine: Engine<'_>,
        model: &CStr,
        shader: impl FnMut(&str) -> i32,
    ) -> Option<usize> {
        let key = model.to_string_lossy().to_ascii_lowercase();
        if let Some(&cached) = self.by_model.get(&key) {
            return cached;
        }
        let built = engine
            .register(model, false)
            .and_then(|t| engine.bake_local(t, shader).ok())
            .map(|batch| {
                let gpu = crate::world_gpu::Mesh::new(device, &batch.vertices, &batch.indices);
                let mut bounds = Bounds([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
                for s in &batch.surfaces {
                    for i in 0..3 {
                        bounds.0[i] = bounds.0[i].min(s.bounds.0[i]);
                        bounds.1[i] = bounds.1[i].max(s.bounds.1[i]);
                    }
                }
                let vertex_count = batch.vertices.len();
                let id = self.meshes.len();
                self.mega_mesh = None;
                self.meshes.push(StaticMesh {
                    gpu,
                    vertices: batch.vertices,
                    indices: batch.indices,
                    vertex_count,
                    vertex_base: 0,
                    bounds,
                    surfaces: batch.surfaces.into_iter().map(StaticSurface::from).collect(),
                });
                id
            });
        self.by_model.insert(key, built);
        built
    }
    pub fn push_prebuilt(&mut self, key: String, mesh: StaticMesh) -> usize {
        let id = self.meshes.len();
        self.mega_mesh = None;
        self.meshes.push(mesh);
        self.by_model.insert(key, Some(id));
        id
    }
    /// Packs all static meshes' CPU vertices and indices into a single GPU mega-buffer
    /// (`self.mega_mesh`), recording each mesh's `vertex_base` and each surface's `mega_indices`.
    ///
    /// If the combined buffers exceed `device.limits().max_buffer_size` (or upload fails),
    /// `self.mega_mesh` stays `None` and individual per-mesh `mesh.gpu` buffers are built for
    /// any mesh that does not already have one.
    pub fn build_mega_mesh(&mut self, device: &wgpu::Device) {
        let max_buf = device.limits().max_buffer_size;
        if let Some(packed) = pack_mega_mesh(&self.meshes, max_buf)
            && let Some(mega) =
                crate::world_gpu::Mesh::new(device, &packed.vertices, &packed.indices)
        {
            for (mesh, (vertex_base, surf_ranges)) in self.meshes.iter_mut().zip(packed.offsets) {
                mesh.vertex_base = vertex_base;
                mesh.gpu = None;
                for (surf, mega_range) in mesh.surfaces.iter_mut().zip(surf_ranges) {
                    surf.mega_indices = mega_range;
                }
            }
            self.mega_mesh = Some(mega);
            return;
        }
        self.mega_mesh = None;
        for mesh in &mut self.meshes {
            mesh.vertex_base = 0;
            for surf in &mut mesh.surfaces {
                surf.mega_indices = 0..0;
            }
            if mesh.gpu.is_none() && !mesh.vertices.is_empty() && !mesh.indices.is_empty() {
                mesh.gpu = crate::world_gpu::Mesh::new(device, &mesh.vertices, &mesh.indices);
            }
        }
    }
    pub fn mega_mesh(&self) -> Option<&crate::world_gpu::Mesh> {
        self.mega_mesh.as_ref()
    }
    pub fn get(&self, id: usize) -> Option<&StaticMesh> {
        self.meshes.get(id)
    }
    pub fn meshes(&self) -> &[StaticMesh] {
        &self.meshes
    }
    /// Drops CPU vertex/index copies after `build_mega_mesh` while keeping
    /// GPU buffers (`mega_mesh` and per-mesh fallbacks), `vertex_base`, `mega_indices`, and metadata.
    pub fn drop_cpu_geometry(&mut self) {
        for m in &mut self.meshes {
            m.vertices = Vec::new();
            m.indices = Vec::new();
        }
    }
}

#[derive(Clone, Debug)]
pub struct SkinnedSurface {
    pub indices: Range<u32>,
    pub num_skins: i32,
    pub default_flags: i32,
    pub shaders: [i32; MAX_TIKI_SHADERS],
}

pub struct ExtractedSkinned {
    pub vertices: Vec<SkinnedVertex>,
    pub indices: Vec<u32>,
    pub surfaces: Vec<SkinnedSurface>,
    pub morph_deltas: Vec<GpuMorphDelta>,
    pub extra_weights: Vec<GpuExtraWeight>,
    pub morph_slots: Vec<u16>,
    #[allow(dead_code)]
    pub load_scale: f32,
    #[allow(dead_code)]
    pub bone_count: u32,
    pub all_gpu_skinnable: bool,
    pub has_any_morphs: bool,
    #[allow(dead_code)]
    pub has_extra_weights: bool,
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub struct PoseResult {
    pub bone_offset: u32,
    pub bone_count: u32,
    pub has_active_morphs: bool,
    pub load_scale: f32,
    pub radius: f32,
    pub local_bounds: Bounds,
}

/// Result of zero-allocation `Engine::eval_pose_ex_into`.
#[derive(Clone, Copy, Debug)]
pub struct PoseEvalEx {
    pub bone_offset: u32,
    pub bone_count: u32,
    /// Offset into the per-frame morph-weight storage buffer, or `None` when no active
    /// non-zero morphs are present for this entity on this frame.
    pub morph_offset: Option<u32>,
    pub load_scale: f32,
    pub radius: f32,
    pub bounds: Bounds,
}

const TIKI_SURF_SKIN2: i32 = 1 << 1;
const TIKI_SURF_SKIN3: i32 = (1 << 0) | (1 << 1);
const TIKI_SURF_NODRAW: i32 = 1 << 2;
const TIKI_SURF_CROSSFADE: i32 = 1 << 6;
const RF_CUSTOMSHADERPASS: i32 = 1 << 16;

const MAX_SPAN_ENTRIES: usize = 1 << 24;

/// Validates and rebases a newly extracted mesh's `morph_span` and `extra_weight_span` fields
/// from local indices into the shared `SkinnedMeshCache` pool.
///
/// Checks both the 24-bit span encoding limit (`pool_len + local_len < 1 << 24`) and
/// `max_storage_bytes`. Leaves `vertices` completely unmodified if any check fails.
fn try_rebase_skinned_spans(
    vertices: &mut [SkinnedVertex],
    pool_morph_len: usize,
    local_morph_len: usize,
    pool_extra_len: usize,
    local_extra_len: usize,
    max_storage_bytes: u64,
) -> bool {
    let morph_ok = local_morph_len == 0
        || pool_morph_len.checked_add(local_morph_len).is_some_and(|end| {
            end < MAX_SPAN_ENTRIES
                && (end as u64)
                    .checked_mul(size_of::<GpuMorphDelta>() as u64)
                    .is_some_and(|bytes| bytes <= max_storage_bytes)
        });
    let extra_ok = local_extra_len == 0
        || pool_extra_len.checked_add(local_extra_len).is_some_and(|end| {
            end < MAX_SPAN_ENTRIES
                && (end as u64)
                    .checked_mul(size_of::<GpuExtraWeight>() as u64)
                    .is_some_and(|bytes| bytes <= max_storage_bytes)
        });
    if !morph_ok || !extra_ok {
        return false;
    }

    let morph_base = if local_morph_len > 0 {
        pool_morph_len as u32
    } else {
        0
    };
    let extra_base = if local_extra_len > 0 {
        pool_extra_len as u32
    } else {
        0
    };
    const MAX_START: u32 = (MAX_SPAN_ENTRIES - 1) as u32;

    // Validate all vertex spans before mutating so overflow leaves `vertices` untouched.
    for v in vertices.iter() {
        let m_count = v.morph_span & 0xFF;
        if m_count > 0 {
            let m_start = v.morph_span >> 8;
            if (m_start as usize)
                .checked_add(m_count as usize)
                .is_none_or(|end| end > local_morph_len)
                || m_start.checked_add(morph_base).is_none_or(|s| s > MAX_START)
            {
                return false;
            }
        }
        let e_count = v.extra_weight_span & 0xFF;
        if e_count > 0 {
            let e_start = v.extra_weight_span >> 8;
            if (e_start as usize)
                .checked_add(e_count as usize)
                .is_none_or(|end| end > local_extra_len)
                || e_start.checked_add(extra_base).is_none_or(|s| s > MAX_START)
            {
                return false;
            }
        }
    }

    if morph_base == 0 && extra_base == 0 {
        return true;
    }

    for v in vertices.iter_mut() {
        let m_count = v.morph_span & 0xFF;
        if m_count > 0 {
            let m_start = (v.morph_span >> 8) + morph_base;
            v.morph_span = (m_start << 8) | m_count;
        }
        let e_count = v.extra_weight_span & 0xFF;
        if e_count > 0 {
            let e_start = (v.extra_weight_span >> 8) + extra_base;
            v.extra_weight_span = (e_start << 8) | e_count;
        }
    }
    true
}

/// Immutable per-TIKI GPU-skinning mesh and surface pass table.
pub struct SkinnedMesh {
    pub gpu: Option<crate::world_gpu::SkinnedMeshGpu>,
    pub surfaces: Vec<SkinnedSurface>,
    /// Compact global-morph-index table (`morph_slots[local_slot] = global_skel_morph_index`).
    /// Empty whenever `!has_any_morphs`, allowing `eval_pose_ex_into` to skip morph queries.
    pub morph_slots: Vec<u16>,
    #[allow(dead_code)]
    pub load_scale: f32,
    #[allow(dead_code)]
    pub bone_count: u32,
    pub all_gpu_skinnable: bool,
    pub has_any_morphs: bool,
    #[allow(dead_code)]
    pub has_extra_weights: bool,
}
impl SkinnedMesh {
    /// Returns true if this mesh can be drawn via the full GPU skinning path
    /// (supporting both facial morph targets and >4 bone weights).
    pub fn can_gpu_skin_full(&self) -> bool {
        self.gpu.is_some() && self.all_gpu_skinnable
    }

    /// Legacy check for callers using `Engine::eval_pose` without GPU morph-weight upload.
    #[allow(dead_code)]
    pub fn can_gpu_skin(&self, pose: &PoseResult) -> bool {
        self.gpu.is_some()
            && self.all_gpu_skinnable
            && (!pose.has_active_morphs || !self.has_any_morphs)
    }

    /// Resolves visible `(index_range, shader_handle)` passes for an entity, matching
    /// `tiki_bridge.c` (`TIKI_SURF_NODRAW`, `TIKI_SURF_SKIN*`, `TIKI_SURF_CROSSFADE`,
    /// `customShader`, `RF_CUSTOMSHADERPASS`).
    pub fn resolve_passes(&self, entity: &refEntity_t, out: &mut Vec<(Range<u32>, i32)>) {
        out.clear();
        let custom_pass = entity.customShader != 0 && (entity.renderfx & RF_CUSTOMSHADERPASS) != 0;
        let base_skin = i64::from(entity.skinNum);
        let pick_shader = |surf: &SkinnedSurface, skin: i64| -> Option<i32> {
            if surf.num_skins == 0 {
                return Some(surf.shaders[0]);
            }
            if surf.num_skins < 0 || surf.num_skins as usize > MAX_TIKI_SHADERS {
                return None;
            }
            let idx = if skin >= 0 && skin < i64::from(surf.num_skins) {
                skin as usize
            } else {
                0
            };
            Some(surf.shaders[idx])
        };
        for (i, surf) in self.surfaces.iter().enumerate() {
            let flags = if i < entity.surfaces.len() {
                i32::from(entity.surfaces[i])
            } else {
                surf.default_flags
            };
            if (flags & TIKI_SURF_NODRAW) != 0 || surf.indices.is_empty() {
                continue;
            }
            if (flags & TIKI_SURF_CROSSFADE) != 0 && surf.num_skins > 1 {
                let s = base_skin + i64::from(flags & TIKI_SURF_SKIN2);
                if let Some(h) = pick_shader(surf, s) {
                    out.push((surf.indices.clone(), h));
                }
                if let Some(h) = pick_shader(surf, s + 1) {
                    out.push((surf.indices.clone(), h));
                }
            } else {
                let h = if !custom_pass && entity.customShader != 0 {
                    Some(entity.customShader)
                } else {
                    pick_shader(surf, base_skin + i64::from(flags & TIKI_SURF_SKIN3))
                };
                if let Some(h) = h {
                    out.push((surf.indices.clone(), h));
                }
            }
            if custom_pass {
                out.push((surf.indices.clone(), entity.customShader));
            }
        }
    }
}

/// Caches one immutable `SkinnedMesh` per live `Tiki` pointer (cleared on `FreeModels`)
/// alongside the shared GPU pool of morph target deltas and >4-bone overflow weights.
#[derive(Default)]
pub struct SkinnedMeshCache {
    entries: HashMap<usize, Option<SkinnedMesh>>,
    pool_morph_deltas: Vec<GpuMorphDelta>,
    pool_extra_weights: Vec<GpuExtraWeight>,
    pool_dirty: bool,
    aux_gpu: Option<crate::world_gpu::SkinnedAuxGpu>,
}
impl SkinnedMeshCache {
    pub fn new() -> Self {
        Self::default()
    }
    fn extract_and_pool(
        &mut self,
        device: &wgpu::Device,
        engine: Engine<'_>,
        tiki: Tiki,
        shader: impl FnMut(&str) -> i32,
    ) -> Option<SkinnedMesh> {
        let mut extracted = engine.extract_skinned(tiki, shader).ok()?;
        let mut all_gpu_skinnable = extracted.all_gpu_skinnable;
        let gpu = if all_gpu_skinnable {
            let limits = device.limits();
            let max_storage = limits
                .max_buffer_size
                .min(u64::from(limits.max_storage_buffer_binding_size));
            let local_morphs = extracted.morph_deltas.len();
            let local_extras = extracted.extra_weights.len();
            if try_rebase_skinned_spans(
                &mut extracted.vertices,
                self.pool_morph_deltas.len(),
                local_morphs,
                self.pool_extra_weights.len(),
                local_extras,
                max_storage,
            ) {
                let gpu = crate::world_gpu::SkinnedMeshGpu::new(
                    device,
                    &extracted.vertices,
                    &extracted.indices,
                );
                if gpu.is_some() {
                    if local_morphs > 0 {
                        self.pool_morph_deltas
                            .extend_from_slice(&extracted.morph_deltas);
                        self.pool_dirty = true;
                    }
                    if local_extras > 0 {
                        self.pool_extra_weights
                            .extend_from_slice(&extracted.extra_weights);
                        self.pool_dirty = true;
                    }
                }
                gpu
            } else {
                all_gpu_skinnable = false;
                None
            }
        } else {
            None
        };

        Some(SkinnedMesh {
            gpu,
            surfaces: extracted.surfaces,
            morph_slots: extracted.morph_slots,
            load_scale: extracted.load_scale,
            bone_count: extracted.bone_count,
            all_gpu_skinnable,
            has_any_morphs: extracted.has_any_morphs,
            has_extra_weights: extracted.has_extra_weights,
        })
    }
    pub fn get_or_extract(
        &mut self,
        device: &wgpu::Device,
        engine: Engine<'_>,
        tiki: Tiki,
        shader: impl FnMut(&str) -> i32,
    ) -> Option<&SkinnedMesh> {
        let key = tiki.as_ptr() as usize;
        if !self.entries.contains_key(&key) {
            let built = self.extract_and_pool(device, engine, tiki, shader);
            self.entries.insert(key, built);
        }
        self.entries.get(&key).and_then(Option::as_ref)
    }
    /// Lazily uploads/recreates the shared `SkinnedAuxGpu` storage buffers only when newly
    /// cached models appended morph deltas or >4 bone weights. Steady-state frames do zero
    /// GPU uploads and return a cheap `Buffer` clone.
    pub fn aux_gpu(&mut self, device: &wgpu::Device) -> Option<crate::world_gpu::SkinnedAuxGpu> {
        if self.pool_dirty {
            self.aux_gpu =
                if self.pool_morph_deltas.is_empty() && self.pool_extra_weights.is_empty() {
                    None
                } else {
                    crate::world_gpu::SkinnedAuxGpu::new(
                        device,
                        &self.pool_morph_deltas,
                        &self.pool_extra_weights,
                    )
                };
            self.pool_dirty = false;
        }
        self.aux_gpu.clone()
    }
    pub fn remove(&mut self, tiki: Tiki) {
        self.entries.remove(&(tiki.as_ptr() as usize));
        invalidate_pose_cache();
    }
    pub fn clear(&mut self) {
        self.entries.clear();
        self.pool_morph_deltas.clear();
        self.pool_extra_weights.clear();
        self.pool_dirty = false;
        self.aux_gpu = None;
        invalidate_pose_cache();
    }
}

pub struct Surface {
    pub indices: Range<u32>,
    pub bounds: Bounds,
    pub shader: i32,
}
#[derive(Default)]
pub struct Batch {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub surfaces: Vec<Surface>,
}
impl Batch {
    /// Override every vertex color to fullbright `rgba` (for `RDF_NOWORLDMODEL` UI views).
    pub fn set_unlit_color(&mut self, rgba: [u8; 4]) {
        for v in &mut self.vertices {
            v.color = rgba;
        }
    }

    /// Append to world or per-view geometry. Returned ranges address the shared Mesh.
    pub fn append_to(
        mut self,
        vertices: &mut Vec<Vertex>,
        indices: &mut Vec<u32>,
    ) -> Result<Vec<Surface>, &'static str> {
        fn offset(existing: usize, extra: usize) -> Result<u32, &'static str> {
            existing
                .checked_add(extra)
                .and_then(|v| u32::try_from(v).ok())
                .ok_or("TIKI batch exceeds u32")?;
            Ok(existing as u32)
        }
        let base = offset(vertices.len(), self.vertices.len())?;
        let first = offset(indices.len(), self.indices.len())?;
        vertices.append(&mut self.vertices);
        indices.extend(self.indices.into_iter().map(|i| i + base));
        for s in &mut self.surfaces {
            s.indices = first + s.indices.start..first + s.indices.end;
        }
        Ok(self.surfaces)
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(version: i32) -> Vec<u8> {
        let mut bsp = vec![0; 12 + 28 * 8];
        bsp[..4].copy_from_slice(if version == 21 { b"EALA" } else { b"2015" });
        bsp[4..8].copy_from_slice(&version.to_le_bytes());
        let mut lump = |slot: usize, data: &[u8]| {
            let loc = 12 + 8 * (slot + usize::from(version <= 18 && slot > 12));
            let start = bsp.len() as i32;
            bsp[loc..loc + 4].copy_from_slice(&start.to_le_bytes());
            bsp[loc + 4..loc + 8].copy_from_slice(&(data.len() as i32).to_le_bytes());
            bsp.extend(data);
        };
        lump(24, &[3, 4, 5, 6, 7, 8]);
        let mut def = [0; 164];
        let name = b"static//test.tik";
        def[..name.len()].copy_from_slice(name);
        def[152..156].copy_from_slice(&2f32.to_le_bytes());
        def[156..160].copy_from_slice(&3i32.to_le_bytes());
        def[160..].copy_from_slice(&1i32.to_le_bytes());
        lump(25, &def);
        lump(26, &0u16.to_le_bytes());
        bsp
    }

    #[test]
    fn prop_color_byte_offsets_and_versioned_slots() {
        assert!(
            StaticModels::parse(&fixture(17))
                .unwrap()
                .placements
                .is_empty()
        );
        for version in [18, 19, 21] {
            let bsp = fixture(version);
            let s = StaticModels::parse(&bsp).unwrap();
            assert_eq!(s.references, [0]);
            let p = &s.placements[0];
            assert_eq!(p.model.as_c_str(), c"models/static/test.tik");
            assert_eq!(p.scale, 2.);
            assert_eq!(p.colors.unwrap(), [6, 7, 8]);
        }
    }

    #[test]
    fn rejects_truncated_or_misaligned_placement_colors_and_bad_leaf_references() {
        let bsp = fixture(19);
        let def = 12 + 28 * 8 + 6;
        for (first, count) in [(1i32, 1i32), (3, 2), (-3, 1), (3, -1)] {
            let mut bad = bsp.clone();
            bad[def + 156..def + 160].copy_from_slice(&first.to_le_bytes());
            bad[def + 160..def + 164].copy_from_slice(&count.to_le_bytes());
            assert!(StaticModels::parse(&bad).is_err());
        }
        let mut bad = bsp;
        bad[def + 164] = 1;
        assert!(StaticModels::parse(&bad).is_err());
    }

    #[test]
    fn placement_matrix_matches_angle_vectors_left_and_transforms_bounds() {
        let m = placement_matrix([10., 20., 30.], [0., 90., 0.], 2.);
        // Yaw +90 deg rotates +X -> +Y, +Y -> -X, +Z -> +Z, scaled by 2, translated by [10,20,30].
        let apply = |p: V3| -> V3 {
            [
                m[0][0] * p[0] + m[1][0] * p[1] + m[2][0] * p[2] + m[3][0],
                m[0][1] * p[0] + m[1][1] * p[1] + m[2][1] * p[2] + m[3][1],
                m[0][2] * p[0] + m[1][2] * p[1] + m[2][2] * p[2] + m[3][2],
            ]
        };
        let p = apply([1., 0., 0.]);
        assert!(
            (p[0] - 10.).abs() < 1e-5 && (p[1] - 22.).abs() < 1e-5 && (p[2] - 30.).abs() < 1e-5
        );
        let q = apply([0., 1., 0.]);
        assert!((q[0] - 8.).abs() < 1e-5 && (q[1] - 20.).abs() < 1e-5 && (q[2] - 30.).abs() < 1e-5);
        let b = transform_bounds(Bounds([-1., -2., 0.], [3., 4., 5.]), m);
        assert!((b.0[0] - 2.).abs() < 1e-4 && (b.1[0] - 14.).abs() < 1e-4);
        assert!((b.0[1] - 18.).abs() < 1e-4 && (b.1[1] - 26.).abs() < 1e-4);
        assert!((b.0[2] - 30.).abs() < 1e-4 && (b.1[2] - 40.).abs() < 1e-4);
    }

    #[test]
    fn baked_color_table_packs_shifted_rgb_and_validates_bounds() {
        let mut table = BakedColorTable::new();
        assert_eq!(
            table.push_optional(None, 4, |c| c).unwrap(),
            BakedColorTable::NONE
        );
        let off = table
            .push_rgb(&[10, 20, 30, 40, 50, 60], 2, |[r, g, b]| {
                [r * 2, g * 2, b * 2]
            })
            .unwrap();
        assert_eq!(off, 0);
        assert_eq!(
            table.as_slice(),
            &[
                u32::from_le_bytes([20, 40, 60, 255]),
                u32::from_le_bytes([80, 100, 120, 255]),
            ]
        );
        assert!(table.push_rgb(&[1, 2, 3], 2, |c| c).is_err());
        assert!(table.push_rgb(&[1, 2], 0, |c| c).is_err());
    }

    #[test]
    fn parallel_baked_color_table_matches_serial_push_optional() {
        let shift = |[r, g, b]: [u8; 3]| {
            [
                r.saturating_mul(2),
                g.saturating_mul(2),
                b.saturating_mul(2),
            ]
        };
        let chunks: Vec<Vec<u8>> = (0..12)
            .map(|i| {
                (0..1500)
                    .map(|j| ((i * 37 + j * 13) & 0x7f) as u8)
                    .collect()
            })
            .collect();
        let entries: Vec<(Option<&[u8]>, usize)> = vec![
            (None, 10),
            (Some(&chunks[0]), 500),
            (Some(&chunks[1]), 500),
            (Some(&[1, 2, 3]), 5), // truncated -> Err
            (Some(&chunks[2]), 500),
            (Some(&chunks[3]), 500),
            (Some(&chunks[4]), 500),
            (Some(&chunks[5]), 500),
            (Some(&chunks[6]), 500),
            (Some(&chunks[7]), 500),
            (Some(&chunks[8]), 500),
            (Some(&chunks[9]), 500),
        ];

        let mut serial = BakedColorTable::new();
        let serial_res: Vec<_> = entries
            .iter()
            .map(|&(rgb, n)| serial.push_optional(rgb, n, shift))
            .collect();

        let (parallel, parallel_res) = BakedColorTable::build_parallel(&entries, shift);
        assert_eq!(parallel_res, serial_res);
        assert_eq!(parallel.as_slice(), serial.as_slice());
    }

    #[test]
    fn skinned_vertex_and_aux_abi_layouts() {
        assert_eq!(size_of::<GpuMorphDelta>(), 16);
        assert_eq!(size_of::<GpuExtraWeight>(), 32);
        assert_eq!(size_of::<SkinnedVertex>(), 108);
        assert_eq!(std::mem::offset_of!(SkinnedVertex, morph_span), 100);
        assert_eq!(std::mem::offset_of!(SkinnedVertex, extra_weight_span), 104);

        let v = SkinnedVertex {
            offsets: [[1., 2., 3., 1.], [0.; 4], [0.; 4], [0.; 4]],
            bones: [5, 5, 5, 5],
            normal: [0., 0., 1.],
            uv: [0.25, 0.75],
            morph_span: (12 << 8) | 3,
            extra_weight_span: (7 << 8) | 2,
        };
        let bytes = bytemuck::bytes_of(&v);
        assert_eq!(bytes.len(), 108);
        assert_eq!(
            u32::from_le_bytes(bytes[100..104].try_into().unwrap()),
            (12 << 8) | 3
        );
        assert_eq!(
            u32::from_le_bytes(bytes[104..108].try_into().unwrap()),
            (7 << 8) | 2
        );

        let md = GpuMorphDelta {
            offset: [1., -2., 3.],
            slot: 9,
        };
        assert_eq!(bytemuck::bytes_of(&md).len(), 16);
        let ew = GpuExtraWeight {
            offset: [0.5, 0.25, -0.5],
            weight: 0.2,
            bone: 14,
            pad: [0; 3],
        };
        assert_eq!(bytemuck::bytes_of(&ew).len(), 32);
    }

    #[test]
    fn skinned_aux_span_rebasing_and_overflow_fallback() {
        let pack = |base: u32, count: u32| (base << 8) | count;
        let make_verts = || {
            vec![
                SkinnedVertex {
                    morph_span: pack(0, 2),
                    extra_weight_span: 0,
                    ..Default::default()
                },
                SkinnedVertex {
                    morph_span: 0,
                    extra_weight_span: pack(0, 3),
                    ..Default::default()
                },
                SkinnedVertex {
                    morph_span: pack(2, 1),
                    extra_weight_span: pack(3, 2),
                    ..Default::default()
                },
            ]
        };

        // Base 0: spans validate and remain unchanged.
        let mut verts = make_verts();
        assert!(try_rebase_skinned_spans(&mut verts, 0, 3, 0, 5, u64::MAX));
        assert_eq!(verts[0].morph_span, pack(0, 2));
        assert_eq!(verts[1].morph_span, 0);
        assert_eq!(verts[2].morph_span, pack(2, 1));
        assert_eq!(verts[0].extra_weight_span, 0);
        assert_eq!(verts[1].extra_weight_span, pack(0, 3));
        assert_eq!(verts[2].extra_weight_span, pack(3, 2));

        // Non-zero pool bases shift only non-empty spans while preserving counts and zero spans.
        let mut verts = make_verts();
        assert!(try_rebase_skinned_spans(
            &mut verts,
            100,
            3,
            40,
            5,
            u64::MAX
        ));
        assert_eq!(verts[0].morph_span, (100 << 8) | 2);
        assert_eq!(verts[1].morph_span, 0);
        assert_eq!(verts[2].morph_span, (102 << 8) | 1);
        assert_eq!(verts[0].extra_weight_span, 0);
        assert_eq!(verts[1].extra_weight_span, (40 << 8) | 3);
        assert_eq!(verts[2].extra_weight_span, (43 << 8) | 2);

        // 24-bit morph span overflow rejects atomically without mutating vertices.
        let mut overflow = make_verts();
        let before = overflow.clone();
        assert!(!try_rebase_skinned_spans(
            &mut overflow,
            (1 << 24) - 3,
            3,
            0,
            5,
            u64::MAX
        ));
        assert_eq!(overflow, before);

        // 24-bit extra-weight span overflow rejects atomically without mutating vertices.
        let mut overflow = make_verts();
        assert!(!try_rebase_skinned_spans(
            &mut overflow,
            0,
            3,
            (1 << 24) - 5,
            5,
            u64::MAX
        ));
        assert_eq!(overflow, before);

        // Storage buffer byte limit rejects cleanly without mutating vertices.
        let mut too_large = make_verts();
        assert!(!try_rebase_skinned_spans(&mut too_large, 0, 3, 0, 5, 128));
        assert_eq!(too_large, before);

        // Model without morphs still succeeds for extra weights even if morph pool is full.
        let mut no_morphs = vec![SkinnedVertex {
            morph_span: 0,
            extra_weight_span: pack(0, 2),
            ..Default::default()
        }];
        assert!(try_rebase_skinned_spans(
            &mut no_morphs,
            (1 << 24) - 1,
            0,
            12,
            2,
            u64::MAX
        ));
        assert_eq!(no_morphs[0].morph_span, 0);
        assert_eq!(no_morphs[0].extra_weight_span, (12 << 8) | 2);

        // Out-of-bounds local span fails validation atomically.
        let mut bad_local = make_verts();
        assert!(!try_rebase_skinned_spans(
            &mut bad_local,
            10,
            2,
            10,
            5,
            u64::MAX
        ));
        assert_eq!(bad_local, before);
    }

    #[test]
    fn static_mesh_cache_mega_mesh_packing_rebases_vertices_and_indices() {
        let v = |x: f32| Vertex {
            xyz: [x, 0., 0.],
            uv: [0., 0.],
            lm: [0., 0.],
            color: [255; 4],
        };
        let mut cache = StaticMeshCache::new();
        cache.push_prebuilt(
            "models/static/a.tik".into(),
            StaticMesh {
                gpu: None,
                vertices: vec![v(1.), v(2.), v(3.)],
                indices: vec![0, 1, 2],
                vertex_count: 3,
                vertex_base: 0,
                bounds: Bounds([1., 0., 0.], [3., 0., 0.]),
                surfaces: vec![StaticSurface {
                    indices: 0..3,
                    mega_indices: 0..0,
                    bounds: Bounds([1., 0., 0.], [3., 0., 0.]),
                    shader: 10,
                }],
            },
        );
        // Empty mesh in the middle must not disrupt packing.
        cache.push_prebuilt(
            "models/static/empty.tik".into(),
            StaticMesh {
                gpu: None,
                vertices: Vec::new(),
                indices: Vec::new(),
                vertex_count: 0,
                vertex_base: 0,
                bounds: Bounds([0.; 3], [0.; 3]),
                surfaces: vec![StaticSurface {
                    indices: 0..0,
                    mega_indices: 0..0,
                    bounds: Bounds([0.; 3], [0.; 3]),
                    shader: 0,
                }],
            },
        );
        // Second non-empty mesh with two surfaces + a crossfade pass sharing indices 3..6.
        cache.push_prebuilt(
            "models/static/b.tik".into(),
            StaticMesh {
                gpu: None,
                vertices: vec![v(10.), v(20.), v(30.), v(40.)],
                indices: vec![0, 1, 2, 0, 2, 3],
                vertex_count: 4,
                vertex_base: 0,
                bounds: Bounds([10., 0., 0.], [40., 0., 0.]),
                surfaces: vec![
                    StaticSurface {
                        indices: 0..3,
                        mega_indices: 0..0,
                        bounds: Bounds([10., 0., 0.], [30., 0., 0.]),
                        shader: 20,
                    },
                    StaticSurface {
                        indices: 3..6,
                        mega_indices: 0..0,
                        bounds: Bounds([10., 0., 0.], [40., 0., 0.]),
                        shader: 21,
                    },
                    StaticSurface {
                        indices: 3..6,
                        mega_indices: 0..0,
                        bounds: Bounds([10., 0., 0.], [40., 0., 0.]),
                        shader: 22,
                    },
                ],
            },
        );

        // Device buffer limit smaller than 7 * 32 = 224 bytes must trigger fallback (None).
        assert!(pack_mega_mesh(cache.meshes(), 223).is_none());

        let packed = pack_mega_mesh(cache.meshes(), 224).unwrap();
        assert_eq!(packed.vertices.len(), 7);
        assert_eq!(
            packed.vertices.iter().map(|p| p.xyz[0]).collect::<Vec<_>>(),
            vec![1., 2., 3., 10., 20., 30., 40.]
        );
        assert_eq!(packed.indices, vec![0, 1, 2, 3, 4, 5, 3, 5, 6]);
        assert_eq!(packed.offsets.len(), 3);
        assert_eq!(packed.offsets[0], (0, std::iter::once(0..3).collect()));
        assert_eq!(packed.offsets[1], (0, std::iter::once(0..0).collect()));
        assert_eq!(packed.offsets[2], (3, vec![3..6, 6..9, 6..9]));

        // Simulate applying packed offsets then dropping CPU geometry.
        for (mesh, (vertex_base, surf_ranges)) in cache.meshes.iter_mut().zip(packed.offsets) {
            mesh.vertex_base = vertex_base;
            for (surf, mega_range) in mesh.surfaces.iter_mut().zip(surf_ranges) {
                surf.mega_indices = mega_range;
            }
        }
        cache.drop_cpu_geometry();

        let m2 = cache.get(2).unwrap();
        assert!(m2.vertices.is_empty() && m2.indices.is_empty());
        assert_eq!(m2.vertex_count, 4);
        assert_eq!(m2.vertex_base, 3);
        // Local `indices` stay intact for per-mesh fallback while `mega_indices` address the mega IB.
        assert_eq!(m2.surfaces[0].indices, 0..3);
        assert_eq!(m2.surfaces[0].mega_indices, 3..6);
        assert_eq!(m2.surfaces[1].indices, 3..6);
        assert_eq!(m2.surfaces[1].mega_indices, 6..9);
        assert_eq!(m2.surfaces[2].indices, 3..6);
        assert_eq!(m2.surfaces[2].mega_indices, 6..9);
    }

    #[test]
    fn skinned_mesh_resolve_passes_matches_nodraw_skin_crossfade_and_custom_shader() {
        let mesh = SkinnedMesh {
            gpu: None,
            surfaces: vec![
                SkinnedSurface {
                    indices: 0..6,
                    num_skins: 3,
                    default_flags: 0,
                    shaders: [10, 11, 12, 0],
                },
                SkinnedSurface {
                    indices: 6..12,
                    num_skins: 2,
                    default_flags: 0,
                    shaders: [20, 21, 0, 0],
                },
            ],
            morph_slots: Vec::new(),
            load_scale: 1.,
            bone_count: 1,
            all_gpu_skinnable: true,
            has_any_morphs: false,
            has_extra_weights: false,
        };
        assert!(!mesh.can_gpu_skin_full());
        let mut e: refEntity_t = unsafe { std::mem::zeroed() };
        e.surfaces[0] = TIKI_SURF_NODRAW as u8;
        e.surfaces[1] = TIKI_SURF_CROSSFADE as u8;
        e.customShader = 99;
        e.renderfx = RF_CUSTOMSHADERPASS;
        let mut passes = Vec::new();
        mesh.resolve_passes(&e, &mut passes);
        assert_eq!(passes, vec![(6..12, 20), (6..12, 21), (6..12, 99)]);
    }
}
