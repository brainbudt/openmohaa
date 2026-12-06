//! Full-resolution BSP terrain. The two binary triangle trees describe both
//! the diagonals and which parts of each height field are actually drawn.
use crate::world::{Bounds, Face, Vertex};
use rayon::prelude::*;
use std::array;

const HEADER_SIZE: usize = 12 + 28 * 8;
const PATCH_SIZE: usize = 388; // cTerraPatch_t includes three trailing padding bytes.
const TREE_NODES: usize = 63;
const NODES_PER_PATCH: usize = TREE_NODES * 2;
const LIGHTMAP_SIZE: usize = 128;

pub type TerrainDraw = Face;

/// Per-patch bounds and mesh-local index range enabling per-patch frustum/PVS culling.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TerrainChunk {
    pub bounds: Bounds,
    pub first_index: u32,
    pub index_count: u32,
    pub group_idx: usize,
}

#[derive(Default)]
pub struct TerrainMesh {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    /// One nonempty world-space draw per (shader, lightmap), with mesh-local indices.
    pub draws: Vec<TerrainDraw>,
    /// Per-patch bounds and mesh-local index spans (`group_idx` indexes `draws`).
    #[allow(dead_code)]
    pub chunks: Vec<TerrainChunk>,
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

    let build_verts = |((_shader, lightmap), patch): (
        (usize, Option<usize>),
        &[u8; PATCH_SIZE],
    )|
     -> Result<([Vertex; 81], bool), &'static str> {
        build_patch_vertices(patch, lightmap.is_some())
    };
    let patch_verts: Vec<([Vertex; 81], bool)> = if patches.len() >= 8 {
        patches
            .par_iter()
            .copied()
            .map(build_verts)
            .collect::<Result<Vec<_>, _>>()?
    } else {
        patches
            .iter()
            .copied()
            .map(build_verts)
            .collect::<Result<Vec<_>, _>>()?
    };

    // Lossless coplanar bintree collapse with crack-free ROAM diamond propagation across
    // both interior diagonals and cross-patch borders.
    let (must_split, empty) = compute_coplanar_split_masks(&patches, &patch_verts);

    let build_indices = |(pi, &(_, patch)): (usize, &TerrainPatchRef<'_>)| {
        let base_node = pi * NODES_PER_PATCH;
        let mut local_indices = Vec::with_capacity(64 * 3);
        append_collapsed_indices(
            &mut local_indices,
            patch,
            &must_split[base_node..base_node + NODES_PER_PATCH],
            &empty[base_node..base_node + NODES_PER_PATCH],
            0,
        );
        local_indices
    };
    let built_indices: Vec<Vec<u32>> = if patches.len() >= 8 {
        patches
            .par_iter()
            .enumerate()
            .map(build_indices)
            .collect()
    } else {
        patches.iter().enumerate().map(build_indices).collect()
    };

    let total_verts = patch_verts.len() * 81;
    let total_indices: usize = built_indices.iter().map(Vec::len).sum();
    mesh.vertices.reserve(total_verts);
    mesh.indices.reserve(total_indices);
    mesh.chunks.reserve(patches.len());

    let mut cursor = 0usize;
    for group in patches.chunk_by(|a, b| a.0 == b.0) {
        let ((shader, lightmap), _) = group[0];
        let first_vertex = mesh.vertices.len();
        let first_index = mesh.indices.len() as u32;
        let group_idx = mesh.draws.len();
        for offset in 0..group.len() {
            let (verts, _) = &patch_verts[cursor + offset];
            let local_indices = &built_indices[cursor + offset];
            let base = mesh.vertices.len() as u32;
            let chunk_first = mesh.indices.len() as u32;
            mesh.vertices.extend_from_slice(verts);
            mesh.indices.extend(local_indices.iter().map(|&i| base + i));
            if !local_indices.is_empty() {
                let mut chunk_bounds = Bounds([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
                for &li in local_indices {
                    let p = verts[li as usize].xyz;
                    for (k, &coord) in p.iter().enumerate() {
                        chunk_bounds.0[k] = chunk_bounds.0[k].min(coord);
                        chunk_bounds.1[k] = chunk_bounds.1[k].max(coord);
                    }
                }
                mesh.chunks.push(TerrainChunk {
                    bounds: chunk_bounds,
                    first_index: chunk_first,
                    index_count: local_indices.len() as u32,
                    group_idx,
                });
            }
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

fn build_patch_vertices(patch: &[u8], lit: bool) -> Result<([Vertex; 81], bool), &'static str> {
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
    // Bilinear UV interpolation is strictly affine across a triangle iff the cross term vanishes.
    let uv_is_affine = (0..2).all(|axis| {
        let cross = corners[0][axis] - corners[2][axis] - corners[1][axis] + corners[3][axis];
        cross.abs() <= 1e-5
    });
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
    Ok((out, uv_is_affine))
}

fn patch_roots(flags: u8) -> [[u32; 3]; 2] {
    let mut roots = if flags & 0x80 == 0 {
        [[80, 0, 72], [0, 80, 8]]
    } else {
        [[8, 72, 80], [72, 8, 0]]
    };
    if flags & 0x40 != 0 {
        roots[0].swap(0, 1);
        roots[1].swap(0, 1);
    }
    roots
}

fn build_tree_tris(root: [u32; 3]) -> [[u32; 3]; TREE_NODES] {
    let mut tris = [[0u32; 3]; TREE_NODES];
    tris[0] = root;
    for node in 1..=31 {
        let [a, b, c] = tris[node - 1];
        let middle = (a + b) / 2;
        tris[node * 2 - 1] = [b, c, middle];
        tris[node * 2] = [c, a, middle];
    }
    tris
}

type WorldVertKey = (i32, i32, i32);
type BorderEdgeKey = (WorldVertKey, WorldVertKey);

type TerrainPatchRef<'a> = ((usize, Option<usize>), &'a [u8; PATCH_SIZE]);

/// Computes crack-free per-node `must_split` and `empty` masks across all patches.
/// A bintree node is collapsed into a single parent triangle only when:
/// 1. Its UV mapping is strictly affine across the patch,
/// 2. Its entire subtree has no deleted hole triangles,
/// 3. Every interior vertex in its subtree is strictly coplanar (`2 * h[m] == h[a] + h[b]`), and
/// 4. Its base/hypotenuse neighbor (both interior and across patch borders) is also unsplit,
///    guaranteeing a conformal triangulation with zero T-junction cracks.
fn compute_coplanar_split_masks(
    patches: &[TerrainPatchRef<'_>],
    patch_verts: &[([Vertex; 81], bool)],
) -> (Vec<bool>, Vec<bool>) {
    let total_nodes = patches.len() * NODES_PER_PATCH;
    let mut must_split = vec![false; total_nodes];
    let mut empty = vec![false; total_nodes];
    let mut base_neighbor = vec![u32::MAX; total_nodes];
    let mut border_edges: Vec<(BorderEdgeKey, u32)> = Vec::with_capacity(patches.len() * 28);

    for (pi, (&(_, patch), &(_, uv_is_affine))) in patches.iter().zip(patch_verts).enumerate() {
        let roots = patch_roots(patch[0]);
        let heights = &patch[304..385];
        let px = i32::from(patch[36] as i8);
        let py = i32::from(patch[37] as i8);
        let pz = i32::from(word(patch, 38) as i16);
        let base_node = pi * NODES_PER_PATCH;

        let tree_tris = [build_tree_tris(roots[0]), build_tree_tris(roots[1])];

        // 1. Bottom-up coplanarity + hole analysis per bintree.
        for tree in 0..2 {
            let tree_bytes = &patch[52 + tree * TREE_NODES * 2..52 + (tree + 1) * TREE_NODES * 2];
            let tris = &tree_tris[tree];
            for node in (1..=TREE_NODES).rev() {
                let flags = word(tree_bytes, (node - 1) * 2);
                let left_del = flags & 0x2000 != 0;
                let right_del = flags & 0x1000 != 0;
                let idx = base_node + tree * TREE_NODES + (node - 1);
                if left_del && right_del {
                    empty[idx] = true;
                    must_split[idx] = false;
                } else if left_del || right_del {
                    let surviving_empty = if node <= 31 {
                        let child_idx = if left_del {
                            base_node + tree * TREE_NODES + (node * 2)
                        } else {
                            base_node + tree * TREE_NODES + (node * 2 - 1)
                        };
                        empty[child_idx]
                    } else {
                        false
                    };
                    if surviving_empty {
                        empty[idx] = true;
                        must_split[idx] = false;
                    } else {
                        empty[idx] = false;
                        must_split[idx] = true;
                    }
                } else {
                    let (left_empty, right_empty, child_split) = if node <= 31 {
                        let l = base_node + tree * TREE_NODES + (node * 2 - 1);
                        let r = base_node + tree * TREE_NODES + (node * 2);
                        (empty[l], empty[r], must_split[l] || must_split[r])
                    } else {
                        (false, false, false)
                    };
                    if left_empty && right_empty {
                        empty[idx] = true;
                        must_split[idx] = false;
                    } else if left_empty || right_empty {
                        empty[idx] = false;
                        must_split[idx] = true;
                    } else {
                        let [a, b, _] = tris[node - 1];
                        let m = (a + b) / 2;
                        let ha = i32::from(heights[a as usize]);
                        let hb = i32::from(heights[b as usize]);
                        let hm = i32::from(heights[m as usize]);
                        let coplanar = uv_is_affine && (2 * hm == ha + hb);
                        empty[idx] = false;
                        must_split[idx] = child_split || !coplanar;
                    }
                }
            }
        }

        // 2. Pair interior diamonds at each depth by unique midpoint, and collect patch-border edges.
        for depth in 0..6u32 {
            let mut mid_owner = [u8::MAX; 81];
            let start_node = 1usize << depth;
            let end_node = 1usize << (depth + 1);
            for (tree, tris) in tree_tris.iter().enumerate() {
                for node in start_node..end_node {
                    let local = tree * TREE_NODES + (node - 1);
                    let [a, b, _] = tris[node - 1];
                    let (ax, ay) = (a % 9, a / 9);
                    let (bx, by) = (b % 9, b / 9);
                    let is_border = (ax == 0 && bx == 0)
                        || (ax == 8 && bx == 8)
                        || (ay == 0 && by == 0)
                        || (ay == 8 && by == 8);
                    let gid = (base_node + local) as u32;
                    if !is_border {
                        let m = ((a + b) / 2) as usize;
                        if mid_owner[m] == u8::MAX {
                            mid_owner[m] = local as u8;
                        } else {
                            let other_gid = (base_node + usize::from(mid_owner[m])) as u32;
                            base_neighbor[gid as usize] = other_gid;
                            base_neighbor[other_gid as usize] = gid;
                        }
                    } else if !empty[gid as usize] {
                        let wa = (
                            px + ax as i32,
                            py + ay as i32,
                            pz + 2 * i32::from(heights[a as usize]),
                        );
                        let wb = (
                            px + bx as i32,
                            py + by as i32,
                            pz + 2 * i32::from(heights[b as usize]),
                        );
                        let key = if wa <= wb { (wa, wb) } else { (wb, wa) };
                        border_edges.push((key, gid));
                    }
                }
            }
        }
    }

    // 3. Pair cross-patch border hypotenuses sharing identical 3D world endpoints.
    border_edges.sort_unstable_by_key(|&(k, _)| k);
    let mut i = 0usize;
    while i < border_edges.len() {
        let key = border_edges[i].0;
        let mut j = i + 1;
        while j < border_edges.len() && border_edges[j].0 == key {
            j += 1;
        }
        let count = j - i;
        if count == 2 {
            let a = border_edges[i].1;
            let b = border_edges[i + 1].1;
            base_neighbor[a as usize] = b;
            base_neighbor[b as usize] = a;
        } else if count > 2 {
            // Link any multi-patch overlap in a cycle so splits propagate to all sharing patches.
            for k in 0..count {
                let a = border_edges[i + k].1;
                let b = border_edges[i + (k + 1) % count].1;
                base_neighbor[a as usize] = b;
            }
        }
        i = j;
    }

    // 4. ROAM diamond split propagation: if a triangle splits, its base neighbor and all
    //    ancestors of that neighbor must also split so zero T-junctions can ever exist.
    let mut queue: Vec<u32> = must_split
        .iter()
        .enumerate()
        .filter_map(|(id, &s)| s.then_some(id as u32))
        .collect();
    while let Some(id) = queue.pop() {
        let nb = base_neighbor[id as usize];
        if nb == u32::MAX {
            continue;
        }
        let nbi = nb as usize;
        if !empty[nbi] && !must_split[nbi] {
            must_split[nbi] = true;
            queue.push(nb);
            let nb_patch = nbi / NODES_PER_PATCH;
            let nb_rem = nbi % NODES_PER_PATCH;
            let nb_tree = nb_rem / TREE_NODES;
            let node = nb_rem % TREE_NODES + 1;
            let mut parent = node / 2;
            while parent >= 1 {
                let pid = nb_patch * NODES_PER_PATCH + nb_tree * TREE_NODES + (parent - 1);
                if must_split[pid] {
                    break;
                }
                must_split[pid] = true;
                queue.push(pid as u32);
                parent /= 2;
            }
        }
    }

    (must_split, empty)
}

fn append_collapsed_indices(
    out: &mut Vec<u32>,
    patch: &[u8],
    must_split: &[bool],
    empty: &[bool],
    base: u32,
) {
    let roots = patch_roots(patch[0]);
    for (tree, tri) in roots.into_iter().enumerate() {
        let start = 52 + tree * TREE_NODES * 2;
        let node_off = tree * TREE_NODES;
        split_triangle_collapsed(
            out,
            &patch[start..start + TREE_NODES * 2],
            &must_split[node_off..node_off + TREE_NODES],
            &empty[node_off..node_off + TREE_NODES],
            1,
            tri,
            base,
        );
    }
}

// R_SplitTri numbers nodes from 1. The packed parent's 0x2000 and 0x1000
// bits hide its left and right children. All 8 height bits are elevation.
fn split_triangle_collapsed(
    out: &mut Vec<u32>,
    tree: &[u8],
    must_split: &[bool],
    empty: &[bool],
    node: usize,
    [a, b, c]: [u32; 3],
    base: u32,
) {
    if node > TREE_NODES {
        out.extend([base + a, base + b, base + c]);
        return;
    }
    if empty[node - 1] {
        return;
    }
    let flags = word(tree, (node - 1) * 2);
    let left_del = flags & 0x2000 != 0;
    let right_del = flags & 0x1000 != 0;
    if !must_split[node - 1] {
        out.extend([base + a, base + b, base + c]);
        return;
    }
    let middle = (a + b) / 2;
    if !left_del {
        split_triangle_collapsed(
            out,
            tree,
            must_split,
            empty,
            node * 2,
            [b, c, middle],
            base,
        );
    }
    if !right_del {
        split_triangle_collapsed(
            out,
            tree,
            must_split,
            empty,
            node * 2 + 1,
            [c, a, middle],
            base,
        );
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
            // Flat coplanar surviving quadrant collapses losslessly to 1 triangle covering the
            // exact same area (32 * 4096) and bounds as 32 uncollapsed leaves.
            assert_eq!(mesh.indices.len(), 3);
            let drawn: Vec<_> = mesh
                .indices
                .iter()
                .map(|&i| mesh.vertices[i as usize])
                .collect();
            let bounds = Bounds::of(&drawn);
            assert_eq!(&bounds.0[..2], &expected, "flags {flags}");
            let area: f32 = mesh
                .indices
                .as_chunks::<3>()
                .0
                .iter()
                .map(|tri| {
                    let [a, b, c] = [tri[0], tri[1], tri[2]].map(|i| mesh.vertices[i as usize].xyz);
                    (b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1])
                })
                .sum();
            assert_eq!(
                area,
                if flags & 0x40 == 0 {
                    -32. * 4096.
                } else {
                    32. * 4096.
                }
            );
            assert_eq!(mesh.chunks.len(), 1);
            assert_eq!(mesh.chunks[0].index_count, 3);
            assert_eq!(mesh.chunks[0].group_idx, 0);
        }
    }

    #[test]
    fn coplanar_collapse_is_lossless_and_crack_free_across_patch_borders() {
        // Two adjacent patches: patch 0 at x=[0..512] is completely flat; patch 1 at x=[512..1024]
        // has a single elevated vertex right on the interior near the shared x=512 border.
        let mut b = vec![0u8; HEADER_SIZE + PATCH_SIZE * 2];
        b[..4].copy_from_slice(b"2015");
        b[4..8].copy_from_slice(&19i32.to_le_bytes());
        let at = 12 + 22 * 8;
        b[at..at + 4].copy_from_slice(&(HEADER_SIZE as i32).to_le_bytes());
        b[at + 4..at + 8].copy_from_slice(&((PATCH_SIZE * 2) as i32).to_le_bytes());

        // Patch 0: flat at x=0, y=0
        b[HEADER_SIZE + 1] = 2;
        b[HEADER_SIZE + 36] = 0;
        b[HEADER_SIZE + 37] = 0;

        // Patch 1: x=8 (x0=512), y=0, with an elevated vertex on the shared border (x=0, y=4 -> idx 36).
        let p1 = HEADER_SIZE + PATCH_SIZE;
        b[p1 + 1] = 2;
        b[p1 + 36] = 8;
        b[p1 + 37] = 0;
        // Elevate the shared border vertex (512, 256) on BOTH patches so they form a continuous
        // ridge along x=512, plus an interior bump at patch 1 (x=1, y=4 -> idx 37).
        b[HEADER_SIZE + 304 + 4 * 9 + 8] = 20;
        b[p1 + 304 + 4 * 9] = 20;
        b[p1 + 304 + 4 * 9 + 1] = 30;

        let mesh = parse_terrain(&b, 19, 1, 1).unwrap();
        assert_eq!(mesh.chunks.len(), 2);
        // Collapsed mesh uses far fewer than 256 triangles (2 * 128).
        assert!(mesh.indices.len() < 256 * 3);
        assert!(mesh.indices.len() > 4 * 3);

        // Verify zero T-junctions on the shared x=512 border: every border edge from patch 0
        // matches the exact same unordered 3D edge from patch 1!
        let mut border_edges_p0: Vec<((i32, i32), (i32, i32))> = Vec::new();
        let mut border_edges_p1: Vec<((i32, i32), (i32, i32))> = Vec::new();
        for (ci, chunk) in mesh.chunks.iter().enumerate() {
            let slice =
                &mesh.indices[chunk.first_index as usize..(chunk.first_index + chunk.index_count) as usize];
            for tri in slice.as_chunks::<3>().0 {
                let pts = tri.map(|idx| mesh.vertices[idx as usize].xyz);
                for e in 0..3 {
                    let u = pts[e];
                    let v = pts[(e + 1) % 3];
                    if (u[0] - 512.).abs() < 1e-3 && (v[0] - 512.).abs() < 1e-3 {
                        let a = (u[1].round() as i32, u[2].round() as i32);
                        let b_pt = (v[1].round() as i32, v[2].round() as i32);
                        let edge = if a <= b_pt { (a, b_pt) } else { (b_pt, a) };
                        if ci == 0 {
                            border_edges_p0.push(edge);
                        } else {
                            border_edges_p1.push(edge);
                        }
                    }
                }
            }
        }
        border_edges_p0.sort();
        border_edges_p1.sort();
        assert!(!border_edges_p0.is_empty());
        assert_eq!(border_edges_p0, border_edges_p1);

        // Verify single completely flat patch collapses to exactly 2 triangles (6 indices).
        let flat = bsp(19);
        let flat_mesh = parse_terrain(&flat, 19, 1, 1).unwrap();
        assert_eq!(flat_mesh.indices.len(), 6);
        assert_eq!(flat_mesh.chunks.len(), 1);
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
