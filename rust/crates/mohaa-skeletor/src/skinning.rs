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
// Bone rows contain four initialized lanes. The fourth lane is padding and is never emitted.
#[cfg(target_arch = "aarch64")]
#[inline]
fn prepared_vertex(
    first_point: Vec3,
    normal: Vec3,
    first: &Weight,
    rest: &[Weight],
    pose: Pose<'_>,
) -> (Vec3, Vec3) {
    use std::arch::aarch64::*;
    // Advanced SIMD is baseline on AArch64. vld1q_f32 accepts unaligned rows.
    unsafe {
        let rotate = |p: Vec3, b: &Bone| {
            let x = vmulq_n_f32(vld1q_f32(b.matrix[0].as_ptr()), p[0]);
            let y = vmulq_n_f32(vld1q_f32(b.matrix[1].as_ptr()), p[1]);
            let z = vmulq_n_f32(vld1q_f32(b.matrix[2].as_ptr()), p[2]);
            vaddq_f32(vaddq_f32(x, y), z)
        };
        let weighted = |p, w: &Weight| {
            let bone = &pose.bones[w.bone as usize];
            vmulq_n_f32(
                vaddq_f32(rotate(p, bone), vld1q_f32(bone.offset.as_ptr())),
                w.factor,
            )
        };
        let mut sum = vaddq_f32(vdupq_n_f32(0.), weighted(first_point, first));
        for w in rest {
            sum = vaddq_f32(sum, weighted(w.offset, w));
        }
        let mut xyz = [0.; 4];
        let mut n = [0.; 4];
        vst1q_f32(xyz.as_mut_ptr(), vmulq_n_f32(sum, pose.scale));
        vst1q_f32(
            n.as_mut_ptr(),
            rotate(normal, &pose.bones[first.bone as usize]),
        );
        ([xyz[0], xyz[1], xyz[2]], [n[0], n[1], n[2]])
    }
}

#[cfg(not(target_arch = "aarch64"))]
#[inline]
fn prepared_vertex(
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
/// R_VaoPackNormal from GL2. GL1 consumes the three float components directly.
pub fn pack_normal(n: Vec3) -> [i16; 4] {
    let [x, y, z] = n.map(|v| (v * 32767.0 + if v > 0.0 { 0.5 } else { -0.5 }) as i16);
    [x, y, z, 0]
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

#[derive(Debug, Clone)]
struct Vertex {
    max_bone: Option<u32>,
    max_morph: Option<u32>,
    weight_start: u32,
    weight_count: u32,
    morph_start: u32,
    morph_count: u32,
    normal: Vec3,
    uv: [f32; 2],
}

#[derive(Debug, Default, Clone)]
pub struct PreparedSurface {
    parsed_bytes: usize,
    vertices: Vec<Vertex>,
    weights: Vec<Weight>,
    morphs: Vec<Morph>,
}
fn index(n: usize) -> Result<u32> {
    n.try_into()
        .map_err(|_| Error("surface exceeds 32-bit offsets"))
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
        let mut max_bone = self.vertices.last().and_then(|v| v.max_bone);
        let mut max_morph = self.vertices.last().and_then(|v| v.max_morph);
        for _ in self.vertices.len()..count {
            let v = RawVertex::read(&mut rest)?;
            let weight_start = index(self.weights.len())?;
            let morph_start = index(self.morphs.len())?;
            let weight_count = index(v.weights().len())?;
            let morph_count = index(v.morphs().len())?;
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
            self.vertices.push(Vertex {
                weight_start,
                weight_count,
                morph_start,
                max_bone,
                max_morph,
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
        mut emit: impl FnMut(usize, Vec3, Vec3, [f32; 2]),
    ) -> Result<()> {
        let verts = self
            .vertices
            .get(..render_count)
            .ok_or(Error("invalid LOD count"))?;
        let Some(last) = verts.last() else {
            return Ok(());
        };
        if last
            .max_bone
            .is_some_and(|b| b == u32::MAX || b as usize >= pose.bones.len())
        {
            return Err(Error("missing bone"));
        }
        if let Some(cache) = pose.morphs
            && last.max_morph.is_some_and(|m| m as usize >= cache.len())
        {
            return Err(Error("missing morph"));
        }
        for (i, v) in verts.iter().enumerate() {
            let start = v.weight_start as usize;
            let Some((first, rest)) =
                self.weights[start..start + v.weight_count as usize].split_first()
            else {
                emit(i, [0.; 3], v.normal, v.uv);
                continue;
            };
            let mut point = first.offset;
            if let Some(cache) = pose.morphs {
                let mut total = [0.; 3];
                let start = v.morph_start as usize;
                for &m in &self.morphs[start..start + v.morph_count as usize] {
                    morph_sum(&mut total, m, cache[m.index as usize]);
                }
                point = std::array::from_fn(|j| total[j] + point[j]);
            }
            let (xyz, normal) = prepared_vertex(point, v.normal, first, rest, pose);
            emit(i, xyz, normal, v.uv);
        }
        Ok(())
    }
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
}
