use super::{cull::*, terrain::*, *};
use std::mem::MaybeUninit;

const PLANES: Planes = [[2., 0., 0., 0.], [0.; 4], [0.; 4], [0.; 4]];
const UNIT: [Vec3; 3] = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];

#[test]
fn sphere_support_respects_plane_length_and_tangent_points() {
    assert!(sphere_out(&PLANES, [-11., 0., 0.], 10.));
    assert!(!sphere_out(&PLANES, [-10., 0., 0.], 10.));
    assert!(!sphere_out(&PLANES, [2., 0., 0.], 0.));
    assert!(!sphere_out(&PLANES, [-20., 0., 0.], -1.));
    assert!(!sphere_out(&PLANES, [f32::NAN, 0., 0.], 1.));
    assert!(!sphere_out(&[[0., 0., 0., 10.]; 4], [0.; 3], 0.));
}

#[test]
fn scaled_oriented_box_matches_maximum_over_all_corners() {
    let axes = [[0., -3., 1.], [2., 0., -1.], [-1., 0., 0.]];
    let extent = [3., 9., 2.];
    let normal = [1., 2., 3.];
    let mut maximum = f32::NEG_INFINITY;
    for mask in 0..8 {
        let mut pt = [0.; 3];
        for j in 0..3 {
            let signed = if mask & (1 << j) == 0 {
                -extent[j]
            } else {
                extent[j]
            };
            for i in 0..3 {
                pt[i] += axes[j][i] * signed;
            }
        }
        maximum = maximum.max((0..3).map(|i| pt[i] * normal[i]).sum());
    }
    let mut planes = [[1., 2., 3., maximum]; 4];
    assert!(!box_out(&planes, [0.; 3], axes, extent.map(f64::from)));
    planes[1][3] += 1.;
    assert!(box_out(&planes, [0.; 3], axes, extent.map(f64::from)));
    assert!(!box_out(
        &planes,
        [f32::NAN; 3],
        axes,
        extent.map(f64::from)
    ));
}

#[test]
fn moved_bone_extends_model_beyond_animation_sphere() {
    let far = [-30., 0., 0.];
    let bone = Bone {
        origin: [40., 0., 0.],
        axes: UNIT,
    };
    assert!(sphere_out(&PLANES, far, 5.));
    assert!(!posed_box_out(
        &PLANES,
        far,
        UNIT,
        -2.,
        1.,
        [0.; 3],
        [bone].into_iter()
    ));
    assert!(posed_box_out(
        &PLANES,
        [-100., 0., 0.],
        UNIT,
        -2.,
        1.,
        [0.; 3],
        [bone].into_iter()
    ));
    // For tag output at zero, a non-zero load origin can hide an equal,
    // opposite bone translation. Skinning still sees that translation.
    assert!(!posed_box_out(
        &PLANES,
        far,
        UNIT,
        1.,
        0.,
        [-40., 0., 0.],
        [Bone {
            origin: [0.; 3],
            axes: UNIT
        }]
        .into_iter()
    ));
    assert!(!posed_box_out(
        &PLANES,
        far,
        UNIT,
        2.,
        1.,
        [0.; 3],
        std::iter::empty()
    ));
}

#[test]
fn uncertified_surface_disables_pose_rejection() {
    let mut raw = vec![0u8; 48];
    raw[20..24].copy_from_slice(&1i32.to_ne_bytes());
    raw[32..36].copy_from_slice(&1f32.to_ne_bytes());
    raw[36..40].copy_from_slice(&(-7f32).to_ne_bytes());
    assert_eq!(offset_bound(&raw, 1), Some(7.));
    assert_eq!(offset_bound(&raw[..47], 1), None);
    raw[24] = 1;
    assert_eq!(offset_bound(&raw, 1), None);
    raw[24] = 0;
    for invalid in [2f32, f32::INFINITY, f32::NAN] {
        raw[32..36].copy_from_slice(&invalid.to_ne_bytes());
        assert_eq!(offset_bound(&raw, 1), None);
    }
}

#[test]
fn visible_props_clear_between_views_and_keep_unreferenced_placements() {
    let mut props = VisibleProps::new(131);
    for i in 0..131 {
        if i != 3 && i != 130 {
            props.reference(i);
        }
    }
    props.finish_map();
    let capacity = props.ids.capacity();
    props.begin_view();
    for i in [129, 64, 64, 0, 3, 900] {
        props.mark(i);
    }
    assert_eq!(props.finish_view(), &[0, 3, 64, 129, 130]);
    props.begin_view();
    props.mark(63);
    assert_eq!(props.finish_view(), &[3, 63, 130]);
    assert_eq!(props.ids.capacity(), capacity);
    props.view = u64::MAX;
    props.begin_view();
    props.mark(64);
    assert_eq!(props.finish_view(), &[3, 64, 130]);
}

#[test]
fn no_leaf_references_submits_the_whole_map() {
    let mut props = VisibleProps::new(3);
    props.finish_map();
    props.begin_view();
    assert_eq!(props.finish_view(), &[0, 1, 2]);
}

