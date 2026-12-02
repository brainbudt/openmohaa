use mohaa_skeletor::{
    formats::{parse_skc, parse_skd, slerp_weighted},
    skinning::{Bone, Pose, PreparedSurface, pack_normal, skin_raw},
};

#[test]
fn quaternion_layers_follow_get_slerp_value() {
    let id = [0., 0., 0., 1.];
    let minus = [0., 0., 0., -1.];
    let nonunit = [0., 0., 0., 0.75];
    assert_eq!(slerp_weighted(&[], &[], 0.5), id);
    assert_eq!(slerp_weighted(&[(nonunit, 0.25)], &[], 1.), nonunit);
    assert_eq!(slerp_weighted(&[(id, 1.), (minus, 0.25)], &[], 0.), id);
    assert_eq!(
        slerp_weighted(&[(id, 1.)], &[(minus, 0.), (nonunit, 0.5)], 1.),
        nonunit
    );
    assert_eq!(slerp_weighted(&[(id, 1.)], &[(minus, 1.)], 0.5), id);
    let half = slerp_weighted(&[(id, 1.)], &[([0., 1., 0., 0.], 1.)], 0.5);
    assert_eq!(
        half,
        [
            0.,
            std::f32::consts::FRAC_1_SQRT_2,
            0.,
            std::f32::consts::FRAC_1_SQRT_2
        ]
    );
}
#[test]
fn incomplete_records_and_indices_are_errors() {
    let mut bytes = [0; 48];
    bytes[20] = 1;
    for end in 0..48 {
        assert!(PreparedSurface::new(&bytes[..end], 1, None).is_err());
    }
    bytes[28] = 1;
    let unmapped = PreparedSurface::new(&bytes, 1, Some(&[0])).unwrap();
    let surface = PreparedSurface::new(&bytes, 1, None).unwrap();
    let bones = [Bone::default()];
    let pose = Pose {
        bones: &bones,
        morphs: None,
        scale: 1.,
    };
    assert!(unmapped.skin(1, pose, |_, _, _, _| panic!()).is_err());
    assert!(surface.skin(1, pose, |_, _, _, _| panic!()).is_err());
    assert!(skin_raw(&bytes, 1, None, pose, |_, _, _, _| panic!()).is_err());
    bytes[20..24].copy_from_slice(&i32::MAX.to_le_bytes());
    assert!(PreparedSurface::new(&bytes, 1, None).is_err());
    for len in 0..152 {
        assert!(parse_skd(&vec![0; len]).is_err());
    }
    for len in 8..70 {
        let mut b = vec![0; len];
        b[..4].copy_from_slice(b"SKAN");
        b[4] = 14;
        assert!(parse_skc(&b).is_err());
    }
    assert_eq!(pack_normal([0.5, -0.5, -1.]), [16384, -16384, -32767, 0]);
}
