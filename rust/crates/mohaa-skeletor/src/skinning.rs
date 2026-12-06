//! CPU skinning of the little-endian skeletorVertex_t stream used by both renderers.
use crate::{Error, Result, count, floats, int, size, take};

pub type Vec3 = [f32; 3];

/// Binary layout of skelBoneCache_t, including the renderer's padding lanes.
#[repr(C)]
#[derive(Debug, Copy, Clone, Default)]
pub struct Bone {
    pub offset: [f32; 4],
    pub matrix: [[f32; 4]; 3],
}

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct Weight {
    pub bone: u32,
    pub factor: f32,
    pub offset: Vec3,
}
#[derive(Debug, Copy, Clone)]
pub struct Morph {
    pub index: u32,
    pub offset: Vec3,
}

#[derive(Debug, Copy, Clone)]
pub struct RawVertex<'a> {
    pub normal: Vec3,
    pub uv: [f32; 2],
    weights: &'a [u8],
    morphs: &'a [u8],
}
impl<'a> RawVertex<'a> {
    pub fn read(input: &mut &'a [u8]) -> Result<Self> {
        let h = take(input, 28)?;
        let nw = count(h, 20)?;
        let morphs = take(input, size(count(h, 24)?, 16)?)?;
        let weights = take(input, size(nw, 20)?)?;
        Ok(Self {
            normal: floats(h, 0),
            uv: floats(h, 12),
            weights,
            morphs,
        })
    }
    pub fn weights(&self) -> impl ExactSizeIterator<Item = Weight> + 'a {
        self.weights.as_chunks::<20>().0.iter().map(|w| Weight {
            bone: int(w, 0) as u32,
            factor: floats::<1>(w, 4)[0],
            offset: floats(w, 8),
        })
    }
    pub fn morphs(&self) -> impl ExactSizeIterator<Item = Morph> + 'a {
        self.morphs.as_chunks::<16>().0.iter().map(|m| Morph {
            index: int(m, 0) as u32,
            offset: floats(m, 4),
        })
    }
}