#[test]
fn repeated_placements_prepare_once_and_apply_independent_scale() {
    let mut poses = Poses::default();
    let mut prepared = 0;
    for i in 0..2763 {
        let model = i % 21;
        let radius = poses.prepared(model).unwrap_or_else(|| {
            prepared += 1;
            let value = (model + 1) as f32;
            poses.store(model, value);
            value
        });
        let scale = if i % 2 == 0 { 0.5 } else { 2. };
        assert_eq!(radius * scale, (model + 1) as f32 * scale);
    }
    assert_eq!(prepared, 21);
}

#[test]
fn owner_uses_tiki_and_surface_and_invalidates_reused_addresses() {
    let mut models = Models::default();
    models.record(1, 12, 2, 100, Some(1.));
    models.record(2, 12, 3, 100, Some(2.));
    models.record(1, 12, 4, 100, Some(5.)); // original linear search finds the first
    assert_eq!(models.owner(1, 12), Some((2, 100)));
    assert_eq!(models.owner(2, 12), Some((3, 100)));
    assert_eq!(models.bound(1), Some(5.));
    models.record(1, 15, 5, 123, None);
    assert_eq!(models.bound(1), None);
    models.forget(1);
    assert_eq!(models.owner(1, 12), None);
    models.record(1, 12, 0, 999, Some(0.));
    assert_eq!(models.owner(1, 12), Some((0, 999)));
    assert_eq!(models.owner(2, 12), Some((3, 100)));
}

#[test]
fn split_matches_gl2_tangencies_and_high_bit() {
    let mut l = [Light::default(); 32];
    for (i, x) in [(0, -2.), (1, 0.), (2, 2.), (31, 0.5)] {
        l[i] = Light {
            origin: [x, 0., 0.],
            radius: 2.,
        };
    }
    let high = 1 << 31;
    assert_eq!(split(&l, high | 7, [1., 0., 0.], 0.), [high | 6, high | 3]);
    assert_eq!(split(&l, high, [1., 0., 0.], 0.), [high, high]);
}

#[test]
fn shared_faces_union_masks_in_first_leaf_order() {
    let mut f = WorldFaces::new(31);
    for (surface, leaf, mask) in [(10, 1, 0), (20, 1, 4), (10, 2, 8), (10, 3, 2)] {
        f.mark(LitFace {
            surface,
            leaf,
            mask,
        });
    }
    assert_eq!(
        f.faces
            .iter()
            .map(|f| (f.surface, f.leaf, f.mask))
            .collect::<Vec<_>>(),
        [(10, 1, 10), (20, 1, 4)]
    );
    f.mark(LitFace {
        surface: 31,
        leaf: 1,
        mask: 3,
    });
    assert_eq!(f.faces.len(), 2);
    f.stamp = u32::MAX;
    f.clear();
    f.mark(LitFace {
        surface: 10,
        leaf: 9,
        mask: 1,
    });
    assert_eq!((f.faces.len(), f.faces[0].mask), (1, 1));
}

#[test]
fn atlas_masks_stay_stable_across_portals_only_for_shared_faces() {
    let mut faces = WorldFaces::new(31);
    for (surface, leaf) in [(10, 1), (10, 2), (20, 1), (30, 1), (30, 2)] {
        faces.reference(surface, leaf);
    }
    for (surface, mask) in [(10, 1), (20, 2), (30, 0)] {
        faces.mark(LitFace {
            surface,
            leaf: 1,
            mask,
        });
    }
    let masks: Vec<_> = faces.finish(7).iter().map(|f| f.mask).collect();
    assert_eq!(masks, [7, 2, 0]);
    faces.clear();
    faces.mark(LitFace {
        surface: 10,
        leaf: 2,
        mask: 4,
    });
    assert_eq!(faces.finish(7)[0].mask, 7);
}

