use mohaa_skeletor::{
    cache::SkinCaches,
    skinning::{Bone, Pose, PreparedSurface, skin_raw},
};
use std::sync::Arc;

fn append_vertex(bytes: &mut Vec<u8>, bones: &[u32], morph: u32) {
    for f in [0.125f32, -0.5, 0.75, 0.25, 0.875] {
        bytes.extend(f.to_le_bytes());
    }
    bytes.extend((bones.len() as i32).to_le_bytes());
    bytes.extend(1i32.to_le_bytes());
    bytes.extend(morph.to_le_bytes());
    for f in [0.125f32, 0.375, -0.0625] {
        bytes.extend(f.to_le_bytes());
    }
    for &b in bones {
        bytes.extend(b.to_le_bytes());
        for f in [1.0 / bones.len() as f32, b as f32, 1.25, -2.0] {
            bytes.extend(f.to_le_bytes());
        }
    }
}

fn bone(offset: f32) -> Bone {
    Bone {
        offset: [offset, 0., 3., 0.],
        matrix: [[0., -1., 0., 0.], [1., 0., 0., 0.], [0., 0., 1., 0.]],
    }
}

#[test]
fn prepared_and_cached_lods_match_raw_with_and_without_morphs_or_remaps() {
    let mut bytes = Vec::new();
    append_vertex(&mut bytes, &[0], 0);
    append_vertex(&mut bytes, &[1, 0, 1, 0, 1], 1);
    append_vertex(&mut bytes, &[2, 0], 3);
    let bones = [bone(7.), bone(10.), bone(-8.)];
    let caches = SkinCaches::default();
    for map in [
        None,
        Some(&[1, 0, 2][..]),
        Some(&[1, 0][..]),
        Some(&[1, 0, u32::MAX][..]),
    ] {
        let prepared = PreparedSurface::new(&bytes, 3, map).unwrap();
        for morphs in [
            None,
            Some(&[][..]),
            Some(&[1, -2][..]),
            Some(&[1, -2, 0, 9][..]),
        ] {
            for bone_count in 0..=3 {
                let pose = Pose {
                    bones: &bones[..bone_count],
                    morphs,
                    scale: 0.375,
                };
                for count in (0..=3).rev() {
                    let mut reference = Vec::new();
                    let raw = skin_raw(&bytes, count, map, pose, |_, p, n, uv| {
                        reference.push((p, n, uv))
                    });
                    let mut actual = Vec::new();
                    let result = prepared.skin(count, pose, |_, p, n, uv| actual.push((p, n, uv)));
                    assert_eq!(raw.is_ok(), result.is_ok());
                    if raw.is_ok() {
                        assert_eq!(reference, actual);
                    } else {
                        assert!(actual.is_empty());
                    }
                    let mut out = Vec::new();
                    let cached =
                        caches.skin(&bytes, count, map, pose, |_, p, n, uv| out.push((p, n, uv)));
                    assert_eq!(cached.is_ok(), raw.is_ok());
                    if raw.is_ok() {
                        assert_eq!(out, reference);
                    } else {
                        assert!(out.is_empty());
                    }
                }
            }
        }
    }
}

fn draw(
    cache: &SkinCaches,
    bytes: &[u8],
    count: usize,
    map: Option<&[u32]>,
    pose: Pose<'_>,
) -> Vec<([f32; 3], [f32; 3], [f32; 2])> {
    let mut rows = Vec::new();
    cache
        .skin(bytes, count, map, pose, |_, p, n, uv| rows.push((p, n, uv)))
        .unwrap();
    rows
}

#[test]
fn immutable_geometry_is_reused_until_registration_reset() {
    let mut bytes = Vec::new();
    append_vertex(&mut bytes, &[0], 0);
    let cache = SkinCaches::default();
    let pose = Pose {
        bones: &[bone(1.)],
        morphs: None,
        scale: 1.,
    };
    let original = draw(&cache, &bytes, 1, None, pose);
    // Deliberately change bytes at the same address. A different pose forces skinning.
    bytes[12..16].copy_from_slice(&0.75f32.to_le_bytes());
    let moving = Pose { scale: 2., ..pose };
    assert_eq!(draw(&cache, &bytes, 1, None, moving)[0].2, original[0].2);
    cache.clear();
    assert_eq!(draw(&cache, &bytes, 1, None, moving)[0].2[0], 0.75);
}

