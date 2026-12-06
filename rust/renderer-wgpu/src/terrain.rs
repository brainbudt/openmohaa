//! Full-resolution BSP terrain. The two binary triangle trees describe both
//! the diagonals and which parts of each height field are actually drawn.
use crate::world::{Bounds, Face, Vertex};
use rayon::prelude::*;
use std::array;

const HEADER_SIZE: usize = 12 + 28 * 8;
const PATCH_SIZE: usize = 388; // cTerraPatch_t includes three trailing padding bytes.
const TREE_NODES: usize = 63;
const LIGHTMAP_SIZE: usize = 128;

pub type TerrainDraw = Face;

#[derive(Default)]
pub struct TerrainMesh {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    /// One nonempty world-space draw per (shader, lightmap), with mesh-local indices.
    pub draws: Vec<TerrainDraw>,
}

fn word(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

pub fn parse_terrain(
    bsp: &[u8],
    version: i32,
    num_shaders: usize,
    num_lightmaps: usize,
) -> Result<TerrainMesh, &'static str> {
    if bsp.len() < HEADER_SIZE || !matches!(&bsp[..4], b"2015" | b"EALA") {
        return Err("invalid BSP terrain header");
    }
    let int = |at| i32::from_le_bytes(bsp[at..at + 4].try_into().unwrap());
    if !(17..=21).contains(&version) || int(4) != version {
        return Err("invalid BSP terrain version");
    }
    // qfiles.h's Q_GetLumpByVersion accounts for the old FOGS lump.
    let slot = 22 + usize::from(version <= 18);
    let entry = 12 + slot * 8;
    let length = usize::try_from(int(entry + 4)).map_err(|_| "negative terrain length")?;
    let mut mesh = TerrainMesh::default();
    if length == 0 {
        return Ok(mesh);
    }
    let start = usize::try_from(int(entry)).map_err(|_| "negative terrain offset")?;
    let end = start.checked_add(length).ok_or("terrain range overflow")?;
    if start < HEADER_SIZE || end > bsp.len() || !length.is_multiple_of(PATCH_SIZE) {
        return Err("invalid terrain lump layout");
    }
    // GL1's MAX_TERRAIN_TRIS / 4 bound also limits expansion of untrusted lumps.
    if length / PATCH_SIZE > 32766 / 4 {
        return Err("too many terrain patches");
    }

    let mut patches = Vec::with_capacity(length / PATCH_SIZE);
    for patch in bsp[start..end].as_chunks::<PATCH_SIZE>().0 {
        let shader = usize::from(word(patch, 40));
        let lm = word(patch, 42);
        let lightmap = (lm != u16::MAX && num_lightmaps != 0).then_some(usize::from(lm));
        if shader >= num_shaders || lightmap.is_some_and(|i| i >= num_lightmaps) {
            return Err("invalid terrain material index");
        }
        patches.push(((shader, lightmap), patch));
    }
    patches.sort_by_key(|&(key, _)| key);

    let tessellate_one = |((_shader, lightmap), patch): (
        (usize, Option<usize>),
        &[u8; PATCH_SIZE],
    )|
     -> Result<([Vertex; 81], Vec<u32>), &'static str> {
        let verts = build_patch_vertices(patch, lightmap.is_some())?;
        let mut local_indices = Vec::with_capacity(128 * 3);
        append_indices(&mut local_indices, patch, 0);
        Ok((verts, local_indices))
    };
    let built: Vec<([Vertex; 81], Vec<u32>)> = if patches.len() >= 8 {
        patches
            .par_iter()
            .copied()
            .map(tessellate_one)
            .collect::<Result<Vec<_>, _>>()?
    } else {
        patches
            .iter()
            .copied()
            .map(tessellate_one)
            .collect::<Result<Vec<_>, _>>()?
    };

    let total_verts = built.len() * 81;
    let total_indices: usize = built.iter().map(|(_, idxs)| idxs.len()).sum();
    mesh.vertices.reserve(total_verts);
    mesh.indices.reserve(total_indices);

    let mut cursor = 0usize;
    for group in patches.chunk_by(|a, b| a.0 == b.0) {
        let ((shader, lightmap), _) = group[0];
        let first_vertex = mesh.vertices.len();
        let first_index = mesh.indices.len() as u32;
        for (verts, local_indices) in &built[cursor..cursor + group.len()] {
            let base = mesh.vertices.len() as u32;
            mesh.vertices.extend_from_slice(verts);
            mesh.indices.extend(local_indices.iter().map(|&i| base + i));
        }
        cursor += group.len();
        let end_index = mesh.indices.len() as u32;
        if end_index != first_index {
            mesh.draws.push(Face {
                shader,
                lightmap,
                indices: first_index..end_index,
                bounds: Bounds::of(&mesh.vertices[first_vertex..]),
            });
        }
    }
    Ok(mesh)
}

