//! Evaluate sampled bone-local transforms in model space. Bone indices in the
//! resulting palette stay in mesh order even when references point forward.
use crate::{
    Error, Result,
    skinning::{Bone, Vec3},
};
use std::{array, collections::VecDeque, thread};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rotation([f32; 4]);

#[derive(Debug, Clone, Copy)]
pub enum Interpolation {
    Slerp,
    Nlerp,
}

impl Rotation {
    pub const IDENTITY: Self = Self([0., 0., 0., 1.]);

    pub fn from_xyzw(q: [f32; 4]) -> Result<Self> {
        let norm = q.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>().sqrt();
        if !norm.is_finite() || norm == 0. {
            return Err(Error("invalid quaternion"));
        }
        Ok(Self(q.map(|v| (f64::from(v) / norm) as f32)))
    }

    pub fn xyzw(self) -> [f32; 4] {
        self.0
    }

    pub fn blend(self, other: Self, fraction: f32, method: Interpolation) -> Result<Self> {
        if !(0. ..=1.).contains(&fraction) {
            return Err(Error("invalid blend fraction"));
        }
        let mut q = other.0;
        let mut dot = (0..4).map(|i| self.0[i] * q[i]).sum::<f32>();
        if dot < 0. {
            dot = -dot;
            q = q.map(|v| -v);
        }
        let (a, b) = if matches!(method, Interpolation::Slerp) && dot < 0.9995 {
            let angle = dot.acos();
            let sin = angle.sin();
            (
                ((1. - fraction) * angle).sin() / sin,
                (fraction * angle).sin() / sin,
            )
        } else {
            (1. - fraction, fraction)
        };
        Self::from_xyzw(array::from_fn(|i| a * self.0[i] + b * q[i]))
    }

    fn compose(self, child: Self) -> Self {
        let [x, y, z, w] = self.0;
        let [a, b, c, d] = child.0;
        Self::from_xyzw([
            w * a + x * d + y * c - z * b,
            w * b + y * d + z * a - x * c,
            w * c + z * d + x * b - y * a,
            w * d - x * a - y * b - z * c,
        ])
        .expect("composition of unit rotations")
    }

    fn rotate(self, p: Vec3) -> Vec3 {
        // QuatToMat stores the basis as rows; TIKI multiplies points on the left.
        let [x, y, z, w] = self.0;
        let [a, b, c] = p;
        let u = 2. * (y * c - z * b);
        let v = 2. * (z * a - x * c);
        let t = 2. * (x * b - y * a);
        [
            a - w * u + y * t - z * v,
            b - w * v + z * u - x * t,
            c - w * t + x * v - y * u,
        ]
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    pub translation: Vec3,
    pub rotation: Rotation,
}
impl Default for Transform {
    fn default() -> Self {
        Self {
            translation: [0.; 3],
            rotation: Rotation::IDENTITY,
        }
    }
}
impl Transform {
    pub fn compose(self, local: Self) -> Self {
        let moved = self.rotation.rotate(local.translation);
        Self {
            translation: array::from_fn(|i| self.translation[i] + moved[i]),
            rotation: local.rotation.compose(self.rotation),
        }
    }