#[test]
fn world_and_hud_poses_survive_interleaved_draws_and_lod_changes() {
    let mut bytes = Vec::new();
    append_vertex(&mut bytes, &[0], 0);
    append_vertex(&mut bytes, &[1], 0);
    let cache = SkinCaches::default();
    let world = Pose {
        bones: &[bone(0.), bone(5.)],
        morphs: Some(&[1]),
        scale: 1.,
    };
    let hud = Pose {
        bones: &[bone(7.), bone(3.)],
        morphs: Some(&[2]),
        scale: 0.5,
    };
    for map in [None, Some(&[1, 0][..])] {
        for _ in 0..3 {
            for (count, pose) in [(1, world), (2, hud), (2, world), (1, hud)] {
                let mut expected = Vec::new();
                skin_raw(&bytes, count, map, pose, |_, p, n, uv| {
                    expected.push((p, n, uv))
                })
                .unwrap();
                assert_eq!(draw(&cache, &bytes, count, map, pose), expected);
            }
        }
    }
}

#[test]
fn truncated_unused_tail_and_missing_remap_are_lod_local() {
    let mut bytes = Vec::new();
    append_vertex(&mut bytes, &[0], 0);
    bytes.extend([0; 11]);
    let cache = SkinCaches::default();
    let pose = Pose {
        bones: &[bone(0.)],
        morphs: None,
        scale: 1.,
    };
    let lod = draw(&cache, &bytes, 1, None, pose);
    assert!(
        cache
            .skin(&bytes, 2, None, pose, |_, _, _, _| panic!())
            .is_err()
    );
    assert_eq!(lod, draw(&cache, &bytes, 1, None, pose));
}

#[test]
fn remaps_hit_on_identical_channels_and_refresh_on_reused_addresses() {
    let caches = SkinCaches::default();
    let lookup = |cache: &SkinCaches, local: &[i16], mesh: &[i16]| {
        cache.remap((11, 12), local, mesh.iter().copied())
    };
    let a = lookup(&caches, &[3, -1, 7], &[7, 99, -1, 3]);
    assert_eq!(&*a, &[2, u32::MAX, u32::MAX, 0]);
    assert!(Arc::ptr_eq(
        &a,
        &lookup(&caches, &[3, -1, 7], &[7, 99, -1, 3])
    ));
    assert_eq!(
        &*lookup(&caches, &[7, -1, 3], &[7, 99, -1, 3]),
        &[0, u32::MAX, u32::MAX, 2]
    );
    assert_eq!(&*lookup(&caches, &[7, -1, 3], &[3, 7]), &[2, 0]);
}

#[test]
fn secondary_mesh_reorders_morphs_independently_of_bones() {
    let mut bytes = Vec::new();
    append_vertex(&mut bytes, &[0, 1], 0);
    append_vertex(&mut bytes, &[1], 1);
    let bones = [bone(3.), bone(8.)];
    let factors = [-5, 11, 21];
    let map = [1, 0];
    let pose = Pose {
        bones: &bones,
        morphs: Some(&factors),
        scale: 1.25,
    };
    let surface = PreparedSurface::new_mapped(&bytes, 2, Some(&map), Some(&[2, 0])).unwrap();
    let mut calculated = Vec::new();
    surface
        .skin(2, pose, |_, p, n, t| calculated.push((p, n, t)))
        .unwrap();
    let mesh_factors = [factors[2], factors[0]];
    let mut reference = Vec::new();
    skin_raw(
        &bytes,
        2,
        Some(&map),
        Pose {
            morphs: Some(&mesh_factors),
            ..pose
        },
        |_, p, n, t| reference.push((p, n, t)),
    )
    .unwrap();
    assert_eq!(reference, calculated);
}

#[test]
fn sampled_fingerprint_cannot_hide_changes_in_middle_of_recycled_frame_storage() {
    let mut bytes = Vec::new();
    append_vertex(&mut bytes, &[1], 19);
    let caches = SkinCaches::default();
    let mut bones = [bone(3.); 3];
    let mut morphs = [2; 40];
    let draw_pose = |bones: &[Bone], morphs: &[i32]| {
        draw(
            &caches,
            &bytes,
            1,
            None,
            Pose {
                bones,
                morphs: Some(morphs),
                scale: 1.,
            },
        )
    };
    let original = draw_pose(&bones, &morphs);
    assert_eq!(original, draw_pose(&bones, &morphs));
    bones[1].offset[1] = 6.;
    assert_ne!(original, draw_pose(&bones, &morphs));
    bones[1].offset[1] = 0.;
    morphs[19] = 22;
    assert_ne!(original, draw_pose(&bones, &morphs));
}