#[inline]
fn rotate(p: Vec3, b: &Bone) -> Vec3 {
    std::array::from_fn(|j| p[0] * b.matrix[0][j] + p[1] * b.matrix[1][j] + p[2] * b.matrix[2][j])
}
#[inline]
fn add_weight(xyz: &mut Vec3, p: Vec3, b: &Bone, w: f32) {
    let r = rotate(p, b);
    for j in 0..3 {
        xyz[j] += (r[j] + b.offset[j]) * w;
    }
}
#[cfg(any(test, not(target_arch = "aarch64")))]
#[inline]
fn prepared_vertex_scalar(
    first_point: Vec3,
    normal: Vec3,
    first: &Weight,
    rest: &[Weight],
    pose: Pose<'_>,
) -> (Vec3, Vec3) {
    let bone = &pose.bones[first.bone as usize];
    let mut xyz = [0.; 3];
    add_weight(&mut xyz, first_point, bone, first.factor);
    for w in rest {
        add_weight(&mut xyz, w.offset, &pose.bones[w.bone as usize], w.factor);
    }
    (xyz.map(|v| v * pose.scale), rotate(normal, bone))
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn load_weight_factor_offset_neon(w: &Weight) -> std::arch::aarch64::float32x4_t {
    const _: () = assert!(std::mem::offset_of!(Weight, factor) + 16 <= size_of::<Weight>());
    // SAFETY: Derive from the enclosing `Weight` pointer (20 bytes) so the 16-byte load
    // over `[factor, offset[0..3]]` stays within `Weight`'s provenance.
    unsafe {
        let ptr = (w as *const Weight)
            .cast::<u8>()
            .add(std::mem::offset_of!(Weight, factor))
            .cast::<f32>();
        std::arch::aarch64::vld1q_f32(ptr)
    }
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn load_vertex_normal_neon(v: &Vertex) -> std::arch::aarch64::float32x4_t {
    const _: () = assert!(std::mem::offset_of!(Vertex, normal) + 16 <= size_of::<Vertex>());
    // SAFETY: Derive from the enclosing `Vertex` pointer (32 bytes) so the 16-byte load
    // over `[normal[0..3], uv[0]]` stays within `Vertex`'s provenance.
    unsafe {
        let ptr = (v as *const Vertex)
            .cast::<u8>()
            .add(std::mem::offset_of!(Vertex, normal))
            .cast::<f32>();
        std::arch::aarch64::vld1q_f32(ptr)
    }
}

// Bone rows contain four initialized lanes. The fourth lane is padding and is never emitted.
// Separate mul + add (not FMA) and left-to-right weight accumulation preserve bit-exact
// IEEE-754 parity with `skin_raw` (enforced by `tests/cache.rs` and `tests/assets.rs`).
#[cfg(all(test, target_arch = "aarch64"))]
#[inline]
fn prepared_vertex_neon(
    first_point: Vec3,
    normal: Vec3,
    first: &Weight,
    rest: &[Weight],
    pose: Pose<'_>,
) -> (Vec3, Vec3) {
    use std::arch::aarch64::*;
    // Advanced SIMD is baseline on AArch64. vld1q_f32 accepts 4-byte-aligned rows.
    unsafe {
        let first_bone = &pose.bones[first.bone as usize];
        let m0 = vld1q_f32(first_bone.matrix[0].as_ptr());
        let m1 = vld1q_f32(first_bone.matrix[1].as_ptr());
        let m2 = vld1q_f32(first_bone.matrix[2].as_ptr());
        let off = vld1q_f32(first_bone.offset.as_ptr());

        let fp_arr = [first_point[0], first_point[1], first_point[2], first.factor];
        let nv_arr = [normal[0], normal[1], normal[2], pose.scale];
        let fp = vld1q_f32(fp_arr.as_ptr());
        let nv = vld1q_f32(nv_arr.as_ptr());

        let px = vmulq_laneq_f32::<0>(m0, fp);
        let nx = vmulq_laneq_f32::<0>(m0, nv);
        let py = vmulq_laneq_f32::<1>(m1, fp);
        let ny = vmulq_laneq_f32::<1>(m1, nv);
        let pz = vmulq_laneq_f32::<2>(m2, fp);
        let nz = vmulq_laneq_f32::<2>(m2, nv);

        let prot = vaddq_f32(vaddq_f32(px, py), pz);
        let nrot = vaddq_f32(vaddq_f32(nx, ny), nz);

        let first_contrib = vmulq_laneq_f32::<3>(vaddq_f32(prot, off), fp);
        let mut sum = vaddq_f32(vdupq_n_f32(0.0), first_contrib);

        for w in rest {
            let bone = &pose.bones[w.bone as usize];
            // Weight is #[repr(C)]: [factor, offset[0], offset[1], offset[2]] are contiguous.
            let wf = load_weight_factor_offset_neon(w);
            let bm0 = vld1q_f32(bone.matrix[0].as_ptr());
            let bm1 = vld1q_f32(bone.matrix[1].as_ptr());
            let bm2 = vld1q_f32(bone.matrix[2].as_ptr());
            let boff = vld1q_f32(bone.offset.as_ptr());
            let rx = vmulq_laneq_f32::<1>(bm0, wf);
            let ry = vmulq_laneq_f32::<2>(bm1, wf);
            let rz = vmulq_laneq_f32::<3>(bm2, wf);
            let rot = vaddq_f32(vaddq_f32(rx, ry), rz);
            let contrib = vmulq_laneq_f32::<0>(vaddq_f32(rot, boff), wf);
            sum = vaddq_f32(sum, contrib);
        }

        let mut xyz = [0.0_f32; 4];
        let mut n = [0.0_f32; 4];
        vst1q_f32(xyz.as_mut_ptr(), vmulq_laneq_f32::<3>(sum, nv));
        vst1q_f32(n.as_mut_ptr(), nrot);
        ([xyz[0], xyz[1], xyz[2]], [n[0], n[1], n[2]])
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
mod x86_simd {
    use super::{Bone, Pose, Vec3, Weight};
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    #[inline]
    #[target_feature(enable = "sse2")]
    unsafe fn rotate_sse2(p: Vec3, b: &Bone) -> __m128 {
        // SAFETY: Caller guarantees SSE2; Bone rows have four initialized f32 lanes and
        // `_mm_loadu_ps` accepts arbitrary alignment.
        unsafe {
            let x = _mm_mul_ps(_mm_loadu_ps(b.matrix[0].as_ptr()), _mm_set1_ps(p[0]));
            let y = _mm_mul_ps(_mm_loadu_ps(b.matrix[1].as_ptr()), _mm_set1_ps(p[1]));
            let z = _mm_mul_ps(_mm_loadu_ps(b.matrix[2].as_ptr()), _mm_set1_ps(p[2]));
            _mm_add_ps(_mm_add_ps(x, y), z)
        }
    }

    #[inline]
    #[target_feature(enable = "sse2")]
    unsafe fn weighted_sse2(p: Vec3, w: &Weight, bones: &[Bone]) -> __m128 {
        let bone = &bones[w.bone as usize];
        // SAFETY: Caller guarantees SSE2 and bounds-checked bone indices.
        unsafe {
            let r = rotate_sse2(p, bone);
            let off = _mm_loadu_ps(bone.offset.as_ptr());
            _mm_mul_ps(_mm_add_ps(r, off), _mm_set1_ps(w.factor))
        }
    }

    /// SSE2 128-bit vertex skinning kernel (baseline on x86_64, runtime-checked on x86).
    /// Preserves bit-exact IEEE-754 evaluation order with `prepared_vertex_scalar`.
    #[inline]
    #[target_feature(enable = "sse2")]
    pub(super) unsafe fn prepared_vertex_sse2(
        first_point: Vec3,
        normal: Vec3,
        first: &Weight,
        rest: &[Weight],
        pose: Pose<'_>,
    ) -> (Vec3, Vec3) {
        // SAFETY: Caller guarantees SSE2 and bounds-checked bone indices in `pose.bones`.
        unsafe {
            let mut sum = _mm_add_ps(
                _mm_setzero_ps(),
                weighted_sse2(first_point, first, pose.bones),
            );
            for w in rest {
                sum = _mm_add_ps(sum, weighted_sse2(w.offset, w, pose.bones));
            }
            let mut xyz = [0.0_f32; 4];
            let mut n = [0.0_f32; 4];
            _mm_storeu_ps(xyz.as_mut_ptr(), _mm_mul_ps(sum, _mm_set1_ps(pose.scale)));
            _mm_storeu_ps(
                n.as_mut_ptr(),
                rotate_sse2(normal, &pose.bones[first.bone as usize]),
            );
            ([xyz[0], xyz[1], xyz[2]], [n[0], n[1], n[2]])
        }
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn pack_m256(lo: __m128, hi: __m128) -> __m256 {
        _mm256_insertf128_ps(_mm256_castps128_ps256(lo), hi, 1)
    }

    /// AVX2 256-bit vertex skinning kernel.
    ///
    /// Computes `rotate(first_point, first_bone)` and `rotate(normal, first_bone)` simultaneously
    /// in a single 256-bit YMM register, and processes pairs of extra weights in 256-bit YMM
    /// registers before accumulating left-to-right. Deliberately uses separate `vmulps` + `vaddps`
    /// (not FMA) so results stay bit-exact with `skin_raw`, SSE2, NEON, and scalar.
    #[inline]
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn prepared_vertex_avx2(
        first_point: Vec3,
        normal: Vec3,
        first: &Weight,
        rest: &[Weight],
        pose: Pose<'_>,
    ) -> (Vec3, Vec3) {
        // SAFETY: Caller guarantees AVX2 and bounds-checked bone indices in `pose.bones`.
        // Bone rows have four initialized f32 lanes and `_mm_loadu_ps` accepts unaligned rows.
        unsafe {
            let first_bone = &pose.bones[first.bone as usize];
            let fm0 = _mm_loadu_ps(first_bone.matrix[0].as_ptr());
            let fm1 = _mm_loadu_ps(first_bone.matrix[1].as_ptr());
            let fm2 = _mm_loadu_ps(first_bone.matrix[2].as_ptr());

            let m0 = pack_m256(fm0, fm0);
            let m1 = pack_m256(fm1, fm1);
            let m2 = pack_m256(fm2, fm2);
            let px = pack_m256(_mm_set1_ps(first_point[0]), _mm_set1_ps(normal[0]));
            let py = pack_m256(_mm_set1_ps(first_point[1]), _mm_set1_ps(normal[1]));
            let pz = pack_m256(_mm_set1_ps(first_point[2]), _mm_set1_ps(normal[2]));

            let rot_both = _mm256_add_ps(
                _mm256_add_ps(_mm256_mul_ps(m0, px), _mm256_mul_ps(m1, py)),
                _mm256_mul_ps(m2, pz),
            );
            let first_rot = _mm256_castps256_ps128(rot_both);
            let n_vec = _mm256_extractf128_ps(rot_both, 1);

            let first_off = _mm_loadu_ps(first_bone.offset.as_ptr());
            let first_contrib =
                _mm_mul_ps(_mm_add_ps(first_rot, first_off), _mm_set1_ps(first.factor));
            let mut sum = _mm_add_ps(_mm_setzero_ps(), first_contrib);

            let (pairs, remainder) = rest.as_chunks::<2>();
            for [w0, w1] in pairs {
                let b0 = &pose.bones[w0.bone as usize];
                let b1 = &pose.bones[w1.bone as usize];

                let pm0 = pack_m256(
                    _mm_loadu_ps(b0.matrix[0].as_ptr()),
                    _mm_loadu_ps(b1.matrix[0].as_ptr()),
                );
                let pm1 = pack_m256(
                    _mm_loadu_ps(b0.matrix[1].as_ptr()),
                    _mm_loadu_ps(b1.matrix[1].as_ptr()),
                );
                let pm2 = pack_m256(
                    _mm_loadu_ps(b0.matrix[2].as_ptr()),
                    _mm_loadu_ps(b1.matrix[2].as_ptr()),
                );
                let poff = pack_m256(
                    _mm_loadu_ps(b0.offset.as_ptr()),
                    _mm_loadu_ps(b1.offset.as_ptr()),
                );
                let ppx = pack_m256(_mm_set1_ps(w0.offset[0]), _mm_set1_ps(w1.offset[0]));
                let ppy = pack_m256(_mm_set1_ps(w0.offset[1]), _mm_set1_ps(w1.offset[1]));
                let ppz = pack_m256(_mm_set1_ps(w0.offset[2]), _mm_set1_ps(w1.offset[2]));
                let pfac = pack_m256(_mm_set1_ps(w0.factor), _mm_set1_ps(w1.factor));

                let prot = _mm256_add_ps(
                    _mm256_add_ps(_mm256_mul_ps(pm0, ppx), _mm256_mul_ps(pm1, ppy)),
                    _mm256_mul_ps(pm2, ppz),
                );
                let pcontrib = _mm256_mul_ps(_mm256_add_ps(prot, poff), pfac);
                sum = _mm_add_ps(sum, _mm256_castps256_ps128(pcontrib));
                sum = _mm_add_ps(sum, _mm256_extractf128_ps(pcontrib, 1));
            }
            for w in remainder {
                let bone = &pose.bones[w.bone as usize];
                let x = _mm_mul_ps(
                    _mm_loadu_ps(bone.matrix[0].as_ptr()),
                    _mm_set1_ps(w.offset[0]),
                );
                let y = _mm_mul_ps(
                    _mm_loadu_ps(bone.matrix[1].as_ptr()),
                    _mm_set1_ps(w.offset[1]),
                );
                let z = _mm_mul_ps(
                    _mm_loadu_ps(bone.matrix[2].as_ptr()),
                    _mm_set1_ps(w.offset[2]),
                );
                let r = _mm_add_ps(_mm_add_ps(x, y), z);
                let off = _mm_loadu_ps(bone.offset.as_ptr());
                let contrib = _mm_mul_ps(_mm_add_ps(r, off), _mm_set1_ps(w.factor));
                sum = _mm_add_ps(sum, contrib);
            }

            let mut xyz = [0.0_f32; 4];
            let mut n = [0.0_f32; 4];
            _mm_storeu_ps(xyz.as_mut_ptr(), _mm_mul_ps(sum, _mm_set1_ps(pose.scale)));
            _mm_storeu_ps(n.as_mut_ptr(), n_vec);
            ([xyz[0], xyz[1], xyz[2]], [n[0], n[1], n[2]])
        }
    }
}

#[cfg(test)]
#[inline]
fn prepared_vertex(
    first_point: Vec3,
    normal: Vec3,
    first: &Weight,
    rest: &[Weight],
    pose: Pose<'_>,
) -> (Vec3, Vec3) {
    #[cfg(target_arch = "aarch64")]
    {
        prepared_vertex_neon(first_point, normal, first, rest, pose)
    }
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 availability checked at runtime above.
            unsafe { x86_simd::prepared_vertex_avx2(first_point, normal, first, rest, pose) }
        } else if std::arch::is_x86_feature_detected!("sse2") {
            // SAFETY: SSE2 availability checked at runtime above.
            unsafe { x86_simd::prepared_vertex_sse2(first_point, normal, first, rest, pose) }
        } else {
            prepared_vertex_scalar(first_point, normal, first, rest, pose)
        }
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86", target_arch = "x86_64")))]
    {
        prepared_vertex_scalar(first_point, normal, first, rest, pose)
    }
}

#[inline]
fn morph_sum(total: &mut Vec3, m: Morph, factor: i32) {
    if factor != 0 {
        for (v, d) in total.iter_mut().zip(m.offset) {
            *v += factor as f32 * d;
        }
    }
}
fn remap(id: u32, map: Option<&[u32]>) -> Result<u32> {
    match map {
        Some(m) => m
            .get(id as usize)
            .copied()
            .ok_or(Error("bone outside remap")),
        None => Ok(id),
    }
}
#[cfg(any(test, not(target_arch = "aarch64")))]
#[inline]
fn pack_normal_scalar(n: Vec3) -> [i16; 4] {
    let [x, y, z] = n.map(|v| (v * 32767.0 + if v > 0.0 { 0.5 } else { -0.5 }) as i16);
    [x, y, z, 0]
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn pack_normal_neon(n: Vec3) -> [i16; 4] {
    use std::arch::aarch64::*;
    let input = [n[0], n[1], n[2], 0.0_f32];
    // SAFETY: NEON is baseline on AArch64; separate mul+add and saturating FCVTZS+SQXTN
    // match Rust's `as i16` conversion bit-for-bit across all floats (including NaN/Inf).
    unsafe {
        let v = vld1q_f32(input.as_ptr());
        let scaled = vmulq_f32(v, vdupq_n_f32(32767.0));
        let gt_zero = vcgtq_f32(v, vdupq_n_f32(0.0));
        let bias = vbslq_f32(gt_zero, vdupq_n_f32(0.5), vdupq_n_f32(-0.5));
        let sum = vaddq_f32(scaled, bias);
        let packed = vset_lane_s16::<3>(0, vqmovn_s32(vcvtq_s32_f32(sum)));
        let mut out = [0_i16; 4];
        vst1_s16(out.as_mut_ptr(), packed);
        out
    }
}

/// R_VaoPackNormal from GL2. GL1 consumes the three float components directly.
#[inline]
pub fn pack_normal(n: Vec3) -> [i16; 4] {
    #[cfg(target_arch = "aarch64")]
    {
        pack_normal_neon(n)
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        pack_normal_scalar(n)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Pose<'a> {
    pub bones: &'a [Bone],
    /// None selects RB_SkelMesh's hasMorph=false path.
    pub morphs: Option<&'a [i32]>,
    pub scale: f32,
}

/// Skin a render_count prefix of sf->pVerts. No conversion or heap allocation.
/// The output callback can write directly to either renderer's strided tess arrays.
/// A malformed stream may emit a valid prefix before returning an error.
pub fn skin_raw(
    bytes: &[u8],
    render_count: usize,
    map: Option<&[u32]>,
    pose: Pose<'_>,
    mut emit: impl FnMut(usize, Vec3, Vec3, [f32; 2]),
) -> Result<()> {
    let mut bytes = bytes;
    for i in 0..render_count {
        let v = RawVertex::read(&mut bytes)?;
        let mut total = [0.; 3];
        if let Some(cache) = pose.morphs {
            for m in v.morphs() {
                morph_sum(
                    &mut total,
                    m,
                    *cache.get(m.index as usize).ok_or(Error("missing morph"))?,
                );
            }
        }
        if v.weights.is_empty() {
            emit(i, [0.; 3], v.normal, v.uv);
            continue;
        }
        let mut xyz = [0.; 3];
        let mut normal = v.normal;
        for (k, w) in v.weights().enumerate() {
            let bone = pose
                .bones
                .get(remap(w.bone, map)? as usize)
                .ok_or(Error("missing bone"))?;
            let mut p = w.offset;
            if k == 0 {
                // After advancing past all morphs, morph->morphIndex aliases weight[0].boneIndex.
                normal = rotate(v.normal, bone);
                if pose.morphs.is_some() {
                    p = std::array::from_fn(|j| total[j] + p[j]);
                }
            }
            add_weight(&mut xyz, p, bone, w.factor);
        }
        emit(i, xyz.map(|x| x * pose.scale), normal, v.uv);
    }
    Ok(())
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct Vertex {
    weight_start: u32,
    morph_start: u32,
    weight_count: u16,
    morph_count: u16,
    normal: Vec3,
    uv: [f32; 2],
}

const _: () = {
    assert!(size_of::<Vertex>() == 32);
    assert!(std::mem::offset_of!(Vertex, normal) == 12);
    assert!(std::mem::offset_of!(Vertex, uv) == 24);
    assert!(size_of::<Weight>() == 20);
    assert!(std::mem::offset_of!(Weight, factor) == 4);
    assert!(std::mem::offset_of!(Weight, offset) == 8);
};

#[derive(Debug, Default, Clone, Copy)]
struct PrefixBound {
    max_bone: Option<u32>,
    max_morph: Option<u32>,
}

#[derive(Debug, Default, Clone)]
pub struct PreparedSurface {
    parsed_bytes: usize,
    vertices: Vec<Vertex>,
    prefix_bounds: Vec<PrefixBound>,
    weights: Vec<Weight>,
    morphs: Vec<Morph>,
}
fn index(n: usize) -> Result<u32> {
    n.try_into()
        .map_err(|_| Error("surface exceeds 32-bit offsets"))
}
fn count16(n: usize) -> Result<u16> {
    n.try_into()
        .map_err(|_| Error("vertex exceeds 16-bit weight or morph count"))
}

impl PreparedSurface {
    /// Supply model bone -> local channel indices for a secondary mesh, None for mesh zero.
    pub fn new(bytes: &[u8], num_vertices: usize, map: Option<&[u32]>) -> Result<Self> {
        Self::new_mapped(bytes, num_vertices, map, None)
    }

    /// Prepare original file geometry with both mesh-local tables. Renderer geometry
    /// already contains canonical morph slots assigned by TIKI_CacheFileSkel.
    pub fn new_mapped(
        bytes: &[u8],
        count: usize,
        bones: Option<&[u32]>,
        morphs: Option<&[u32]>,
    ) -> Result<Self> {
        let mut surface = Self::default();
        surface.prepare_mapped(bytes, count, bones, morphs)?;
        Ok(surface)
    }

    // The caller supplies the same source and remap when extending a cached LOD.
    pub(crate) fn prepare_through(
        &mut self,
        bytes: &[u8],
        count: usize,
        map: Option<&[u32]>,
    ) -> Result<()> {
        self.prepare_mapped(bytes, count, map, None)
    }

    fn prepare_mapped(
        &mut self,
        bytes: &[u8],
        count: usize,
        map: Option<&[u32]>,
        morph_map: Option<&[u32]>,
    ) -> Result<()> {
        let mut rest = &bytes[self.parsed_bytes..];
        let mut max_bone = self.prefix_bounds.last().and_then(|b| b.max_bone);
        let mut max_morph = self.prefix_bounds.last().and_then(|b| b.max_morph);
        for _ in self.vertices.len()..count {
            let v = RawVertex::read(&mut rest)?;
            let weight_start = index(self.weights.len())?;
            let morph_start = index(self.morphs.len())?;
            let weight_count = count16(v.weights().len())?;
            let morph_count = count16(v.morphs().len())?;
            for mut w in v.weights() {
                // A missing remap in a later LOD must not invalidate an earlier prefix.
                w.bone = remap(w.bone, map).unwrap_or(u32::MAX);
                max_bone = max_bone.max(Some(w.bone));
                self.weights.push(w);
            }
            for mut m in v.morphs() {
                m.index = remap(m.index, morph_map).unwrap_or(u32::MAX);
                max_morph = max_morph.max(Some(m.index));
                self.morphs.push(m);
            }
            self.prefix_bounds.push(PrefixBound {
                max_bone,
                max_morph,
            });
            self.vertices.push(Vertex {
                weight_start,
                morph_start,
                weight_count,
                morph_count,
                normal: v.normal,
                uv: v.uv,
            });
            self.parsed_bytes = bytes.len() - rest.len();
        }
        Ok(())
    }
    pub fn vertex_count(&self) -> usize {
        self.vertices.len()
    }

    /// Emit the packed four-lane GL2 normal alongside position and texture coordinates.
    pub fn skin_packed(
        &self,
        render_count: usize,
        pose: Pose<'_>,
        mut emit: impl FnMut(usize, Vec3, [i16; 4], [f32; 2]),
    ) -> Result<()> {
        self.skin(render_count, pose, |i, xyz, n, uv| {
            emit(i, xyz, pack_normal(n), uv)
        })
    }

    /// Both renderers support LOD prefixes. Input validation precedes output.
    pub fn skin(
        &self,
        render_count: usize,
        pose: Pose<'_>,
        emit: impl FnMut(usize, Vec3, Vec3, [f32; 2]),
    ) -> Result<()> {
        let verts = self
            .vertices
            .get(..render_count)
            .ok_or(Error("invalid LOD count"))?;
        if verts.is_empty() {
            return Ok(());
        }
        let last = self.prefix_bounds[render_count - 1];
        if last
            .max_bone
            .is_some_and(|b| b == u32::MAX || b as usize >= pose.bones.len())
        {
            return Err(Error("missing bone"));
        }
        if let Some(cache) = pose.morphs
            && last
                .max_morph
                .is_some_and(|m| m == u32::MAX || m as usize >= cache.len())
        {
            return Err(Error("missing morph"));
        }
        #[cfg(target_arch = "aarch64")]
        {
            // SAFETY: NEON is baseline on AArch64; bone and morph bounds validated above.
            unsafe { self.skin_loop_neon(verts, pose, emit) };
        }
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            if std::arch::is_x86_feature_detected!("avx2") {
                // SAFETY: AVX2 availability verified above; bone and morph bounds validated above.
                unsafe { self.skin_loop_avx2(verts, pose, emit) };
            } else if std::arch::is_x86_feature_detected!("sse2") {
                // SAFETY: SSE2 availability verified above; bone and morph bounds validated above.
                unsafe { self.skin_loop_sse2(verts, pose, emit) };
            } else {
                self.skin_loop_scalar(verts, pose, emit);
            }
        }
        #[cfg(not(any(target_arch = "aarch64", target_arch = "x86", target_arch = "x86_64")))]
        {
            self.skin_loop_scalar(verts, pose, emit);
        }
        Ok(())
    }

    #[cfg(not(target_arch = "aarch64"))]
    #[inline]
    fn morphed_first_point(&self, v: &Vertex, first: &Weight, cache: Option<&[i32]>) -> Vec3 {
        let mut point = first.offset;
        if let Some(cache) = cache {
            let mut total = [0.; 3];
            let start = v.morph_start as usize;
            for &m in &self.morphs[start..start + v.morph_count as usize] {
                morph_sum(&mut total, m, cache[m.index as usize]);
            }
            point = std::array::from_fn(|j| total[j] + point[j]);
        }
        point
    }

    #[cfg(target_arch = "aarch64")]
    unsafe fn skin_loop_neon(
        &self,
        verts: &[Vertex],
        pose: Pose<'_>,
        mut emit: impl FnMut(usize, Vec3, Vec3, [f32; 2]),
    ) {
        use std::arch::aarch64::*;
        let bones = pose.bones;
        let weights = &self.weights;
        // SAFETY: Caller verified all bone and morph indices in `verts` are in bounds,
        // `Vertex` and `Weight` layouts are statically asserted, and NEON is baseline on AArch64.
        unsafe {
            let zero = vdupq_n_f32(0.0);
            let scale_v = vdupq_n_f32(pose.scale);

            if let Some(cache) = pose.morphs {
                for (i, v) in verts.iter().enumerate() {
                    let wc = v.weight_count as usize;
                    if wc == 0 {
                        emit(i, [0.0; 3], v.normal, v.uv);
                        continue;
                    }
                    let start = v.weight_start as usize;
                    let first = weights.get_unchecked(start);
                    let mut total = [0.0_f32; 3];
                    let mc = v.morph_count as usize;
                    if mc != 0 {
                        let mstart = v.morph_start as usize;
                        for &m in weights_or_morphs_slice(&self.morphs, mstart, mc) {
                            morph_sum(&mut total, m, *cache.get_unchecked(m.index as usize));
                        }
                    }
                    let fp_arr = [
                        total[0] + first.offset[0],
                        total[1] + first.offset[1],
                        total[2] + first.offset[2],
                        first.factor,
                    ];
                    let fp = vld1q_f32(fp_arr.as_ptr());
                    let nv = load_vertex_normal_neon(v);

                    let first_bone = bones.get_unchecked(first.bone as usize);
                    let m0 = vld1q_f32(first_bone.matrix[0].as_ptr());
                    let m1 = vld1q_f32(first_bone.matrix[1].as_ptr());
                    let m2 = vld1q_f32(first_bone.matrix[2].as_ptr());
                    let off = vld1q_f32(first_bone.offset.as_ptr());

                    let px = vmulq_laneq_f32::<0>(m0, fp);
                    let nx = vmulq_laneq_f32::<0>(m0, nv);
                    let py = vmulq_laneq_f32::<1>(m1, fp);
                    let ny = vmulq_laneq_f32::<1>(m1, nv);
                    let pz = vmulq_laneq_f32::<2>(m2, fp);
                    let nz = vmulq_laneq_f32::<2>(m2, nv);

                    let prot = vaddq_f32(vaddq_f32(px, py), pz);
                    let nrot = vaddq_f32(vaddq_f32(nx, ny), nz);

                    let first_contrib = vmulq_laneq_f32::<3>(vaddq_f32(prot, off), fp);
                    let mut sum = vaddq_f32(zero, first_contrib);

                    for k in 1..wc {
                        let w = weights.get_unchecked(start + k);
                        let bone = bones.get_unchecked(w.bone as usize);
                        let wf = load_weight_factor_offset_neon(w);
                        let bm0 = vld1q_f32(bone.matrix[0].as_ptr());
                        let bm1 = vld1q_f32(bone.matrix[1].as_ptr());
                        let bm2 = vld1q_f32(bone.matrix[2].as_ptr());
                        let boff = vld1q_f32(bone.offset.as_ptr());
                        let rx = vmulq_laneq_f32::<1>(bm0, wf);
                        let ry = vmulq_laneq_f32::<2>(bm1, wf);
                        let rz = vmulq_laneq_f32::<3>(bm2, wf);
                        let rot = vaddq_f32(vaddq_f32(rx, ry), rz);
                        let contrib = vmulq_laneq_f32::<0>(vaddq_f32(rot, boff), wf);
                        sum = vaddq_f32(sum, contrib);
                    }

                    let mut xyz = [0.0_f32; 4];
                    let mut n = [0.0_f32; 4];
                    vst1q_f32(xyz.as_mut_ptr(), vmulq_f32(sum, scale_v));
                    vst1q_f32(n.as_mut_ptr(), nrot);
                    emit(i, [xyz[0], xyz[1], xyz[2]], [n[0], n[1], n[2]], v.uv);
                }
            } else {
                // Hoisted no-morph loop with dedicated 1-weight fast path.
                for (i, v) in verts.iter().enumerate() {
                    let wc = v.weight_count as usize;
                    let start = v.weight_start as usize;
                    if wc == 1 {
                        let w = weights.get_unchecked(start);
                        let bone = bones.get_unchecked(w.bone as usize);
                        let wf = load_weight_factor_offset_neon(w);
                        let nv = load_vertex_normal_neon(v);

                        let m0 = vld1q_f32(bone.matrix[0].as_ptr());
                        let m1 = vld1q_f32(bone.matrix[1].as_ptr());
                        let m2 = vld1q_f32(bone.matrix[2].as_ptr());
                        let off = vld1q_f32(bone.offset.as_ptr());

                        let px = vmulq_laneq_f32::<1>(m0, wf);
                        let nx = vmulq_laneq_f32::<0>(m0, nv);
                        let py = vmulq_laneq_f32::<2>(m1, wf);
                        let ny = vmulq_laneq_f32::<1>(m1, nv);
                        let pz = vmulq_laneq_f32::<3>(m2, wf);
                        let nz = vmulq_laneq_f32::<2>(m2, nv);

                        let prot = vaddq_f32(vaddq_f32(px, py), pz);
                        let nrot = vaddq_f32(vaddq_f32(nx, ny), nz);

                        let contrib = vmulq_laneq_f32::<0>(vaddq_f32(prot, off), wf);
                        let pos = vmulq_f32(vaddq_f32(zero, contrib), scale_v);

                        let mut xyz = [0.0_f32; 4];
                        let mut n = [0.0_f32; 4];
                        vst1q_f32(xyz.as_mut_ptr(), pos);
                        vst1q_f32(n.as_mut_ptr(), nrot);
                        emit(i, [xyz[0], xyz[1], xyz[2]], [n[0], n[1], n[2]], v.uv);
                        continue;
                    }
                    if wc == 0 {
                        emit(i, [0.0; 3], v.normal, v.uv);
                        continue;
                    }
                    let first = weights.get_unchecked(start);
                    let first_bone = bones.get_unchecked(first.bone as usize);
                    let wf0 = load_weight_factor_offset_neon(first);
                    let nv = load_vertex_normal_neon(v);

                    let m0 = vld1q_f32(first_bone.matrix[0].as_ptr());
                    let m1 = vld1q_f32(first_bone.matrix[1].as_ptr());
                    let m2 = vld1q_f32(first_bone.matrix[2].as_ptr());
                    let off = vld1q_f32(first_bone.offset.as_ptr());

                    let px = vmulq_laneq_f32::<1>(m0, wf0);
                    let nx = vmulq_laneq_f32::<0>(m0, nv);
                    let py = vmulq_laneq_f32::<2>(m1, wf0);
                    let ny = vmulq_laneq_f32::<1>(m1, nv);
                    let pz = vmulq_laneq_f32::<3>(m2, wf0);
                    let nz = vmulq_laneq_f32::<2>(m2, nv);

                    let prot = vaddq_f32(vaddq_f32(px, py), pz);
                    let nrot = vaddq_f32(vaddq_f32(nx, ny), nz);

                    let first_contrib = vmulq_laneq_f32::<0>(vaddq_f32(prot, off), wf0);
                    let mut sum = vaddq_f32(zero, first_contrib);

                    for k in 1..wc {
                        let w = weights.get_unchecked(start + k);
                        let bone = bones.get_unchecked(w.bone as usize);
                        let wf = load_weight_factor_offset_neon(w);
                        let bm0 = vld1q_f32(bone.matrix[0].as_ptr());
                        let bm1 = vld1q_f32(bone.matrix[1].as_ptr());
                        let bm2 = vld1q_f32(bone.matrix[2].as_ptr());
                        let boff = vld1q_f32(bone.offset.as_ptr());
                        let rx = vmulq_laneq_f32::<1>(bm0, wf);
                        let ry = vmulq_laneq_f32::<2>(bm1, wf);
                        let rz = vmulq_laneq_f32::<3>(bm2, wf);
                        let rot = vaddq_f32(vaddq_f32(rx, ry), rz);
                        let contrib = vmulq_laneq_f32::<0>(vaddq_f32(rot, boff), wf);
                        sum = vaddq_f32(sum, contrib);
                    }

                    let mut xyz = [0.0_f32; 4];
                    let mut n = [0.0_f32; 4];
                    vst1q_f32(xyz.as_mut_ptr(), vmulq_f32(sum, scale_v));
                    vst1q_f32(n.as_mut_ptr(), nrot);
                    emit(i, [xyz[0], xyz[1], xyz[2]], [n[0], n[1], n[2]], v.uv);
                }
            }
        }
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[target_feature(enable = "avx2")]
    unsafe fn skin_loop_avx2(
        &self,
        verts: &[Vertex],
        pose: Pose<'_>,
        mut emit: impl FnMut(usize, Vec3, Vec3, [f32; 2]),
    ) {
        for (i, v) in verts.iter().enumerate() {
            let start = v.weight_start as usize;
            let Some((first, rest)) =
                self.weights[start..start + v.weight_count as usize].split_first()
            else {
                emit(i, [0.; 3], v.normal, v.uv);
                continue;
            };
            let point = self.morphed_first_point(v, first, pose.morphs);
            // SAFETY: Caller guarantees AVX2 and validated bone indices.
            let (xyz, normal) =
                unsafe { x86_simd::prepared_vertex_avx2(point, v.normal, first, rest, pose) };
            emit(i, xyz, normal, v.uv);
        }
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[target_feature(enable = "sse2")]
    unsafe fn skin_loop_sse2(
        &self,
        verts: &[Vertex],
        pose: Pose<'_>,
        mut emit: impl FnMut(usize, Vec3, Vec3, [f32; 2]),
    ) {
        for (i, v) in verts.iter().enumerate() {
            let start = v.weight_start as usize;
            let Some((first, rest)) =
                self.weights[start..start + v.weight_count as usize].split_first()
            else {
                emit(i, [0.; 3], v.normal, v.uv);
                continue;
            };
            let point = self.morphed_first_point(v, first, pose.morphs);
            // SAFETY: Caller guarantees SSE2 and validated bone indices.
            let (xyz, normal) =
                unsafe { x86_simd::prepared_vertex_sse2(point, v.normal, first, rest, pose) };
            emit(i, xyz, normal, v.uv);
        }
    }

    #[cfg(not(target_arch = "aarch64"))]
    fn skin_loop_scalar(
        &self,
        verts: &[Vertex],
        pose: Pose<'_>,
        mut emit: impl FnMut(usize, Vec3, Vec3, [f32; 2]),
    ) {
        if pose.morphs.is_some() {
            for (i, v) in verts.iter().enumerate() {
                let start = v.weight_start as usize;
                let Some((first, rest)) =
                    self.weights[start..start + v.weight_count as usize].split_first()
                else {
                    emit(i, [0.; 3], v.normal, v.uv);
                    continue;
                };
                let point = self.morphed_first_point(v, first, pose.morphs);
                let (xyz, normal) = prepared_vertex_scalar(point, v.normal, first, rest, pose);
                emit(i, xyz, normal, v.uv);
            }
        } else {
            for (i, v) in verts.iter().enumerate() {
                let start = v.weight_start as usize;
                let Some((first, rest)) =
                    self.weights[start..start + v.weight_count as usize].split_first()
                else {
                    emit(i, [0.; 3], v.normal, v.uv);
                    continue;
                };
                let (xyz, normal) = prepared_vertex_scalar(first.offset, v.normal, first, rest, pose);
                emit(i, xyz, normal, v.uv);
            }
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn weights_or_morphs_slice<T>(slice: &[T], start: usize, len: usize) -> &[T] {
    unsafe { slice.get_unchecked(start..start + len) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_weight_vertex_preserves_normal_and_uv_without_bones() {
        let normal = [0.0_f32, -1.0, 0.0];
        let uv = [0.25_f32, 0.75];
        let mut bytes = [0; 28];
        for (dst, value) in bytes
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(normal.into_iter().chain(uv))
        {
            dst.copy_from_slice(&value.to_le_bytes());
        }
        let pose = Pose {
            bones: &[],
            morphs: None,
            scale: 2.0,
        };
        let expected = [(0, [0.0; 3], normal, uv)];
        let mut rows = Vec::new();
        skin_raw(&bytes, 1, None, pose, |i, p, n, t| rows.push((i, p, n, t))).unwrap();
        assert_eq!(rows, expected);
        rows.clear();
        let surface = PreparedSurface::new(&bytes, 1, None).unwrap();
        surface
            .skin(1, pose, |i, p, n, t| rows.push((i, p, n, t)))
            .unwrap();
        assert_eq!(rows, expected);
    }

    fn test_bones() -> Vec<Bone> {
        (0..6)
            .map(|i| {
                let t = i as f32 + 0.23;
                Bone {
                    offset: [t, -t * 0.325, 2.5, f32::NAN],
                    matrix: [
                        [t.sin(), -t.cos(), t / 3., f32::NAN],
                        [t.cos(), t.sin(), -t / 7., f32::NAN],
                        [-t.sin(), t / 4., 1., f32::NAN],
                    ],
                }
            })
            .collect()
    }

    fn test_weights() -> Vec<Weight> {
        (0..6)
            .map(|i| Weight {
                bone: i,
                factor: (i + 1) as f32 / 21.,
                offset: [0.22, -9.42, i as f32],
            })
            .collect()
    }

    fn encode_raw_vertex(
        normal: Vec3,
        uv: [f32; 2],
        morphs: &[Morph],
        weights: &[Weight],
    ) -> Vec<u8> {
        let mut bytes = Vec::new();
        for f in normal.into_iter().chain(uv) {
            bytes.extend(f.to_le_bytes());
        }
        bytes.extend((weights.len() as i32).to_le_bytes());
        bytes.extend((morphs.len() as i32).to_le_bytes());
        for m in morphs {
            bytes.extend(m.index.to_le_bytes());
            for f in m.offset {
                bytes.extend(f.to_le_bytes());
            }
        }
        for w in weights {
            bytes.extend(w.bone.to_le_bytes());
            bytes.extend(w.factor.to_le_bytes());
            for f in w.offset {
                bytes.extend(f.to_le_bytes());
            }
        }
        bytes
    }

    #[test]
    fn simd_matches_scalar_across_weights_scales_and_edge_cases() {
        let bones = test_bones();
        let weights = test_weights();
        let points = [[-2., 3.23, 4.75], [0.0, -0.0, 0.0], [1e-6, -1e4, 0.125]];
        let normals = [
            [0.3, -0.8, 0.64],
            [0.0, 0.0, 1.0],
            [-0.5, 0.5, -std::f32::consts::FRAC_1_SQRT_2],
        ];
        let scales = [1.0_f32, -0.52, 0.0, 3.75];

        for &point in &points {
            for &normal in &normals {
                for &scale in &scales {
                    let pose = Pose {
                        bones: &bones,
                        morphs: None,
                        scale,
                    };
                    for count in 1..=weights.len() {
                        let expected = prepared_vertex_scalar(
                            point,
                            normal,
                            &weights[0],
                            &weights[1..count],
                            pose,
                        );
                        let got =
                            prepared_vertex(point, normal, &weights[0], &weights[1..count], pose);
                        assert_eq!(got, expected);
                    }
                }
            }
        }
    }

    #[test]
    fn prepared_surface_matches_skin_raw_with_morphs_multi_weights_and_non_unit_scale() {
        let bones = test_bones();
        let weights = test_weights();
        let morphs_v0 = [Morph {
            index: 0,
            offset: [0.5, -1.25, 0.75],
        }];
        let morphs_v1 = [
            Morph {
                index: 1,
                offset: [-0.25, 2.0, 0.125],
            },
            Morph {
                index: 2,
                offset: [1.5, 0.0, -0.5],
            },
        ];
        let mut bytes = Vec::new();
        // Zero-weight vertex
        bytes.extend(encode_raw_vertex([0.0, 1.0, 0.0], [0.1, 0.9], &[], &[]));
        // Single-weight + morph
        bytes.extend(encode_raw_vertex(
            [0.3, -0.8, 0.64],
            [0.25, 0.75],
            &morphs_v0,
            &weights[..1],
        ));
        // Two-weight (even rest = 1) + multiple morphs
        bytes.extend(encode_raw_vertex(
            [-0.6, 0.2, 0.77],
            [0.5, 0.5],
            &morphs_v1,
            &weights[..2],
        ));
        // Three-weight (pair in rest = 2)
        bytes.extend(encode_raw_vertex(
            [0.1, 0.2, -0.97],
            [0.8, 0.2],
            &morphs_v0,
            &weights[..3],
        ));
        // Four-weight (pair + remainder in rest = 3)
        bytes.extend(encode_raw_vertex(
            [-0.4, -0.7, 0.59],
            [0.0, 1.0],
            &morphs_v1,
            &weights[..4],
        ));
        // Six-weight (2 pairs + remainder in rest = 5)
        bytes.extend(encode_raw_vertex(
            [0.7, -0.1, 0.7],
            [0.9, 0.1],
            &morphs_v1,
            &weights[..6],
        ));

        let surface = PreparedSurface::new(&bytes, 6, None).unwrap();
        let morph_cache = [3_i32, 0, -4];
        for morphs in [None, Some(&morph_cache[..])] {
            for scale in [1.0_f32, -0.52, 0.0, 2.375] {
                let pose = Pose {
                    bones: &bones,
                    morphs,
                    scale,
                };
                let mut raw_out = Vec::new();
                skin_raw(&bytes, 6, None, pose, |i, p, n, uv| {
                    raw_out.push((i, p, n, uv))
                })
                .unwrap();
                let mut prep_out = Vec::new();
                surface
                    .skin(6, pose, |i, p, n, uv| prep_out.push((i, p, n, uv)))
                    .unwrap();
                assert_eq!(prep_out, raw_out);
            }
        }
    }
}

#[cfg(all(test, any(target_arch = "x86", target_arch = "x86_64")))]
mod x86_tests {
    use super::*;

    fn sample_bones() -> Vec<Bone> {
        (0..6)
            .map(|i| {
                let t = i as f32 + 0.23;
                Bone {
                    offset: [t, -t * 0.325, 2.5, f32::NAN],
                    matrix: [
                        [t.sin(), -t.cos(), t / 3., f32::NAN],
                        [t.cos(), t.sin(), -t / 7., f32::NAN],
                        [-t.sin(), t / 4., 1., f32::NAN],
                    ],
                }
            })
            .collect()
    }

    fn sample_weights() -> Vec<Weight> {
        (0..6)
            .map(|i| Weight {
                bone: i,
                factor: (i + 1) as f32 / 21.,
                offset: [0.22, -9.42, i as f32],
            })
            .collect()
    }

    #[test]
    fn x86_sse2_and_avx2_match_scalar_on_weighted_points_and_padded_rows() {
        let bones = sample_bones();
        let weights = sample_weights();
        let point = [-2., 3.23, 4.75];
        let normal = [0.3, -0.8, 0.64];
        for scale in [1.0_f32, -0.52, 0.0] {
            let pose = Pose {
                bones: &bones,
                morphs: None,
                scale,
            };
            for count in 1..=weights.len() {
                let expected =
                    prepared_vertex_scalar(point, normal, &weights[0], &weights[1..count], pose);
                if std::arch::is_x86_feature_detected!("sse2") {
                    let sse2 = unsafe {
                        x86_simd::prepared_vertex_sse2(
                            point,
                            normal,
                            &weights[0],
                            &weights[1..count],
                            pose,
                        )
                    };
                    assert_eq!(sse2, expected);
                }
                if std::arch::is_x86_feature_detected!("avx2") {
                    let avx2 = unsafe {
                        x86_simd::prepared_vertex_avx2(
                            point,
                            normal,
                            &weights[0],
                            &weights[1..count],
                            pose,
                        )
                    };
                    assert_eq!(avx2, expected);
                }
            }
        }
    }
}

#[cfg(all(test, target_arch = "aarch64"))]
mod neon_tests {
    use super::*;

    #[test]
    fn neon_matches_scalar_on_weighted_points_and_padded_rows() {
        let bones: Vec<_> = (0..6)
            .map(|i| {
                let t = i as f32 + 0.23;
                Bone {
                    offset: [t, -t * 0.325, 2.5, f32::NAN],
                    matrix: [
                        [t.sin(), -t.cos(), t / 3., f32::NAN],
                        [t.cos(), t.sin(), -t / 7., f32::NAN],
                        [-t.sin(), t / 4., 1., f32::NAN],
                    ],
                }
            })
            .collect();
        let weights: Vec<_> = (0..6)
            .map(|i| Weight {
                bone: i,
                factor: (i + 1) as f32 / 21.,
                offset: [0.22, -9.42, i as f32],
            })
            .collect();
        let point = [-2., 3.23, 4.75];
        let normal = [0.3, -0.8, 0.64];
        let pose = Pose {
            bones: &bones,
            morphs: None,
            scale: -0.52,
        };
        for count in 1..=weights.len() {
            let mut expected = [0.; 3];
            add_weight(&mut expected, point, &bones[0], weights[0].factor);
            for w in &weights[1..count] {
                add_weight(&mut expected, w.offset, &bones[w.bone as usize], w.factor);
            }
            let (p, n) = prepared_vertex(point, normal, &weights[0], &weights[1..count], pose);
            assert_eq!(p, expected.map(|x| x * pose.scale));
            assert_eq!(n, rotate(normal, &bones[0]));
        }
    }

    #[test]
    fn neon_pack_normal_matches_scalar_including_extremes() {
        let cases = [
            [0.0, 0.0, 0.0],
            [-0.0, 0.0, -0.0],
            [1.0, -1.0, 0.5],
            [0.3, -0.8, 0.64],
            [1e-7, -1e-7, std::f32::consts::FRAC_1_SQRT_2],
            [2.0, -2.0, 1e20],
            [-1e20, f32::INFINITY, f32::NEG_INFINITY],
            [f32::NAN, 0.999999, -0.999999],
        ];
        for n in cases {
            assert_eq!(pack_normal_neon(n), pack_normal_scalar(n), "normal {n:?}");
        }
    }
}