fn build_patch_vertices(patch: &[u8], lit: bool) -> Result<[Vertex; 81], &'static str> {
    let scale = usize::from(patch[1]);
    if scale == 0 || (lit && usize::from(patch[2].max(patch[3])) + 8 * scale >= LIGHTMAP_SIZE) {
        return Err("invalid terrain lightmap footprint");
    }
    let x0 = (patch[36] as i8) as f32 * 64.;
    let y0 = (patch[37] as i8) as f32 * 64.;
    let z0 = (word(patch, 38) as i16) as f32;

    // Corner order on disk is 00, 01, 10, 11 (X first). GL1 subtracts the
    // same whole texture repeat from all four corners before interpolation.
    let mut corners = [[0.; 2]; 4];
    for (i, uv) in corners.iter_mut().flatten().enumerate() {
        let at = 4 + 4 * i;
        *uv = f32::from_le_bytes(patch[at..at + 4].try_into().unwrap());
        if !uv.is_finite() {
            return Err("nonfinite terrain UV");
        }
    }
    for axis in 0..2 {
        let origin = corners
            .iter()
            .map(|p| p[axis])
            .fold(f32::INFINITY, f32::min)
            .floor();
        for corner in &mut corners {
            corner[axis] -= origin;
            if !corner[axis].is_finite() {
                return Err("terrain UV range overflow");
            }
        }
    }
    let lerp = |a: f32, b: f32, t: f32| a * (1. - t) + b * t;
    let mut out = [Vertex::default(); 81];
    for y in 0..9 {
        for x in 0..9 {
            let s = x as f32 / 8.;
            let t = y as f32 / 8.;
            let uv = array::from_fn(|i| {
                lerp(
                    lerp(corners[0][i], corners[2][i], s),
                    lerp(corners[1][i], corners[3][i], s),
                    t,
                )
            });
            out[y * 9 + x] = Vertex {
                xyz: [
                    x0 + 64. * x as f32,
                    y0 + 64. * y as f32,
                    z0 + 2. * f32::from(patch[304 + y * 9 + x]),
                ],
                uv,
                lm: [
                    (f32::from(patch[2]) + 0.5 + (x * scale) as f32) / LIGHTMAP_SIZE as f32,
                    (f32::from(patch[3]) + 0.5 + (y * scale) as f32) / LIGHTMAP_SIZE as f32,
                ],
                color: [255; 4],
            };
        }
    }
    Ok(out)
}

fn append_indices(out: &mut Vec<u32>, patch: &[u8], base: u32) {
    let roots = if patch[0] & 0x80 == 0 {
        [[80, 0, 72], [0, 80, 8]]
    } else {
        [[8, 72, 80], [72, 8, 0]]
    };
    for (tree, mut tri) in roots.into_iter().enumerate() {
        if patch[0] & 0x40 != 0 {
            tri.swap(0, 1);
        }
        let start = 52 + tree * TREE_NODES * 2;
        split_triangle(out, &patch[start..start + TREE_NODES * 2], 1, tri, base);
    }
}

