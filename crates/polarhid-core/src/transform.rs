//! Zero-allocation spatial transform and sub-count remainder accumulator.

use crate::profile::{Harmonic, Profile, MAX_HARMONICS};

#[derive(Debug, Clone, Copy, PartialEq)]
struct HarmonicTerm {
    k: f64,
    a: f64,
    b: f64,
}

impl HarmonicTerm {
    const ZERO: Self = Self {
        k: 0.0,
        a: 0.0,
        b: 0.0,
    };
}

/// Pure, `Copy`-able spatial transform (`rotation` + `polar_gain`).
///
/// Uses fixed-capacity stack storage for harmonic terms so the hot path executes
/// with zero heap allocations.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PolarTransform {
    rotation_enabled: bool,
    cos_phi: f64,
    sin_phi: f64,
    gain_enabled: bool,
    min_gain: f64,
    max_gain: f64,
    a0: f64,
    harmonics: [HarmonicTerm; MAX_HARMONICS],
    harmonic_len: usize,
}

impl PolarTransform {
    /// Builds a compiled transform from a validated [`Profile`].
    #[must_use]
    pub fn from_profile(profile: &Profile) -> Self {
        let phi = profile.rotation.angle_deg.to_radians();
        let (sin_phi, cos_phi) = phi.sin_cos();

        let mut harmonics = [HarmonicTerm::ZERO; MAX_HARMONICS];
        let harmonic_len = profile.polar_gain.harmonics.len().min(MAX_HARMONICS);
        for (slot, Harmonic { k, a, b }) in harmonics
            .iter_mut()
            .zip(profile.polar_gain.harmonics.iter().copied())
        {
            *slot = HarmonicTerm { k: k as f64, a, b };
        }

        Self {
            rotation_enabled: profile.rotation.enabled && profile.rotation.angle_deg != 0.0,
            cos_phi,
            sin_phi,
            gain_enabled: profile.polar_gain.enabled,
            min_gain: profile.polar_gain.min_gain,
            max_gain: profile.polar_gain.max_gain,
            a0: profile.polar_gain.a0,
            harmonics,
            harmonic_len,
        }
    }

    /// Evaluates clamped directional gain $g(\theta)$ for polar angle $\theta = \operatorname{atan2}(dy, dx)$.
    #[must_use]
    pub fn gain_at(&self, theta: f64) -> f64 {
        if !self.gain_enabled {
            return 1.0;
        }
        let mut g = self.a0;
        for term in &self.harmonics[..self.harmonic_len] {
            let (sin_kt, cos_kt) = (term.k * theta).sin_cos();
            g += term.a * cos_kt + term.b * sin_kt;
        }
        g.clamp(self.min_gain, self.max_gain)
    }

    /// Applies sensor rotation $R(\phi)$ and directional gain $g(\theta)$ to a continuous vector.
    #[must_use]
    pub fn transform_vec(&self, dx: f64, dy: f64) -> (f64, f64) {
        if dx == 0.0 && dy == 0.0 {
            return (0.0, 0.0);
        }

        let (rx, ry) = if self.rotation_enabled {
            (
                dx * self.cos_phi - dy * self.sin_phi,
                dx * self.sin_phi + dy * self.cos_phi,
            )
        } else {
            (dx, dy)
        };

        if !self.gain_enabled {
            return (rx, ry);
        }

        let theta = ry.atan2(rx);
        let gain = self.gain_at(theta);
        (rx * gain, ry * gain)
    }
}

/// Sub-count floating-point remainder accumulator ensuring exact long-run count conservation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RemainderAccumulator {
    rem_x: f64,
    rem_y: f64,
    idle_reset_ns: u64,
    last_event_ns: Option<u64>,
}

impl RemainderAccumulator {
    /// Creates an accumulator with optional idle reset timeout in milliseconds (`0` disables).
    #[must_use]
    pub const fn new(idle_reset_ms: u64) -> Self {
        Self {
            rem_x: 0.0,
            rem_y: 0.0,
            idle_reset_ns: idle_reset_ms.saturating_mul(1_000_000),
            last_event_ns: None,
        }
    }

    /// Quantizes continuous `(vx, vy)` into integer sensor counts while carrying remainders.
    pub fn quantize(&mut self, vx: f64, vy: f64, timestamp_ns: Option<u64>) -> (i32, i32) {
        if let (Some(ts), Some(prev)) = (timestamp_ns, self.last_event_ns) {
            if self.idle_reset_ns > 0 && ts.saturating_sub(prev) >= self.idle_reset_ns {
                self.rem_x = 0.0;
                self.rem_y = 0.0;
            }
        }
        if timestamp_ns.is_some() {
            self.last_event_ns = timestamp_ns;
        }

        if !vx.is_finite() || !vy.is_finite() {
            return (0, 0);
        }

        let target_x = vx + self.rem_x;
        let out_x = target_x.round() as i32;
        self.rem_x = target_x - f64::from(out_x);

        let target_y = vy + self.rem_y;
        let out_y = target_y.round() as i32;
        self.rem_y = target_y - f64::from(out_y);

        (out_x, out_y)
    }

    /// Returns the currently buffered fractional remainders `(rem_x, rem_y)`.
    #[must_use]
    pub const fn remainders(&self) -> (f64, f64) {
        (self.rem_x, self.rem_y)
    }

    /// Clears buffered fractional remainders and idle timestamp state.
    pub const fn reset(&mut self) {
        self.rem_x = 0.0;
        self.rem_y = 0.0;
        self.last_event_ns = None;
    }

    /// Updates the idle reset duration without clearing accumulated remainders.
    pub const fn set_idle_reset_ms(&mut self, idle_reset_ms: u64) {
        self.idle_reset_ns = idle_reset_ms.saturating_mul(1_000_000);
    }
}

/// Complete stateful spatial filter combining [`PolarTransform`] and [`RemainderAccumulator`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PolarFilter {
    transform: PolarTransform,
    accumulator: RemainderAccumulator,
}

impl PolarFilter {
    /// Constructs a filter from a validated [`Profile`].
    #[must_use]
    pub fn from_profile(profile: &Profile) -> Self {
        Self {
            transform: PolarTransform::from_profile(profile),
            accumulator: RemainderAccumulator::new(profile.daemon.idle_reset_ms),
        }
    }

    /// Applies rotation, polar gain, and sub-count remainder accumulation to one `EV_SYN` frame.
    pub fn apply(&mut self, dx: i32, dy: i32, timestamp_ns: Option<u64>) -> (i32, i32) {
        if dx == 0 && dy == 0 {
            return (0, 0);
        }
        let (vx, vy) = self.transform.transform_vec(f64::from(dx), f64::from(dy));
        self.accumulator.quantize(vx, vy, timestamp_ns)
    }

    /// Hot-reloads the filter from a new validated profile while keeping remainders intact.
    pub fn update_profile(&mut self, profile: &Profile) {
        self.transform = PolarTransform::from_profile(profile);
        self.accumulator
            .set_idle_reset_ms(profile.daemon.idle_reset_ms);
    }

    /// Resets the internal remainder accumulator (e.g., on `SYN_DROPPED` or bypass toggle).
    pub const fn reset(&mut self) {
        self.accumulator.reset();
    }

    /// Exposes the underlying immutable transform.
    #[must_use]
    pub const fn transform(&self) -> &PolarTransform {
        &self.transform
    }

    /// Exposes the underlying remainder accumulator.
    #[must_use]
    pub const fn accumulator(&self) -> &RemainderAccumulator {
        &self.accumulator
    }
}
