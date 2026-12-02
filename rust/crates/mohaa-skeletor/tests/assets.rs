use mohaa_skeletor::{
    formats::{Keys, Surface, parse_skc, parse_skd},
    skinning::{Bone, Pose, PreparedSurface, RawVertex, pack_normal, skin_raw},
};
use std::{hint::black_box, path::PathBuf, process::Command, time::Instant};

const MAIN: &str = "main/Pak0.pk3";
const TT: &str = "maintt/pak1.pk3";
const MODELS: [(&str, &str, i32, usize, usize); 4] = [
    (
        MAIN,
        "models/vehicles/shermantank/shermantank.skd",
        5,
        1,
        6044,
    ),
    (
        TT,
        "models/vehicles/CG4Aglider/CG4Aglider.skd",
        6,
        20,
        10399,
    ),
    (MAIN, "models/human/heads/head1.skd", 5, 7, 576),
    (
        MAIN,
        "models/human/ALLIED_AIRBORNE/airborne.skd",
        5,
        42,
        1222,
    ),
];
fn asset(pak: &str, name: &str) -> Vec<u8> {
    let dir = std::env::var_os("MOHAA_GAMEDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../../gamedata"));
    let out = Command::new("unzip")
        .arg("-p")
        .arg(dir.join(pak))
        .arg(name)
        .output()
        .expect("unzip");
    assert!(
        out.status.success(),
        "extract {pak} {name}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}
fn skeleton(n: usize) -> Vec<Bone> {
    (0..n)
        .map(|i| {
            let t = i as f32 + 1.;
            let (s, c) = (t * 0.071).sin_cos();
            // Rotate about two axes, with nonzero translation.
            let (a, b) = (t * 0.093).sin_cos();
            Bone {
                offset: [t * 2.3, 0.7 - t, 1.9 * t, 0.],
                matrix: [
                    [c * b, s * b, -a, 0.],
                    [-s, c, 0., 0.],
                    [a * c, a * s, b, 0.],
                ],
            }
        })
        .collect()
}
#[derive(Default, Clone, Copy, Debug, PartialEq)]
struct Output {
    p: [f32; 3],
    n: [f32; 3],
    uv: [f32; 2],
}
fn word(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}
fn f(b: &[u8], i: usize) -> f32 {
    f32::from_bits(word(b, i))
}
fn v3(b: &[u8], i: usize) -> [f32; 3] {
    [f(b, i), f(b, i + 4), f(b, i + 8)]
}
// Independent translation of RB_SkelMesh using the variable-length packed stream.
// Read through the advanced morph pointer for the normal, as the renderer does.
fn reference(mut b: &[u8], map: Option<&[u32]>, pose: Pose<'_>, outputs: &mut [Output]) {
    let bone = |index: usize| &pose.bones[map.map_or(index, |m| m[index] as usize)];
    for out in outputs {
        let nw = word(b, 20) as usize;
        let nm = word(b, 24) as usize;
        let weights = 28 + nm * 16;
        let normal = v3(b, 0);
        let normal_bone = bone(word(b, weights) as usize);
        let mut total = [0.; 3];
        if let Some(cache) = pose.morphs {
            for m in b[28..weights].as_chunks::<16>().0.iter() {
                let amount = cache[word(m, 0) as usize];
                if amount != 0 {
                    let d = v3(m, 4);
                    for j in 0..3 {
                        total[j] += amount as f32 * d[j];
                    }
                }
            }
        }
        let mut xyz = [0.; 3];
        for (k, w) in b[weights..weights + 20 * nw]
            .as_chunks::<20>()
            .0
            .iter()
            .enumerate()
        {
            let bone = bone(word(w, 0) as usize);
            let factor = f(w, 4);
            let mut p = v3(w, 8);
            if k == 0 && pose.morphs.is_some() {
                for j in 0..3 {
                    p[j] += total[j];
                }
            }
            for (j, x) in xyz.iter_mut().enumerate() {
                *x += ((p[0] * bone.matrix[0][j]
                    + p[1] * bone.matrix[1][j]
                    + p[2] * bone.matrix[2][j])
                    + bone.offset[j])
                    * factor;
            }
        }
        out.p = xyz.map(|v| v * pose.scale);
        out.n = std::array::from_fn(|j| {
            normal[0] * normal_bone.matrix[0][j]
                + normal[1] * normal_bone.matrix[1][j]
                + normal[2] * normal_bone.matrix[2][j]
        });
        out.uv = [f(b, 12), f(b, 16)];
        b = &b[weights + 20 * nw..];
    }
}
fn compare(got: Output, want: Output, max: &mut f32) {
    assert_eq!(got.uv, want.uv);
    assert_eq!(pack_normal(got.n), pack_normal(want.n));
    for d in got
        .n
        .into_iter()
        .chain(got.p)
        .zip(want.n.into_iter().chain(want.p))
        .map(|(a, b)| (a - b).abs())
    {
        assert!(d < 1e-5, "{got:?} vs {want:?}");
        *max = max.max(d);
    }
}
#[test]
#[ignore = "requires retail PK3 files; set MOHAA_GAMEDATA or use the project gamedata directory"]
fn real_models_and_skinning() {
    for (pak, path, ver, nb, nv) in MODELS {
        let b = asset(pak, path);
        let model = parse_skd(&b).unwrap();
        assert_eq!(
            (
                model.version,
                model.bones.len(),
                model.surfaces.iter().map(|s| s.num_vertices).sum()
            ),
            (ver, nb, nv)
        );
        let bones = skeleton(nb);
        let reverse: Vec<_> = (0..nb as u32).rev().collect();
        let morphs: Vec<_> = (0..model.morph_targets.len())
            .map(|i| (i % 7) as i32 - 3)
            .collect();
        let (mut morphed, mut multi, mut both, mut four) = (0, 0, 0, 0);
        let mut max = 0.;
        for s in &model.surfaces {
            let mut tail = s.vertex_bytes;
            for _ in 0..s.num_vertices {
                let v = RawVertex::read(&mut tail).unwrap();
                let (m, w) = (v.morphs().len(), v.weights().len());
                morphed += usize::from(m > 0);
                multi += usize::from(w > 1);
                both += usize::from(m > 0 && w > 1);
                four += usize::from(w >= 4);
            }
            assert!(tail.is_empty());
            for map in [None, Some(&reverse[..])] {
                let prepared = PreparedSurface::new(s.vertex_bytes, s.num_vertices, map).unwrap();
                for cache in [None, Some(&morphs[..])] {
                    let pose = Pose {
                        bones: &bones,
                        morphs: cache,
                        scale: 0.517,
                    };
                    let mut want = vec![Output::default(); s.num_vertices];
                    reference(s.vertex_bytes, map, pose, &mut want);
                    let check =
                        |i: usize, p, n, uv| compare(Output { p, n, uv }, want[i], &mut max);
                    prepared.skin(s.num_vertices, pose, check).unwrap();
                    prepared
                        .skin_packed(s.num_vertices, pose, |i, p, n, uv| {
                            assert_eq!(n, pack_normal(want[i].n));
                            assert_eq!(p, want[i].p);
                            assert_eq!(uv, want[i].uv);
                        })
                        .unwrap();
                    skin_raw(s.vertex_bytes, s.num_vertices, map, pose, |i, p, n, uv| {
                        compare(Output { p, n, uv }, want[i], &mut max)
                    })
                    .unwrap();
                }
            }
        }
        if path.ends_with("head1.skd") {
            assert_eq!((morphed, multi, both), (424, 6, 2));
        }
        if path.ends_with("airborne.skd") {
            assert_eq!((multi, four), (525, 6));
        }
        println!(
            "{path}: {nv} vertices, morph {morphed}, multi {multi}, both {both}, 4+ {four}, max abs error {max}"
        );
        assert!(parse_skd(&b[..b.len() - 1]).is_err());
    }
}
#[test]
#[ignore = "requires retail PK3 files"]
fn real_animations() {
    let b = asset(MAIN, "models/human/animation/idle/trench_idle_up.skc");
    let a = parse_skc(&b).unwrap();
    assert_eq!(
        (a.version, a.frames.len(), a.channels.len()),
        (13, 250, 142)
    );
    assert_eq!(a.channels[0].name, "Bip01 pos");
    assert_eq!(a.sample(0, 0), Some([0., 0., 85.9694, 0.]));
    use mohaa_skeletor::pose::{
        Actor, Interpolation, Joint, JointChannels, Layer, Orientation, Skeleton,
    };
    let root = Skeleton::new(vec![Joint {
        parent: None,
        rest: Default::default(),
        orientation: Orientation::Local,
    }])
    .unwrap();
    let bind = [JointChannels {
        position: Some(0),
        rotation: a.channels.iter().position(|ch| ch.name == "Bip01 rot"),
    }];
    assert!(bind[0].rotation.is_some());
    let local = root.sample_frame(&a, 0, &bind).unwrap();
    let pose = root
        .evaluate(&Actor {
            layers: &[Layer {
                local: &local,
                weight: 1.,
            }],
            controllers: &[],
            interpolation: Interpolation::Slerp,
        })
        .unwrap();
    assert_eq!(pose.bones[0].palette_bone().offset, [0., 0., 85.9694, 0.]);
    assert!(parse_skc(&b[..b.len() - 1]).is_err());
    let b = asset(TT, "models/vehicles/willys/A_11_jeep1_drive.skc");
    let a = parse_skc(&b).unwrap();
    assert_eq!(
        (a.version, a.frames.len(), a.channels.len()),
        (14, 1931, 64)
    );
    assert_eq!(a.features, Some([true, false, false]));
    assert_eq!(a.bounds[0][0], -261.4436);
    assert_eq!(a.channels[0].name, "jeep_root pos");
    let Keys::Rle(ref keys) = a.channels[0].keys else {
        panic!()
    };
    assert_eq!(keys.len(), 833);
    let pair = keys
        .windows(2)
        .find(|w| w[1].frame > w[0].frame + 1)
        .unwrap();
    assert_eq!(a.sample(0, pair[0].frame + 1), Some(pair[0].value));
    assert_eq!(a.sample(0, pair[1].frame), Some(pair[1].value));
    for (i, ch) in a.channels.iter().enumerate() {
        if let Keys::Rle(k) = &ch.keys
            && !k.is_empty()
        {
            assert!((0..1931).all(|frame| a.sample(i, frame).is_some()));
        }
    }
    assert!(parse_skc(&b[..b.len() - 50]).is_err());
}
fn run_mesh(
    s: &Surface<'_>,
    prepared: &PreparedSurface,
    map: &[u32],
    pose: Pose<'_>,
    out: &mut [Output],
    fast: bool,
) {
    if fast {
        prepared
            .skin(s.num_vertices, pose, |i, p, n, uv| {
                out[i] = Output { p, n, uv }
            })
            .unwrap()
    } else {
        reference(s.vertex_bytes, Some(map), pose, out);
    }
    black_box(out);
}
#[test]
#[ignore = "release-mode asset benchmark"]
fn benchmark() {
    for (pak, path, _, nb, nv) in MODELS {
        let b = asset(pak, path);
        let model = parse_skd(&b).unwrap();
        let bones = skeleton(nb);
        let map: Vec<_> = (0..nb as u32).rev().collect();
        let morphs: Vec<_> = (0..model.morph_targets.len())
            .map(|i| (i % 7) as i32 - 3)
            .collect();
        let pose = Pose {
            bones: &bones,
            morphs: (!morphs.is_empty()).then_some(&morphs[..]),
            scale: 0.517,
        };
        let mut prepared: Vec<_> = model
            .surfaces
            .iter()
            .map(|s| {
                (
                    PreparedSurface::new(s.vertex_bytes, s.num_vertices, Some(&map)).unwrap(),
                    vec![Output::default(); s.num_vertices],
                )
            })
            .collect();
        let reps = 5_000_000usize.div_ceil(nv);
        let mut samples = [vec![], vec![]];
        // Alternate order and discard one warmup pair. Decode, allocations and setup are outside timing.
        for round in 0..8 {
            for index in [round % 2, 1 - round % 2] {
                let start = Instant::now();
                for _ in 0..reps {
                    for (s, (p, out)) in model.surfaces.iter().zip(&mut prepared) {
                        run_mesh(s, p, &map, black_box(pose), out, index == 1);
                    }
                }
                let ns = start.elapsed().as_nanos() as f64 / (nv * reps) as f64;
                if round != 0 {
                    samples[index].push(ns);
                }
            }
        }
        for s in &mut samples {
            s.sort_by(f64::total_cmp);
        }
        let (a, b) = (samples[0][3], samples[1][3]);
        println!(
            "{path}: legacy {a:.2} ns/vertex ({:.2} Mverts/s), prepared {b:.2} ns/vertex ({:.2} Mverts/s), {:.2}x",
            1000. / a,
            1000. / b,
            a / b
        );
    }
}

#[test]
#[ignore = "requires retail PK3 files"]
fn real_hitbox_and_rejected_model_offsets() {
    let b = asset(MAIN, "models/equipment/germangear/breadbag.skd");
    let model = parse_skd(&b).unwrap();
    assert_eq!(model.hitboxes, vec![0; 18]);
    let mut b = asset(MAIN, "models/human/heads/head1.skd");
    let surface = word(&b, 84) as usize;
    let triangles = surface + word(&b, surface + 80) as usize;
    b[triangles..triangles + 4].copy_from_slice(&(-1i32).to_le_bytes());
    assert!(parse_skd(&b).is_err());
    let b = asset(MAIN, "models/human/allied_pilot/allied_pilot.skd");
    assert_eq!(word(&b, 88) as usize, b.len() + 72);
    let pilot = parse_skd(&b).unwrap();
    assert!(!pilot.bones.is_empty());
    assert!(!pilot.surfaces.is_empty());
    assert!(pilot.hitboxes.is_empty());
}
