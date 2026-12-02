//! The animation-file radius selects candidates. Only a bound enclosing the
//! actual weighted bone transforms can reject a candidate with a different mesh.
pub type Vec3 = [f32; 3];
pub type Planes = [[f32; 4]; 4];

fn outside(planes: &Planes, support: impl Fn([f64; 3]) -> (f64, f64)) -> bool {
    planes.iter().any(|p| {
        if p[..3] == [0.; 3] || !p.iter().all(|x| x.is_finite()) {
            return false;
        }
        let (hi, magnitude) = support([p[0] as f64, p[1] as f64, p[2] as f64]);
        let d = p[3] as f64;
        hi.is_finite() && hi + 0.01 + (magnitude + d.abs()) * 1e-5 < d
    })
}

pub fn sphere_out(planes: &Planes, center: Vec3, radius: f32) -> bool {
    if !radius.is_finite() || radius < 0. || !center.iter().all(|x| x.is_finite()) {
        return false;
    }
    outside(planes, |n| {
        let r = radius as f64 * n.iter().map(|x| x * x).sum::<f64>().sqrt();
        let dots = std::array::from_fn::<_, 3, _>(|i| n[i] * center[i] as f64);
        (
            r + dots.iter().sum::<f64>(),
            r + dots.iter().map(|v| v.abs()).sum::<f64>(),
        )
    })
}

// Support function of an axis-transformed, origin-centred local box.
pub fn box_out(planes: &Planes, origin: Vec3, axes: [Vec3; 3], extent: [f64; 3]) -> bool {
    if !origin
        .iter()
        .chain(axes.iter().flatten())
        .all(|x| x.is_finite())
        || !extent.iter().all(|x| x.is_finite() && *x >= 0.)
    {
        return false;
    }
    outside(planes, |n| {
        let mut hi = 0.;
        let mut magnitude = 0.;
        for j in 0..3 {
            let d = n[j] * origin[j] as f64;
            hi += d;
            magnitude += d.abs();
            let proj = std::array::from_fn::<_, 3, _>(|k| n[k] * axes[j][k] as f64);
            hi += proj.iter().sum::<f64>().abs() * extent[j];
            magnitude += proj.iter().map(|d| d.abs()).sum::<f64>() * extent[j];
        }
        (hi, magnitude)
    })
}

// Native packed vertex format asserted in tr_rust_skin.h. An unsupported
// surface disqualifies the entire model. Negative weights are safe provided
// their absolute sum meets the same bound.
pub fn offset_bound(mut bytes: &[u8], count: usize) -> Option<f32> {
    fn word(b: &[u8], i: usize) -> Option<[u8; 4]> {
        b.get(i..i + 4)?.try_into().ok()
    }
    let mut bound = 0f32;
    for _ in 0..count {
        let weights = i32::from_ne_bytes(word(bytes, 20)?);
        if !(1..=32).contains(&weights) || i32::from_ne_bytes(word(bytes, 24)?) != 0 {
            return None;
        }
        bytes = bytes.get(28..)?;
        let mut sum = 0f64;
        for _ in 0..weights {
            sum += f32::from_ne_bytes(word(bytes, 4)?).abs() as f64;
            for i in [8, 12, 16] {
                let x = f32::from_ne_bytes(word(bytes, i)?);
                if !x.is_finite() {
                    return None;
                }
                bound = bound.max(x.abs());
            }
            bytes = bytes.get(20..)?;
        }
        if !sum.is_finite() || sum > 1.01 {
            return None;
        }
    }
    Some(bound)
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Bone {
    pub origin: Vec3,
    pub axes: [Vec3; 3],
}

pub fn posed_box_out(
    planes: &Planes,
    origin: Vec3,
    axes: [Vec3; 3],
    scale: f32,
    offset: f32,
    load_origin: Vec3,
    bones: impl Iterator<Item = Bone>,
) -> bool {
    if !scale.is_finite()
        || !offset.is_finite()
        || offset < 0.
        || !load_origin.iter().all(|x| x.is_finite())
    {
        return false;
    }
    let mut extent = [0f64; 3];
    let mut any = false;
    for bone in bones {
        any = true;
        if !bone
            .origin
            .iter()
            .chain(bone.axes.iter().flatten())
            .all(|x| x.is_finite())
        {
            return false;
        }
        for (j, e) in extent.iter_mut().enumerate() {
            let stretch: f64 = bone.axes.iter().map(|a| a[j].abs() as f64).sum();
            // TIKI_OrientationInternal includes load_origin in tag translations,
            // while skinning omits it. The sum bounds either convention without
            // cancellation. The extra margin covers weight sums and f32 rounding.
            let scaled_offsets =
                (load_origin[j].abs() as f64 + offset as f64 * stretch) * (scale as f64).abs();
            let r = bone.origin[j].abs() as f64 + scaled_offsets;
            *e = e.max(r * 1.02 + 0.01);
        }
    }
    any && box_out(planes, origin, axes, extent)
}
