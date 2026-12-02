//! Checked readers for SKMD model files and SKAN animations.
mod huffman;
mod ignored_channels;
mod skc;
mod skd;
use crate::{Error, Result};
pub use skc::*;
pub use skd::*;

fn name(bytes: &[u8]) -> Result<&str> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..end]).map_err(|_| Error("invalid name encoding"))
}
fn read_name<'a>(bytes: &mut &'a [u8]) -> Result<&'a str> {
    let end = bytes
        .iter()
        .position(|&b| b == 0)
        .ok_or(Error("unterminated name"))?;
    name(crate::take(bytes, end + 1)?)
}

type Quat = [f32; 4];
fn dot(a: Quat, b: Quat) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]
}
fn blend_layer(samples: &[(Quat, f32)]) -> Option<Quat> {
    let mut q = [0.; 4];
    let mut count = 0;
    let mut total = 0.;
    for &(sample, w) in samples {
        if w == 0. {
            continue;
        }
        total += w;
        count += 1;
        let sign = if dot(sample, q) >= 0. { w } else { -w };
        for i in 0..4 {
            q[i] += sample[i] * sign;
        }
    }
    if count == 0 {
        return None;
    }
    let inv = 1. / if count == 1 { total } else { dot(q, q).sqrt() };
    Some(q.map(|x| x * inv))
}
/// GetSlerpValue on the samples that contain the selected channel, in frame order.
/// A single contributing sample retains its original length.
pub fn slerp_weighted(
    movement: &[(Quat, f32)],
    action: &[(Quat, f32)],
    action_weight: f32,
) -> Quat {
    let action = if f64::from(action_weight) > 0.001 {
        blend_layer(action)
    } else {
        None
    };
    if let Some(q) = action
        && f64::from(action_weight) >= 0.999
    {
        return q;
    }
    let movement = blend_layer(movement).unwrap_or([0., 0., 0., 1.]);
    let Some(action) = action else {
        return movement;
    };
    let sign = if dot(action, movement) >= 0. {
        action_weight
    } else {
        -action_weight
    };
    let q = std::array::from_fn(|i| movement[i] * (1. - action_weight) + action[i] * sign);
    let inv = 1. / dot(q, q).sqrt();
    q.map(|x| x * inv)
}