#[test]
fn terrain_checks_interior_links_height_faces_and_lightmap() {
    let mut p = Patch {
        v_head: 1,
        t_head: 1,
        nv: 3,
        nt: 1,
        lightmap: 0,
        lm_scale: 0.,
        lm_x: 0.,
        lm_y: 0.,
    };
    let mut slots = [0, 2, 3, 0];
    let mut xyz = [10., 20., 30.];
    let mut points = [1, 3, 2];
    let mut draw = true;
    let mut geometry = Geometry::default();
    macro_rules! prepare {
        () => {
            geometry.prepare(
                p,
                slots.len(),
                2,
                |i| {
                    let i = i as usize;
                    (
                        slots[i],
                        Vertex {
                            xyz,
                            uv: [0.; 2],
                            lm: [0.5; 2],
                        },
                    )
                },
                |_| (0, points, draw),
            )
        };
    }
    assert_eq!(prepare!(), Some(()));
    assert_eq!(geometry.indices, [0, 2, 1]);
    assert_eq!(prepare!(), Some(()));
    xyz[2] = 29.;
    assert_eq!(prepare!(), Some(()));
    assert_eq!(geometry.packed[1].xyz[2], 29.);
    slots = [0, 3, 0, 2]; // unchanged head and counts
    assert_eq!(prepare!(), Some(()));
    assert_eq!(geometry.indices, [0, 1, 2]);
    points = [3, 1, 2];
    assert_eq!(prepare!(), Some(()));
    assert_eq!(geometry.indices, [1, 0, 2]);
    draw = false;
    assert_eq!(prepare!(), Some(()));
    assert!(geometry.indices.is_empty());
    p.lightmap = 4;
    p.lm_scale = 0.25;
    p.lm_x = -1.;
    assert_eq!(prepare!(), Some(()));
    assert_eq!(geometry.packed[0].lm, [1.5, 5.]);
    assert_eq!(prepare!(), Some(()));
    points = [1, 2, 4];
    draw = true;
    assert_eq!(prepare!(), None); // triangle references a missing slot
    slots = [0, 3, 0, 0];
    p.nv = 2;
    points = [1, 3, 2];
    assert_eq!(prepare!(), None); // slot 2 was only in the previous geometry
    slots[1] = 0;
    assert_eq!(prepare!(), None); // old slots beyond the first mismatched link need not exist
}

#[test]
fn terrain_never_reads_out_of_pool_slots() {
    let patch = Patch {
        v_head: 1,
        t_head: 1,
        nv: 2,
        nt: 2,
        lightmap: 0,
        lm_scale: 0.,
        lm_x: 0.,
        lm_y: 0.,
    };
    let mut geometry = Geometry::default();
    // Indexing these arrays in a callback would panic if the caller read an invalid slot.
    let mut prepare = |p, links: [u16; 3], tri_links: [u16; 3], point| {
        geometry.prepare(
            p,
            links.len(),
            tri_links.len(),
            |i| (links[usize::from(i)], Vertex::default()),
            |i| (tri_links[usize::from(i)], [1, point, 2], true),
        )
    };
    let chain = [0, 2, 0];
    for bad in [3, u16::MAX] {
        assert_eq!(
            prepare(
                Patch {
                    v_head: bad,
                    ..patch
                },
                chain,
                chain,
                2
            ),
            None
        );
        assert_eq!(
            prepare(
                Patch {
                    t_head: bad,
                    ..patch
                },
                chain,
                chain,
                2
            ),
            None
        );
        assert_eq!(prepare(patch, [0, bad, 0], chain, 2), None);
        assert_eq!(prepare(patch, chain, [0, bad, 0], 2), None);
        assert_eq!(prepare(patch, chain, chain, bad), None);
    }
    assert_eq!(prepare(patch, chain, chain, 0), None);
    assert_eq!(prepare(patch, [0, 2, 1], chain, 2), None);
    assert_eq!(prepare(patch, chain, [0, 1, 0], 2), None);
    assert_eq!(prepare(Patch { nv: 3, ..patch }, chain, chain, 2), None);
    assert_eq!(prepare(Patch { nt: -1, ..patch }, chain, chain, 2), None);
    assert_eq!(prepare(patch, chain, chain, 2), Some(()));
    assert_eq!(geometry.indices, [0, 1, 1, 0, 1, 1]);
}

#[test]
fn static_box_touching_translated_frustum_plane_stays_visible() {
    let planes = [[0., 0., 0., 0.], [0., -2., 0., 20.], [0.; 4], [0.; 4]];
    let axes = [[0., -2., 0.], [1., 0., 0.], [0., 0., 1.]];
    assert!(!box_out(&planes, [0., -6., 0.], axes, [2., 1., 1.]));
    assert!(box_out(&planes, [0., -5., 0.], axes, [2., 1., 1.]));
}

#[test]
fn shader_reverse_newlines_empty_files_nul_and_exact_capacity() {
    let files: [&[u8]; 3] = [b"A", b"", b"B\0ignored"];
    let mut dst = [MaybeUninit::new(255); 6];
    assert_eq!(assemble(files.into_iter(), &mut dst), Some(5));
    assert_eq!(dst.map(|x| unsafe { x.assume_init() }), *b"\nB\n\nA\0");
    assert_eq!(assemble(files.into_iter(), &mut dst[..5]), None);
    assert_eq!(assemble(std::iter::empty(), &mut dst[..1]), Some(0));
}

#[test]
fn atlas_uv_matches_rectangular_pages_and_deluxe_pairs() {
    let uv = [0.25, 0.75];
    let expected = [(2.0 + uv[0]) / 4.0, (1.0 + uv[1]) / 2.0];
    assert_eq!(atlas_uv(uv, 14, 4, 2, false), expected);
    assert_eq!(atlas_uv(uv, 28, 4, 2, true), expected);
    assert_eq!(atlas_uv(uv, 8, 4, 2, false), [uv[0] / 4., uv[1] / 2.]);
    assert_eq!(atlas_uv(uv, -1, 4, 2, true), uv);
    assert_eq!(atlas_uv(uv, 14, 0, 0, false), uv);
}
