//! Mixer controls operate in linear amplitude and PCM frames.
fn unit(x: f32) -> f32 {
    if x.is_nan() { 0.0 } else { x.clamp(0.0, 1.0) }
}

pub fn gain_envelope(from: f32, to: f32, elapsed: u64, duration: u64) -> f32 {
    let t = if duration == 0 {
        1.0
    } else {
        elapsed.min(duration) as f32 / duration as f32
    };
    unit(from) * (1.0 - t) + unit(to) * t
}

pub fn distance_gain(distance: f32, near: f32, far: f32) -> f32 {
    if !distance.is_finite() || !near.is_finite() || !far.is_finite() {
        return 0.0;
    }
    if distance <= near {
        return 1.0;
    }
    if distance >= far {
        return 0.0;
    }
    unit((far - distance) / (far - near))
}

/// Equal-power left and right gains for a pan position in [-1, 1].
pub fn stereo_pan(pan: f32) -> (f32, f32) {
    let t = unit((if pan.is_nan() { 0.0 } else { pan } + 1.0) * 0.5);
    ((1.0 - t).sqrt(), t.sqrt())
}

/// Play the intro once, then wrap at the exclusive end of the loop.
pub struct LoopRange {
    start: u64,
    end: u64,
    position: u64,
}

impl LoopRange {
    pub fn new(start: u64, end: u64) -> Option<Self> {
        (start < end).then_some(Self {
            start,
            end,
            position: 0,
        })
    }
    pub fn position(&self) -> u64 {
        self.position
    }
    pub fn advance(&mut self, frames: u64) -> u64 {
        let remaining = self.end - self.position;
        self.position = if frames < remaining {
            self.position + frames
        } else {
            self.start + (frames - remaining) % (self.end - self.start)
        };
        self.position
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fades_from_current_gain_and_saturates() {
        assert_eq!(gain_envelope(0.5, 0., 1, 2), 0.25);
        assert_eq!(gain_envelope(-2., 2., 0, 2), 0.);
        assert_eq!(gain_envelope(-2., 2., 5, 2), 1.);
        assert_eq!(gain_envelope(1., 0.25, 0, 0), 0.25);
    }
    #[test]
    fn attenuation_handles_limits() {
        assert_eq!(distance_gain(0., 1., 5.), 1.);
        assert_eq!(distance_gain(3., 1., 5.), 0.5);
        assert_eq!(distance_gain(6., 1., 5.), 0.);
        assert_eq!(distance_gain(3., 2., 2.), 0.);
        assert_eq!(distance_gain(f32::NAN, 0., 1.), 0.);
    }
    #[test]
    fn pan_preserves_power() {
        assert_eq!(stereo_pan(-2.), (1., 0.));
        assert_eq!(stereo_pan(2.), (0., 1.));
        for p in [0., -0.25, 0.5, f32::NAN] {
            let (l, r) = stereo_pan(p);
            assert!((l * l + r * r - 1.).abs() < 1e-6);
        }
    }
    #[test]
    fn loops_wrap_at_exact_boundaries_without_overflow() {
        assert!(LoopRange::new(4, 4).is_none());
        let mut r = LoopRange::new(3, 7).unwrap();
        assert_eq!(r.advance(6), 6);
        assert_eq!(r.advance(1), 3);
        assert_eq!(r.advance(10), 5);
        assert_eq!(r.advance(u64::MAX), 4);
        assert_eq!(r.position(), 4);
    }
}