    /// Row basis used by skelBoneCache_t and prepared vertex skinning.
    pub fn palette_bone(self) -> Bone {
        let row = |axis| {
            let [a, b, c] = self.rotation.rotate(axis);
            [a, b, c, 0.]
        };
        let [x, y, z] = self.translation;
        Bone {
            offset: [x, y, z, 0.],
            matrix: [row([1., 0., 0.]), row([0., 1., 0.]), row([0., 0., 1.])],
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Orientation {
    /// Sampled local rotation composed with the parent.
    Local,
    /// Blend the evaluated orientation toward a target's model-space orientation.
    Target { bone: usize, weight: f32 },
    /// TIKI average-rotation bone. Translation still follows its own parent.
    Average {
        first: usize,
        second: usize,
        weight: f32,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct Joint {
    pub parent: Option<usize>,
    pub rest: Transform,
    pub orientation: Orientation,
}

/// Optional SKC channel indices for a joint. Bind names to indices once per clip.
#[derive(Debug, Clone, Copy, Default)]
pub struct JointChannels {
    pub position: Option<usize>,
    pub rotation: Option<usize>,
}

pub struct Skeleton {
    joints: Vec<Joint>,
    order: Vec<usize>,
}

/// Blend complete sampled poses in input order, relative to their accumulated
/// weight. A bone with no animation layers uses its bind transform.
pub struct Layer<'a> {
    pub local: &'a [Transform],
    pub weight: f32,
}
pub struct Actor<'a> {
    pub layers: &'a [Layer<'a>],
    /// Model-space orientation adjustments, applied after constraints and before children.
    pub controllers: &'a [(usize, Rotation)],
    pub interpolation: Interpolation,
}
#[derive(Debug, PartialEq)]
pub struct EvaluatedPose {
    pub bones: Vec<Transform>,
}

impl EvaluatedPose {
    pub fn tag(&self, bone: usize, local: Transform) -> Result<Transform> {
        self.bones
            .get(bone)
            .map(|world| world.compose(local))
            .ok_or(Error("invalid tag bone"))
    }
}

impl Skeleton {
    pub fn new(joints: Vec<Joint>) -> Result<Self> {
        let n = joints.len();
        let mut pending = vec![0; n];
        let mut consumers = vec![Vec::new(); n];
        for (i, joint) in joints.iter().enumerate() {
            let (a, b, weight) = match joint.orientation {
                Orientation::Local => (None, None, 0.),
                Orientation::Target { bone, weight } => (Some(bone), None, weight),
                Orientation::Average {
                    first,
                    second,
                    weight,
                } => (Some(first), Some(second), weight),
            };
            if !(0. ..=1.).contains(&weight) {
                return Err(Error("invalid target weight"));
            }
            for dep in [joint.parent, a, b].into_iter().flatten() {
                consumers
                    .get_mut(dep)
                    .ok_or(Error("invalid bone reference"))?
                    .push(i);
                pending[i] += 1;
            }
        }
        let mut ready: VecDeque<_> = (0..n).filter(|&i| pending[i] == 0).collect();
        let mut order = Vec::with_capacity(n);
        while let Some(i) = ready.pop_front() {
            order.push(i);
            for &child in &consumers[i] {
                pending[child] -= 1;
                if pending[child] == 0 {
                    ready.push_back(child);
                }
            }
        }
        if order.len() != n {
            return Err(Error("cyclic skeleton"));
        }
        Ok(Self { joints, order })
    }

    /// Resolve one dense or RLE clip frame into the bone-local samples used by a layer.
    /// Missing position/rotation bindings keep that component of the bind transform.
    pub fn sample_frame(
        &self,
        clip: &crate::formats::Skc,
        frame: usize,
        bindings: &[JointChannels],
    ) -> Result<Vec<Transform>> {
        if frame >= clip.frames.len() || bindings.len() != self.joints.len() {
            return Err(Error("invalid clip frame or channel bindings"));
        }
        self.joints
            .iter()
            .zip(bindings)
            .map(|(joint, binding)| {
                let mut sample = joint.rest;
                if let Some(index) = binding.position {
                    let [x, y, z, _] = clip
                        .sample(index, frame)
                        .ok_or(Error("missing position sample"))?;
                    sample.translation = [x, y, z];
                }
                if let Some(index) = binding.rotation {
                    sample.rotation = Rotation::from_xyzw(
                        clip.sample(index, frame)
                            .ok_or(Error("missing rotation sample"))?,
                    )?;
                }
                Ok(sample)
            })
            .collect()
    }

    pub fn evaluate(&self, actor: &Actor<'_>) -> Result<EvaluatedPose> {
        let mut bones: Vec<_> = self.joints.iter().map(|b| b.rest).collect();
        let mut sum = 0f64;
        for layer in actor.layers {
            if layer.local.len() != bones.len() || !layer.weight.is_finite() || layer.weight < 0. {
                return Err(Error("invalid pose layer"));
            }
            if layer.weight == 0. {
                continue;
            }
            sum += f64::from(layer.weight);
            let t = (f64::from(layer.weight) / sum) as f32;
            for (p, sample) in bones.iter_mut().zip(layer.local) {
                p.translation =
                    array::from_fn(|i| (1. - t) * p.translation[i] + t * sample.translation[i]);
                p.rotation = p.rotation.blend(sample.rotation, t, actor.interpolation)?;
            }
        }
        let mut controls = vec![None; self.joints.len()];
        for &(i, q) in actor.controllers {
            let slot = controls
                .get_mut(i)
                .ok_or(Error("invalid controller bone"))?;
            if slot.replace(q).is_some() {
                return Err(Error("duplicate controller bone"));
            }
        }
        for &i in &self.order {
            let joint = self.joints[i];
            let mut world = bones[i];
            if let Some(parent) = joint.parent {
                world = bones[parent].compose(world);
            }
            world.rotation = match joint.orientation {
                Orientation::Local => world.rotation,
                Orientation::Target { bone, weight } => {
                    world
                        .rotation
                        .blend(bones[bone].rotation, weight, Interpolation::Slerp)?
                }
                Orientation::Average {
                    first,
                    second,
                    weight,
                } => bones[first].rotation.blend(
                    bones[second].rotation,
                    weight,
                    Interpolation::Slerp,
                )?,
            };
            if let Some(q) = controls[i] {
                world.rotation = world.rotation.compose(q);
            }
            bones[i] = world;
        }
        Ok(EvaluatedPose { bones })
    }

    /// Independent actors share the immutable dependency order. Results and errors
    /// retain input order. The caller can cap workers for an engine job budget.
    pub fn evaluate_batch(
        &self,
        actors: &[Actor<'_>],
        workers: usize,
    ) -> Vec<Result<EvaluatedPose>> {
        let workers = workers.max(1).min(actors.len());
        if workers <= 1 {
            return actors.iter().map(|a| self.evaluate(a)).collect();
        }
        let mut out: Vec<_> = (0..actors.len())
            .map(|_| Err(Error("unevaluated actor")))
            .collect();
        let chunk = actors.len().div_ceil(workers);
        thread::scope(|scope| {
            for (actors, rows) in actors.chunks(chunk).zip(out.chunks_mut(chunk)) {
                scope.spawn(move || {
                    for (actor, row) in actors.iter().zip(rows) {
                        *row = self.evaluate(actor);
                    }
                });
            }
        });
        out
    }
}
