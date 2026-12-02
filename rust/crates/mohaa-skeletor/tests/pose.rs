use mohaa_skeletor::pose::*;

fn turn(degrees: f32) -> Rotation {
    let (s, c) = (degrees.to_radians() / 2.).sin_cos();
    Rotation::from_xyzw([0., 0., s, c]).unwrap()
}
fn at(x: f32, y: f32, r: f32) -> Transform {
    Transform {
        translation: [x, y, 0.],
        rotation: turn(r),
    }
}
fn check(actual: [f32; 3], expected: [f32; 3]) {
    for i in 0..3 {
        assert!(
            (actual[i] - expected[i]).abs() < 1e-5,
            "{actual:?} != {expected:?}"
        );
    }
}
fn joint(parent: Option<usize>, rest: Transform) -> Joint {
    Joint {
        parent,
        rest,
        orientation: Orientation::Local,
    }
}
fn actor() -> Actor<'static> {
    Actor {
        layers: &[],
        controllers: &[],
        interpolation: Interpolation::Slerp,
    }
}

#[test]
fn quaternion_antipodes_zero_norm_and_near_parallel() {
    for method in [Interpolation::Nlerp, Interpolation::Slerp] {
        let q = turn(90.);
        let opposite = Rotation::from_xyzw(q.xyzw().map(|x| -x)).unwrap();
        for t in [0., 0.25, 0.5, 1.] {
            let blend = q.blend(opposite, t, method).unwrap();
            let x = Transform {
                rotation: blend,
                ..Default::default()
            }
            .palette_bone()
            .matrix[0];
            check([x[0], x[1], x[2]], [0., -1., 0.]);
        }
        assert!(q.blend(turn(90.001), 0.5, method).is_ok());
        assert!(q.blend(q, f32::NAN, method).is_err());
    }
    assert!(Rotation::from_xyzw([0.; 4]).is_err());
    assert!(Rotation::from_xyzw([f32::NAN; 4]).is_err());
    assert!(Rotation::from_xyzw([f32::MAX; 4]).is_ok());
}

#[test]
fn out_of_order_dependencies_controllers_tags_and_palette() {
    let mut follower = joint(Some(2), at(2., 0., 0.));
    follower.orientation = Orientation::Target {
        bone: 1,
        weight: 1.,
    };
    let mut average = joint(Some(0), at(1., 0., 0.));
    average.orientation = Orientation::Average {
        first: 1,
        second: 2,
        weight: 0.5,
    };
    let skeleton = Skeleton::new(vec![
        follower,
        joint(None, at(0., 8., 0.)),
        joint(None, at(3., 4., 0.)),
        average,
    ])
    .unwrap();
    let pose = skeleton
        .evaluate(&Actor {
            controllers: &[(2, turn(90.))],
            ..actor()
        })
        .unwrap();
    check(pose.bones[0].translation, [3., 2., 0.]);
    check(pose.bones[3].translation, [4., 2., 0.]);
    let d = std::f32::consts::FRAC_1_SQRT_2;
    check(
        pose.tag(3, at(1., 0., 0.)).unwrap().translation,
        [4. + d, 2. - d, 0.],
    );
    assert!(pose.tag(4, Transform::default()).is_err());
    let palette = pose.bones[2].palette_bone();
    assert_eq!(palette.offset, [3., 4., 0., 0.]);
    check(palette.matrix[0][..3].try_into().unwrap(), [0., -1., 0.]);
}

#[test]
fn weighted_layers_and_parallel_batch_preserve_actor_order_and_errors() {
    let rig = Skeleton::new(vec![joint(None, at(-2., 0., 0.))]).unwrap();
    let local_a = [at(0., 0., 0.)];
    let local_b = [at(8., 4., 120.)];
    let layers = [
        Layer {
            local: &local_a,
            weight: 3.,
        },
        Layer {
            local: &local_b,
            weight: 1.,
        },
    ];
    let actors = [
        actor(),
        Actor {
            layers: &layers,
            ..actor()
        },
        Actor {
            controllers: &[(2, turn(10.))],
            ..actor()
        },
        actor(),
    ];
    let serial = rig.evaluate_batch(&actors, 1);
    for workers in [0, 2, 3, 10] {
        assert_eq!(serial, rig.evaluate_batch(&actors, workers));
    }
    assert!(rig.evaluate_batch(&[], 4).is_empty());
    let blended = serial[1].as_ref().unwrap();
    check(blended.bones[0].translation, [2., 1., 0.]);
    check(
        blended.tag(0, at(1., 0., 0.)).unwrap().translation,
        [2. + 30f32.to_radians().cos(), 0.5, 0.],
    );
    assert!(serial[2].is_err());
}

#[test]
fn cycles_invalid_dependencies_and_mismatched_layers_are_rejected() {
    let root = joint(None, Transform::default());
    let child = joint(Some(0), Transform::default());
    let mut cycle = root;
    cycle.orientation = Orientation::Target {
        bone: 1,
        weight: 0.5,
    };
    assert!(Skeleton::new(vec![cycle, child]).is_err());
    assert!(Skeleton::new(vec![joint(Some(1), root.rest)]).is_err());
    cycle.orientation = Orientation::Target {
        bone: 0,
        weight: 2.,
    };
    assert!(Skeleton::new(vec![cycle]).is_err());
    let rig = Skeleton::new(vec![root]).unwrap();
    assert!(
        rig.evaluate(&Actor {
            layers: &[Layer {
                local: &[],
                weight: 1.
            }],
            ..actor()
        })
        .is_err()
    );
    assert!(
        rig.evaluate(&Actor {
            controllers: &[(0, turn(0.)), (0, turn(10.))],
            ..actor()
        })
        .is_err()
    );
}

#[test]
fn composed_palette_follows_skelmat4_row_matrix_multiplication() {
    let child = Transform {
        rotation: Rotation::from_xyzw([0.3, -0.4, 0.2, 0.8]).unwrap(),
        translation: [1., -3., 4.],
    };
    let parent = at(2., 3., 53.);
    let expected_child = child.palette_bone();
    let expected_parent = parent.palette_bone();
    let actual = parent.compose(child).palette_bone();
    for i in 0..3 {
        check(
            actual.matrix[i][..3].try_into().unwrap(),
            std::array::from_fn(|j| {
                (0..3)
                    .map(|k| expected_child.matrix[i][k] * expected_parent.matrix[k][j])
                    .sum()
            }),
        );
    }
}