// R_SplitTri numbers nodes from 1. The packed parent's 0x2000 and 0x1000
// bits hide its left and right children. All 8 height bits are elevation.
fn split_triangle(out: &mut Vec<u32>, tree: &[u8], node: usize, [a, b, c]: [u32; 3], base: u32) {
    if node > TREE_NODES {
        out.extend([base + a, base + b, base + c]);
        return;
    }
    let flags = word(tree, (node - 1) * 2);
    let middle = (a + b) / 2;
    if flags & 0x2000 == 0 {
        split_triangle(out, tree, node * 2, [b, c, middle], base);
    }
    if flags & 0x1000 == 0 {
        split_triangle(out, tree, node * 2 + 1, [c, a, middle], base);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bsp(version: i32) -> Vec<u8> {
        let mut bsp = vec![0; HEADER_SIZE + PATCH_SIZE];
        bsp[..4].copy_from_slice(b"2015");
        bsp[4..8].copy_from_slice(&version.to_le_bytes());
        let at = 12 + (22 + usize::from(version <= 18)) * 8;
        bsp[at..at + 4].copy_from_slice(&(HEADER_SIZE as i32).to_le_bytes());
        bsp[at + 4..at + 8].copy_from_slice(&(PATCH_SIZE as i32).to_le_bytes());
        bsp[HEADER_SIZE + 1] = 2;
        bsp
    }

    #[test]
    fn versions_coordinates_and_winding() {
        for version in [17, 18, 19, 21] {
            let mut b = bsp(version);
            let p = &mut b[HEADER_SIZE..];
            p[2..4].copy_from_slice(&[10, 20]);
            p[36..38].copy_from_slice(&[254, 3]);
            p[38..40].copy_from_slice(&(-50i16).to_le_bytes());
            p[304 + 40] = 255;
            for (j, uv) in [-2.5f32, 1., -2., 3., -1., 2., 1.5, 6.].iter().enumerate() {
                p[4 + 4 * j..8 + 4 * j].copy_from_slice(&uv.to_le_bytes());
            }
            for flags in [0, 0x40, 0x80, 0xc0] {
                b[HEADER_SIZE] = flags;
                let mesh = parse_terrain(&b, version, 1, 1).unwrap();
                let v = mesh.vertices[40];
                assert_eq!(v.xyz, [128., 448., 460.]);
                assert_eq!(v.uv, [2., 2.]);
                assert_eq!(v.lm, [18.5 / 128., 28.5 / 128.]);
                assert_eq!(mesh.indices.len(), 128 * 3);
                for tri in mesh.indices.as_chunks::<3>().0 {
                    let [a, b, c] = [tri[0], tri[1], tri[2]].map(|i| mesh.vertices[i as usize].xyz);
                    let area = (b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1]);
                    assert_eq!(area, if flags & 0x40 == 0 { -4096. } else { 4096. });
                }
            }
        }
    }

    #[test]
    fn holes_follow_the_selected_root_and_child() {
        let mut b = bsp(19);
        // Delete the whole second root and the left subtree of the first.
        b[HEADER_SIZE + 52 + 126 + 1] = 0x30;
        b[HEADER_SIZE + 53] = 0x20;
        for (flags, expected) in [
            (0, [0., 256.]),
            (0x40, [0., 0.]),
            (0x80, [256., 0.]),
            (0xc0, [0., 256.]),
        ] {
            b[HEADER_SIZE] = flags;
            let mesh = parse_terrain(&b, 19, 1, 1).unwrap();
            assert_eq!(mesh.indices.len(), 32 * 3);
            let drawn: Vec<_> = mesh
                .indices
                .iter()
                .map(|&i| mesh.vertices[i as usize])
                .collect();
            let bounds = Bounds::of(&drawn);
            assert_eq!(&bounds.0[..2], &expected, "flags {flags}");
        }
    }

    #[test]
    fn malformed_lumps_and_materials() {
        let mut b = bsp(19);
        assert!(parse_terrain(&b[..b.len() - 1], 19, 1, 1).is_err());
        assert!(parse_terrain(&b, 18, 1, 1).is_err());
        assert!(parse_terrain(&b, 19, 0, 1).is_err());
        b[HEADER_SIZE + 42] = 1;
        assert!(parse_terrain(&b, 19, 1, 1).is_err());
        assert_eq!(parse_terrain(&b, 19, 1, 0).unwrap().draws[0].lightmap, None);
        b[HEADER_SIZE + 1] = 0;
        assert!(parse_terrain(&b, 19, 1, 0).is_err());
    }
}
