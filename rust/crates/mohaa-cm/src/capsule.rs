//! A translated capsule against a triangle is a sphere against the triangle
//! extruded by the capsule's endcap vector. Test that prism's faces and edges.
use crate::facets::{cross, sub, unit};
use crate::{Capsule, SURFACE_CLIP_EPSILON, Vec3, dot};

fn add_scaled(a: Vec3, b: Vec3, t: f32) -> Vec3 {
    std::array::from_fn(|i| a[i] + t * b[i])
}

fn in_face(p: Vec3, [a, b, c]: [Vec3; 3], normal: Vec3) -> bool {
    [(a, b), (b, c), (c, a)]
        .into_iter()
        .all(|(u, v)| dot(cross(sub(v, u), sub(p, u)), normal) >= -0.00001)
}

// First time a point on the ray reaches the given radius from the origin.
fn root(offset: Vec3, velocity: Vec3, radius: f32) -> Option<f32> {
    let rr = f64::from(radius).powi(2);
    let product = |a: Vec3, b: Vec3| {
        (0..3)
            .map(|i| f64::from(a[i]) * f64::from(b[i]))
            .sum::<f64>()
    };
    let c = product(offset, offset) - rr;
    if c <= 0. {
        return Some(0.);
    }
    let b = product(offset, velocity);
    let a = product(velocity, velocity);
    let discr = b * b - a * c;
    if b >= 0. || discr < 0. {
        return None;
    }
    let t = c / (-b + discr.sqrt());
    (t <= 1.).then_some(t as f32)
}

#[derive(Clone, Copy)]
pub(crate) struct Contact {
    pub time: f32,
    pub normal: Vec3,
}

fn keep(best: &mut Option<Contact>, time: f32, normal: Vec3) {
    if (0.0..=1.).contains(&time) && best.is_none_or(|hit| time < hit.time) {
        *best = Some(Contact { time, normal });
    }
}

pub(crate) fn sweep(
    vertices: [Vec3; 3],
    face_normal: Vec3,
    shape: Capsule,
    start: Vec3,
    end: Vec3,
) -> Option<Contact> {
    let offset = shape.offset;
    let delta = sub(end, start);
    let normal_extent = dot(face_normal, offset);
    let dist = dot(sub(start, vertices[0]), face_normal);
    if normal_extent != 0.
        && dist.abs() <= normal_extent.abs()
        && in_face(
            add_scaled(start, offset, -dist / normal_extent),
            vertices,
            face_normal,
        )
    {
        return Some(Contact {
            time: 0.,
            normal: face_normal,
        });
    }
    let top = vertices.map(|p| add_scaled(p, offset, 1.));
    let bottom = vertices.map(|p| add_scaled(p, offset, -1.));
    let mut best = None;
    let mut face = |v: [Vec3; 3]| {
        let Some(n) = unit(cross(sub(v[1], v[0]), sub(v[2], v[0]))) else {
            return;
        };
        let distance = dot(sub(start, v[0]), n);
        let speed = dot(delta, n);
        let outward = if distance >= 0. { n } else { n.map(|x| -x) };
        let t = if distance.abs() <= shape.radius {
            0.
        } else {
            if distance * speed >= 0. {
                return;
            }
            (distance.abs() - shape.radius) / speed.abs()
        };
        let center = add_scaled(start, delta, t);
        if (0.0..=1.0).contains(&t) && in_face(center, v, n) {
            keep(&mut best, t, outward);
        }
    };
    face(top);
    if offset != [0.; 3] {
        face(bottom);
        for i in 0..3 {
            let j = (i + 1) % 3;
            face([top[i], top[j], bottom[j]]);
            face([top[i], bottom[j], bottom[i]]);
        }
    }
    if best.is_some_and(|hit| hit.time == 0.) {
        return best;
    }

    // Clip against the finite cylinders about each prism edge and the endpoint spheres.
    let mut edge = |a: Vec3, b: Vec3| {
        let dir = sub(b, a);
        let len2 = dot(dir, dir);
        let rel = sub(start, a);
        if len2 > 0. {
            let along = dot(dir, rel) / len2;
            let slope = dot(dir, delta) / len2;
            let radial = add_scaled(rel, dir, -along);
            let velocity = add_scaled(delta, dir, -slope);
            if let Some(t) = root(radial, velocity, shape.radius)
                && (0.0..=1.0).contains(&(along + t * slope))
            {
                keep(
                    &mut best,
                    t,
                    unit(add_scaled(radial, velocity, t)).unwrap_or(face_normal),
                );
            }
        }
        if let Some(t) = root(rel, delta, shape.radius) {
            keep(
                &mut best,
                t,
                unit(add_scaled(rel, delta, t)).unwrap_or(face_normal),
            );
        }
    };
    for i in 0..3 {
        let j = (i + 1) % 3;
        edge(top[i], top[j]);
        if offset != [0.; 3] {
            edge(bottom[i], bottom[j]);
            edge(top[i], bottom[i]);
        }
    }
    best
}

pub(crate) fn backed_fraction(hit: Contact, start: Vec3, end: Vec3) -> f32 {
    let delta = sub(end, start);
    let speed = dot(delta, delta).sqrt();
    if speed == 0. {
        return hit.time;
    }
    (f64::from(hit.time) - SURFACE_CLIP_EPSILON / f64::from(speed)).max(0.) as f32
}
