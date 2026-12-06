use mohaa_cm::{AreaPortals, CollisionMap};
use std::ops::Range;

fn ints(values: &[i32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

fn floats(values: &[f32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

fn fixture(version: i32) -> (Vec<u8>, [Range<usize>; 16]) {
    let mut lumps = [const { Vec::new() }; 16];
    lumps[0] = vec![0; 140];
    lumps[0][64..72].copy_from_slice(&ints(&[1024, 1]));
    for axis in 0..3 {
        for sign in [-1.0, 1.0] {
            let mut plane = [0.0, 0.0, 0.0, 10.0];
            plane[axis] = sign;
            lumps[1].extend(floats(&plane));
        }
    }
    lumps[1].extend(floats(&[1.0, 0.0, 0.0, 0.0]));
    lumps[6] = ints(&[0, 0]);
    let leaf_size = if version == 17 { 14 } else { 16 };
    let mut leaf = vec![0; leaf_size];
    leaf[11] = 1;
    lumps[8].extend(ints(&leaf));
    leaf[0] = 1;
    leaf[1] = 1;
    leaf[10] = 1;
    lumps[8].extend(ints(&leaf));
    lumps[9] = ints(&[6, -1, -2, -10, -10, -10, 10, 10, 10]);
    for plane in 0..6 {
        lumps[11].extend(ints(&[plane, 0, 0]));
    }
    lumps[12] = ints(&[0, 6, 0]);
    for _ in 0..2 {
        lumps[13].extend(floats(&[-10.0, -10.0, -10.0, 10.0, 10.0, 10.0]));
        lumps[13].extend(ints(&[0, 0, 0, 1]));
    }
    lumps[14] = b"{\n\"classname\" \"worldspawn\"\n}\n\0".to_vec();
    lumps[15] = [ints(&[2, 1]), vec![1, 3]].concat();

    let mut bsp = vec![0; 12 + 28 * 8];
    bsp[..4].copy_from_slice(if version >= 20 { b"EALA" } else { b"2015" });
    bsp[4..8].copy_from_slice(&version.to_le_bytes());
    let ranges = std::array::from_fn(|index| {
        let slot = index + usize::from(version <= 18 && index > 12);
        let offset = bsp.len();
        let length = lumps[index].len();
        bsp[12 + slot * 8..20 + slot * 8].copy_from_slice(&ints(&[offset as i32, length as i32]));
        bsp.extend_from_slice(&lumps[index]);
        offset..offset + length
    });
    (bsp, ranges)
}

#[test]
fn versioned_layout_and_exact_brush_results() {
    let zero = [0.0; 3];
    for version in 17..=21 {
        let (bytes, _) = fixture(version);
        let map = CollisionMap::from_bsp_bytes(&bytes).unwrap();
        assert_eq!(map.version(), version);
        assert_eq!(map.point_leafnum([0.0, 0.0, 0.0]), 0);
        assert_eq!(map.point_leafnum([-0.01, 0.0, 0.0]), 1);
        assert_eq!(map.point_contents([10.0, 0.0, 0.0], 0), 1);
        assert_eq!(map.point_contents([10.001, 0.0, 0.0], 0), 0);
        assert_eq!(map.point_contents(zero, 1), 1);
        assert_eq!(map.models()[1].mins, [-11.0; 3]);
        assert_eq!(map.models()[1].maxs, [11.0; 3]);
        assert_eq!(map.cluster_pvs(0), Some(&[1][..]));
        assert_eq!(map.cluster_pvs(1), Some(&[3][..]));
        assert_eq!(map.num_areas(), 2);
        assert!(map.entity_string().contains("worldspawn"));

        let hit = map.box_trace([20.0, 0.0, 0.0], zero, zero, zero, 0, 1, false);
        assert_eq!(hit.fraction, 9.875 / 20.0);
        assert_eq!(hit.endpos, [10.125, 0.0, 0.0]);
        assert_eq!(hit.plane.normal, [1.0, 0.0, 0.0]);
        assert_eq!(hit.plane.dist, 10.0);
        assert_eq!(hit.plane.plane_type, 0);
        assert_eq!(hit.surface_flags, 1024);
        assert_eq!(hit.contents, 1);
        assert!(!hit.startsolid && !hit.allsolid);

        let escaping = map.box_trace(zero, [20.0, 0.0, 0.0], zero, zero, 1, 1, false);
        assert!(escaping.startsolid && !escaping.allsolid);
        assert_eq!(escaping.fraction, 1.0);
        assert!(!map.sight_trace(zero, [20.0, 0.0, 0.0], zero, zero, 1, 1));

        let enclosed = map.box_trace(zero, [1.0, 0.0, 0.0], zero, zero, 0, 1, false);
        assert!(enclosed.startsolid && enclosed.allsolid);
        assert_eq!(enclosed.fraction, 0.0);
        assert_eq!(enclosed.contents, 0);

        let stationary = map.box_trace(zero, zero, zero, zero, 0, 1, false);
        assert!(stationary.startsolid && stationary.allsolid);
        assert_eq!(stationary.contents, 1);
        assert!(map.sight_trace([20.0; 3], zero, zero, zero, 0, 2));

        let rim = map.box_trace(
            [10.25, 0.0, 0.0],
            [10.0625, 0.0, 0.0],
            zero,
            zero,
            0,
            1,
            false,
        );
        assert_eq!(rim.fraction, 0.125 / 0.1875);
        let capsule = map.box_trace(
            [0.0, 20.0, 0.0],
            zero,
            [-3.0, -1.0, -4.0],
            [3.0, 1.0, 4.0],
            1,
            1,
            true,
        );
        assert_eq!(capsule.endpos, [0.0, 13.125, 0.0]);
    }
}

#[test]
fn malformed_bsp_and_no_visibility() {
    let (mut bytes, ranges) = fixture(21);
    bytes[12 + 15 * 8 + 4..12 + 16 * 8].copy_from_slice(&0_i32.to_le_bytes());
    let map = CollisionMap::from_bsp_bytes(&bytes).unwrap();
    assert_eq!(map.cluster_pvs(0), Some(&[255; 32][..]));
    assert_eq!(map.cluster_pvs(1), map.cluster_pvs(0));

    let (mut bytes, _) = fixture(21);
    assert!(CollisionMap::from_bsp_bytes(&bytes[..bytes.len() - 1]).is_err());
    bytes[ranges[9].start + 4..ranges[9].start + 8].copy_from_slice(&0_i32.to_le_bytes());
    assert!(CollisionMap::from_bsp_bytes(&bytes).is_err());

    let (mut bytes, _) = fixture(17);
    bytes[ranges[6].start..ranges[6].start + 4].copy_from_slice(&1_i32.to_le_bytes());
    assert!(CollisionMap::from_bsp_bytes(&bytes).is_err());
}

#[test]
fn portals_keep_parallel_references_and_transitive_connections() {
    let mut portals = AreaPortals::new(3);
    assert!(!portals.areas_connected(0, 2));
    portals.adjust_area_portal_state(0, 1, true);
    portals.adjust_area_portal_state(1, 2, true);
    assert!(portals.areas_connected(0, 2));
    portals.adjust_area_portal_state(1, 0, true);
    portals.adjust_area_portal_state(0, 1, false);
    assert!(portals.areas_connected(2, 0));
    portals.adjust_area_portal_state(1, 0, false);
    assert!(!portals.areas_connected(0, 2));
    assert!(portals.areas_connected(1, 2));
    portals.reset();
    assert!(!portals.areas_connected(1, 2));
    assert!(portals.areas_connected(2, 2));
    assert!(!portals.areas_connected(-1, 2));
}

#[test]
fn epsilon_edges_and_diagonal_miss() {
    let (bytes, _) = fixture(19);
    let map = CollisionMap::from_bsp_bytes(&bytes).unwrap();
    let zero = [0.0; 3];
    let start = [20.0, 0.0, 0.0];
    let at_epsilon = [10.125, 0.0, 0.0];
    let corner_miss = [0.0, 30.0, 0.0];
    for end in [at_epsilon, corner_miss] {
        let trace = map.box_trace(start, end, zero, zero, 0, 1, false);
        assert_eq!(trace.fraction, 1.0);
        assert_eq!(
            trace,
            map.box_trace_scalar(start, end, zero, zero, 0, 1, false)
        );
        assert!(map.sight_trace(start, end, zero, zero, 0, 1));
    }
    let closer = [f32::from_bits(at_epsilon[0].to_bits() - 1), 0.0, 0.0];
    let hit = map.box_trace(start, closer, zero, zero, 0, 1, false);
    assert!(hit.fraction < 1.0);
    assert_eq!(hit.endpos, at_epsilon);
    assert!(!map.sight_trace(start, closer, zero, zero, 0, 1));
}

#[test]
fn built_in_transparent_fence_affects_rays_only() {
    let (mut bytes, ranges) = fixture(19);
    let start = ranges[0].start;
    let fence = 0x2000_i32;
    bytes[start + 68..start + 72].copy_from_slice(&fence.to_le_bytes());
    bytes[start + 76..start + 83].copy_from_slice(b"ignore\0");
    let map = CollisionMap::from_bsp_bytes(&bytes).unwrap();
    let zero = [0.0; 3];
    let from = [20.0, 0.0, 0.0];
    assert_eq!(map.point_contents(zero, 0), fence);
    assert_eq!(
        map.box_trace(from, zero, zero, zero, 0, fence, false)
            .fraction,
        1.0
    );
    assert!(map.sight_trace(from, zero, zero, zero, 0, fence));
    assert!(!map.sight_trace(from, zero, [-1.0; 3], [1.0; 3], 0, fence));
}

#[test]
fn conservative_oblique_projection_covers_box_corners_and_rotated_capsule() {
    use mohaa_cm::plane_offset;
    let n = [-0.6, 0.8, 0.0];
    let e = [8.0, 4.0, 64.0];
    let projection = plane_offset(n, e, None);
    assert!(projection < 9.0);
    for x in [-e[0], e[0]] {
        for y in [-e[1], e[1]] {
            assert!((x * n[0] + y * n[1]).abs() <= projection);
        }
    }
    let capsule = plane_offset(n, e, Some((4.0, [0.0, 60.0, 0.0])));
    assert!((52.0..57.0).contains(&capsule));
}

#[test]
fn moving_patch_bounds_keep_grazing_and_crossing_sweeps() {
    use mohaa_cm::patch_bounds_reject;
    let patch = [[-1.0; 3], [1.0; 3]];
    for axis in 0..3 {
        let mut sweep = [[-20.0; 3], [20.0; 3]];
        assert!(!patch_bounds_reject(sweep, patch));
        sweep[0][axis] = 1.125;
        assert!(!patch_bounds_reject(sweep, patch));
        sweep[0][axis] += 0.001;
        assert!(patch_bounds_reject(sweep, patch));
        sweep[0][axis] = -20.0;
        sweep[1][axis] = -1.126;
        assert!(patch_bounds_reject(sweep, patch));
    }
}

#[test]
fn oblique_world_split_preserves_grazing_hits_and_duplicate_brush_order() {
    let (mut bytes, ranges) = fixture(19);
    let split = ranges[1].start + 6 * 16;
    bytes[split..split + 16].copy_from_slice(&floats(&[0.6, 0.8, 0.0, 0.0]));
    let map = CollisionMap::from_bsp_bytes(&bytes).unwrap();
    let extents = [2.0, 3.0, 4.0];
    assert!(map.traversal_offset(0, extents, None, [40.0; 3], [50.0; 3]) < 4.0);
    assert_eq!(
        map.traversal_offset(0, extents, None, [10.0; 3], [11.0; 3]),
        2048.0
    );
    for capsule in [false, true] {
        for y in [0.0, 11.99, 12.0, 12.125, 13.0, 13.125, 40.0] {
            for (start, end) in [(40.0, 6.0), (6.0, 40.0), (-40.0, 40.0)] {
                let from = [start, y, 0.0];
                let to = [end, y, 0.0];
                let mins = extents.map(|x| -x);
                assert_eq!(
                    map.box_trace(from, to, mins, extents, 0, 1, capsule),
                    map.box_trace_scalar(from, to, mins, extents, 0, 1, capsule)
                );
            }
        }
    }
}

fn append_lump(bytes: &mut Vec<u8>, index: usize, data: &[u8]) {
    // All geometry fixtures below use v19.
    let offset = bytes.len();
    bytes[12 + 8 * index..20 + 8 * index]
        .copy_from_slice(&ints(&[offset as i32, data.len() as i32]));
    bytes.extend_from_slice(data);
}

#[test]
fn sampled_fence_wraps_uvs_and_uses_lsb_first_rows() {
    use mohaa_cm::FenceMask;
    let (mut bytes, ranges) = fixture(19);
    let fence = 0x2000;
    bytes[ranges[0].start + 68..ranges[0].start + 72].copy_from_slice(&ints(&[fence]));
    let mut equations = vec![0; 32];
    equations.extend(floats(&[0., 1., 0., 0., 0., 0., 1., 0.]));
    append_lump(&mut bytes, 10, &equations);
    let side = ranges[11].start + 12 + 8; // positive X face
    bytes[side..side + 4].copy_from_slice(&ints(&[1]));
    let mut map = CollisionMap::from_bsp_bytes(&bytes).unwrap();
    assert!(FenceMask::new(2, 2, vec![]).is_none());
    assert!(map.set_fence_mask(0, FenceMask::new(2, 2, vec![0b1001]).unwrap()));
    let zero = [0.; 3];
    for (y, z, solid) in [
        (0.25, 0.25, true),
        (0.75, 0.25, false),
        (-0.25, -0.25, true),
        (-1.75, -0.25, false),
    ] {
        let start = [20., y, z];
        let end = [0., y, z];
        assert_eq!(
            map.box_trace(start, end, zero, zero, 1, fence, false)
                .fraction
                < 1.,
            solid
        );
        assert_eq!(map.sight_trace(start, end, zero, zero, 1, fence), !solid);
    }
}

#[test]
fn equal_fraction_brush_tie_preserves_first_shader_and_contents() {
    let (mut bytes, ranges) = fixture(19);
    let mut shaders = bytes[ranges[0].clone()].to_vec();
    shaders.extend_from_within(..);
    shaders[140 + 64..140 + 72].copy_from_slice(&ints(&[32, 2]));
    append_lump(&mut bytes, 0, &shaders);
    let mut sides = bytes[ranges[11].clone()].to_vec();
    for plane in 0..6 {
        sides.extend(ints(&[plane, 1, 0]));
    }
    append_lump(&mut bytes, 11, &sides);
    let model = ranges[13].start + 40 + 36;
    bytes[model..model + 4].copy_from_slice(&ints(&[2]));
    for (first, expected) in [(true, (0, 1024, 1)), (false, (1, 32, 2))] {
        let brushes = if first {
            [0, 6, 0, 6, 6, 1]
        } else {
            [6, 6, 1, 0, 6, 0]
        };
        append_lump(&mut bytes, 12, &ints(&brushes));
        let map = CollisionMap::from_bsp_bytes(&bytes).unwrap();
        let hit = map.box_trace([20., 0., 0.], [0.; 3], [0.; 3], [0.; 3], 1, 3, false);
        assert_eq!(hit.fraction, 9.875 / 20.);
        assert_eq!((hit.shader_num, hit.surface_flags, hit.contents), expected);
        assert!(!map.sight_trace([20., 0., 0.], [0.; 3], [0.; 3], [0.; 3], 1, 3));
    }
}

#[test]
fn rotated_capsule_changes_support_for_sweep_and_position() {
    use mohaa_cm::Capsule;
    let (bytes, _) = fixture(19);
    let map = CollisionMap::from_bsp_bytes(&bytes).unwrap();
    let start = [30., 0., 0.];
    let end = [0.; 3];
    let mins = [-1., -1., -6.];
    let maxs = [1., 1., 6.];
    let vertical = map.box_trace(start, end, mins, maxs, 1, 1, true);
    let capsule = Capsule {
        radius: 1.,
        offset: [-5., 0., 0.],
    };
    let rotated = map.oriented_capsule_trace(start, end, mins, maxs, 1, 1, capsule);
    assert_eq!(vertical.fraction, 18.875 / 30.);
    assert_eq!(rotated.fraction, 13.875 / 30.);
    let p = [15., 0., 0.];
    let inside = map.oriented_capsule_trace(p, p, mins, maxs, 1, 1, capsule);
    assert!(inside.startsolid && inside.allsolid);
    assert!(!map.oriented_capsule_sight_trace(p, start, mins, maxs, 1, 1, capsule));
    assert!(!map.box_trace(p, p, mins, maxs, 1, 1, true).startsolid);
}

#[test]
fn patch_from_bsp_blocks_the_front_and_tests_stationary_overlap() {
    let (mut bytes, ranges) = fixture(19);
    let mut surface = [0; 27];
    surface[2] = 2;
    surface[4] = 9;
    surface[24] = 3;
    surface[25] = 3;
    append_lump(&mut bytes, 3, &ints(&surface));
    let mut verts = Vec::new();
    for y in 0..3 {
        for x in 0..3 {
            verts.extend(floats(&[50. + 10. * x as f32, 10. * y as f32, 0.]));
            verts.extend([0; 32]);
        }
    }
    append_lump(&mut bytes, 4, &verts);
    append_lump(&mut bytes, 7, &ints(&[0]));
    bytes[ranges[8].start + 36..ranges[8].start + 40].copy_from_slice(&ints(&[1]));
    bytes[ranges[13].start + 68..ranges[13].start + 72].copy_from_slice(&ints(&[1]));
    let map = CollisionMap::from_bsp_bytes(&bytes).unwrap();
    let from = [65., 5., 10.];
    let to = [65., 5., -10.];
    let zero = [0.; 3];
    for model in [0, 1] {
        let ray = map.box_trace(from, to, zero, zero, model, 1, false);
        assert_eq!(ray.fraction, 9.875 / 20.);
        assert_eq!(ray.plane.normal, [0., 0., 1.]);
        assert_eq!(ray.surface_flags, 1024);
        assert!(map.sight_trace(to, from, zero, zero, model, 1));
        assert!(!map.sight_trace(from, to, zero, zero, model, 1));
        let hit = map.box_trace(from, to, [-2.; 3], [2.; 3], model, 1, false);
        assert_eq!(hit.fraction, 7.875 / 20.);
        let p = [65., 5., 1.];
        let pos = map.box_trace(p, p, [-2.; 3], [2.; 3], model, 1, false);
        assert!(pos.startsolid && pos.allsolid);
        assert!(map.sight_trace([75., 5., 10.], [75., 5., -10.], zero, zero, model, 1));
    }
}

#[test]
fn curved_grid_subdivides_and_terrain_triangles_respect_holes_and_winding() {
    use mohaa_cm::FacetMesh;
    let mut controls = Vec::new();
    for y in 0..3 {
        for x in 0..3 {
            controls.push([
                x as f32 * 10.,
                y as f32 * 10.,
                if x == 1 { 32. } else { 0. },
            ]);
        }
    }
    let mesh = FacetMesh::patch(3, 3, &controls, 1.).unwrap();
    let hit = mesh.trace([10., 7., 30.], [10., 7., 0.], [0.; 3]);
    assert!((hit.endpos[2] - 16.).abs() < 0.2);
    assert!(FacetMesh::patch(3, 5, &controls, 1.).is_none());
    let vertices = [[0., 0., 0.], [64., 0., 0.], [64., 64., 0.], [0., 64., 0.]];
    for (diagonal, front, open) in [
        (false, [12., 50.], [50., 12.]),
        (true, [50., 50.], [12., 12.]),
    ] {
        let mesh = FacetMesh::terrain_quad(vertices, diagonal, [true, false], false);
        let trace = |p: [f32; 2]| mesh.trace([p[0], p[1], 40.], [p[0], p[1], -40.], [0.; 3]);
        assert_eq!(trace(front).fraction, 39.875 / 80.);
        assert_eq!(trace(open).fraction, 1.);
        let p = [front[0], front[1], -1.];
        assert!(mesh.trace(p, p, [0.; 3]).allsolid);
        assert!(mesh.sight_trace([80.; 3], [90.; 3], [0.; 3]));
        let reverse = FacetMesh::terrain_quad(vertices, diagonal, [true, false], true);
        assert!(
            reverse
                .trace(
                    [front[0], front[1], -40.],
                    [front[0], front[1], 40.],
                    [0.; 3]
                )
                .plane
                .normal[2]
                < 0.
        );
    }
}

#[test]
fn terrain_bsp_height_scale_and_tree_holes() {
    let (mut bytes, ranges) = fixture(19);
    let mut terrain = vec![0; 388];
    terrain[36] = 2;
    terrain[38..40].copy_from_slice(&100i16.to_le_bytes());
    terrain[304..385].fill(10);
    append_lump(&mut bytes, 23, &[0, 0]);
    bytes[ranges[8].start + 52..ranges[8].start + 56].copy_from_slice(&ints(&[1]));
    let zero = [0.; 3];
    for neighbor in [0, 0x80] {
        terrain[0] = neighbor;
        for (mask, open) in [(0u16, false), (0x3000, true)] {
            for word in terrain[52..304].as_chunks_mut::<2>().0 {
                word.copy_from_slice(&mask.to_le_bytes());
            }
            append_lump(&mut bytes, 22, &terrain);
            let map = CollisionMap::from_bsp_bytes(&bytes).unwrap();
            let from = [150., 30., 140.];
            let to = [150., 30., 100.];
            assert_eq!(map.sight_trace(from, to, zero, zero, 0, 1), open);
            if !open {
                assert_eq!(
                    map.box_trace(from, to, zero, zero, 0, 1, false).endpos[2],
                    120.125
                );
            }
        }
    }
}

#[test]
fn capsule_caps_and_rounded_edges_on_facets() {
    use mohaa_cm::{Capsule, FacetMesh};
    let mesh = FacetMesh::terrain_quad(
        [[0., 0., 0.], [64., 0., 0.], [64., 64., 0.], [0., 64., 0.]],
        false,
        [true, true],
        false,
    );
    let start = [32., 32., 12.];
    let end = [32., 32., -12.];
    let upright = Capsule {
        radius: 2.,
        offset: [0., 0., 4.],
    };
    let rotated = Capsule {
        radius: 2.,
        offset: [4., 0., 0.],
    };
    assert_eq!(
        mesh.capsule_trace(start, end, upright).fraction,
        5.875 / 24.
    );
    assert!((mesh.capsule_trace(start, end, rotated).fraction - 9.875 / 24.).abs() < 1e-6);
    // The swept bounding box overlaps the corner, but the spherical cap misses it.
    let corner = [-1.75, -1.75, 5.];
    assert!(
        mesh.capsule_trace(corner, [-1.75, -1.75, -5.], rotated)
            .fraction
            < 1.
    );
    let ball = Capsule {
        radius: 2.,
        offset: [0.; 3],
    };
    assert_eq!(
        mesh.capsule_trace(corner, [-1.75, -1.75, -5.], ball)
            .fraction,
        1.
    );
    let p = [32., 32., 1.];
    let overlap = mesh.capsule_trace(p, p, ball);
    assert!(overlap.allsolid && overlap.startsolid);
}

#[test]
fn terrain_z_bounds_reject_and_bottom_sphere_capsule_match_c() {
    let (mut bytes, ranges) = fixture(19);
    let mut terrain = vec![0; 388];
    terrain[36] = 2;
    terrain[38..40].copy_from_slice(&100i16.to_le_bytes());
    // Flat height=10 -> surface at z = 100 + 2*10 = 120, patch Z bounds = [100, 120].
    terrain[304..385].fill(10);
    append_lump(&mut bytes, 22, &terrain);
    append_lump(&mut bytes, 23, &[0, 0]);
    bytes[ranges[8].start + 52..ranges[8].start + 56].copy_from_slice(&ints(&[1]));
    let map = CollisionMap::from_bsp_bytes(&bytes).unwrap();
    let zero = [0.; 3];

    // Below patch Z bounds (z <= 100): rejected even though within 32 units of z = 120.
    let below = map.box_trace([150., 30., 95.], [150., 30., 90.], zero, zero, 0, 1, false);
    assert_eq!(below.fraction, 1.0);
    assert!(!below.startsolid && !below.allsolid);

    // Inside [100, 120] and within 32 units below surface plane -> startsolid.
    let inside = map.box_trace(
        [150., 30., 110.],
        [150., 30., 105.],
        zero,
        zero,
        0,
        1,
        false,
    );
    assert!(inside.startsolid && inside.allsolid);
    assert_eq!(inside.fraction, 0.0);

    // Terrain traces on world model (model 0) run regardless of brushmask, matching C.
    let zero_mask = map.box_trace(
        [150., 30., 140.],
        [150., 30., 100.],
        zero,
        zero,
        0,
        0,
        false,
    );
    assert_eq!(zero_mask.endpos[2], 120.125);
    assert!(!map.sight_trace([150., 30., 140.], [150., 30., 100.], zero, zero, 0, 0));

    // Upright capsule (mins=[-15,-15,0], maxs=[15,15,72]) uses bottom sphere (r=15) at z+15.
    let cap = map.box_trace(
        [150., 30., 140.],
        [150., 30., 100.],
        [-15., -15., 0.],
        [15., 15., 72.],
        0,
        1,
        true,
    );
    assert!((cap.endpos[2] - 120.125).abs() < 1e-3);
    assert_eq!(cap.plane.normal, [0., 0., 1.]);
}

#[test]
fn patch_capsule_uses_box_bounds_and_handles_pinched_grid() {
    let (mut bytes, ranges) = fixture(19);
    // Two patches: one flat quad (0) and one pinched/collapsed-edge grid (1).
    let mut surfaces = Vec::new();
    for i in 0..2 {
        let mut s = [0i32; 27];
        s[2] = 2; // MST_PATCH
        s[3] = i * 9;
        s[4] = 9;
        s[24] = 3;
        s[25] = 3;
        surfaces.extend(ints(&s));
    }
    append_lump(&mut bytes, 3, &surfaces);
    let mut verts = Vec::new();
    // Patch 0: flat patch at z=0, x in [50,70], y in [0,20]
    for y in 0..3 {
        for x in 0..3 {
            verts.extend(floats(&[50. + 10. * x as f32, 10. * y as f32, 0.]));
            verts.extend([0; 32]);
        }
    }
    // Patch 1: pinched top row (all x=100, y=0) at z=50
    for y in 0..3 {
        for x in 0..3 {
            let p = if y == 0 {
                [100., 0., 50.]
            } else {
                [100. + 10. * x as f32, 10. * y as f32, 50.]
            };
            verts.extend(floats(&p));
            verts.extend([0; 32]);
        }
    }
    append_lump(&mut bytes, 4, &verts);
    append_lump(&mut bytes, 7, &ints(&[0, 1]));
    bytes[ranges[8].start + 36..ranges[8].start + 40].copy_from_slice(&ints(&[2]));
    let map = CollisionMap::from_bsp_bytes(&bytes).unwrap();

    // C's cm_patch.c traces patches with box offsets even when cylinder=true.
    let mins = [-15., -15., 0.];
    let maxs = [15., 15., 72.];
    let from = [65., 5., 10.];
    let to = [65., 5., -10.];
    let box_hit = map.box_trace(from, to, mins, maxs, 0, 1, false);
    let cap_hit = map.box_trace(from, to, mins, maxs, 0, 1, true);
    assert_eq!(cap_hit, box_hit);

    // Pinched patch still collides on its valid lower triangle and doesn't panic.
    let pinched_hit = map.box_trace(
        [110., 15., 60.],
        [110., 15., 40.],
        [0.; 3],
        [0.; 3],
        0,
        1,
        false,
    );
    assert!((pinched_hit.endpos[2] - 50.125).abs() < 1e-3);
}

#[test]
fn parallel_patch_generation_matches_all_patches_and_reports_earliest_error() {
    use mohaa_cm::BspError;

    let patch_count = 32usize;
    let (mut bytes, ranges) = fixture(19);
    let mut surfaces = Vec::new();
    let mut verts = Vec::new();
    let mut leaf_surfaces = Vec::new();

    for p in 0..patch_count {
        let mut s = [0i32; 27];
        s[2] = 2; // MST_PATCH
        s[3] = (p * 9) as i32;
        s[4] = 9;
        s[24] = 3;
        s[25] = 3;
        surfaces.extend(ints(&s));
        leaf_surfaces.push(p as i32);

        let x0 = 50.0 + (p as f32) * 40.0;
        let z0 = (p as f32) * 2.0;
        for y in 0..3 {
            for x in 0..3 {
                let bump = if x == 1 && y == 1 { 8.0 } else { 0.0 };
                verts.extend(floats(&[x0 + 10.0 * x as f32, 10.0 * y as f32, z0 + bump]));
                verts.extend([0; 32]);
            }
        }
    }

    append_lump(&mut bytes, 3, &surfaces);
    append_lump(&mut bytes, 4, &verts);
    append_lump(&mut bytes, 7, &ints(&leaf_surfaces));
    bytes[ranges[8].start + 36..ranges[8].start + 40].copy_from_slice(&ints(&[patch_count as i32]));
    bytes[ranges[13].start + 68..ranges[13].start + 72]
        .copy_from_slice(&ints(&[patch_count as i32]));

    let map = CollisionMap::from_bsp_bytes(&bytes).unwrap();
    let zero = [0.0; 3];
    for p in 0..patch_count {
        let x = 50.0 + (p as f32) * 40.0 + 10.0;
        let z = (p as f32) * 2.0;
        let hit = map.box_trace(
            [x, 10.0, z + 30.0],
            [x, 10.0, z - 20.0],
            zero,
            zero,
            0,
            1,
            false,
        );
        assert!(hit.fraction < 1.0, "missed parallel patch {p}");
        assert!(hit.endpos[2] >= z && hit.endpos[2] <= z + 9.0);
    }

    // Corrupt two patches in parallel batch and ensure deterministic earliest-index error.
    let mut bad_surfaces = surfaces;
    for bad_idx in [2usize, 25usize] {
        let off = bad_idx * 108 + 96;
        bad_surfaces[off..off + 4].copy_from_slice(&4i32.to_le_bytes()); // invalid even width
    }
    append_lump(&mut bytes, 3, &bad_surfaces);
    assert_eq!(
        CollisionMap::from_bsp_bytes(&bytes).err(),
        Some(BspError::Record("patch grid", 2))
    );
}
