//! Wrist-tilt estimation, ballistic flick segmentation, and robust Fourier fitting.

use crate::ab_stats::{evaluate_ab_trials, AbSummary};
use crate::error::PolarError;
use crate::profile::{
    DaemonConfig, Harmonic, PolarGainConfig, Profile, ProfileMeta, RotationConfig, MAX_HARMONICS,
    MAX_ROTATION_DEG, PROFILE_VERSION,
};
use crate::recording::{FlickTrial, SweepTrial, TrialRecording};

/// Configuration for horizontal sweep wrist-tilt estimation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TiltEstimatorConfig {
    /// Minimum net horizontal counts for a sweep to be accepted.
    pub min_sweep_counts: f64,
    /// Maximum allowed sweep duration in milliseconds.
    pub max_sweep_ms: u64,
}

impl Default for TiltEstimatorConfig {
    fn default() -> Self {
        Self {
            min_sweep_counts: 120.0,
            max_sweep_ms: 3_000,
        }
    }
}

/// Normalized 2D sweep polyline for visualization (`x in [-1, 1]`).
#[derive(Debug, Clone, PartialEq)]
pub struct SweepTrajectory {
    /// Raw sweep points `(x, y)` normalized by sweep span.
    pub raw_points: Vec<(f64, f64)>,
    /// Sweep points after applying estimated rotation correction.
    pub corrected_points: Vec<(f64, f64)>,
    /// Individual sweep measured tilt in degrees before negation.
    pub tilt_deg: f64,
}

/// Output of wrist-tilt sweep calibration.
#[derive(Debug, Clone, PartialEq)]
pub struct TiltEstimate {
    /// Recommended `rotation.angle_deg` correction (`-median_measured_tilt`).
    pub correction_deg: f64,
    /// Interquartile range of individual sweep tilts in degrees (lower = more consistent).
    pub iqr_deg: f64,
    /// Number of valid sweeps accepted.
    pub valid_sweeps: usize,
    /// Number of sweeps rejected as too short, slow, or vertical.
    pub rejected_sweeps: usize,
    /// Normalized sweep trajectories for report plotting.
    pub trajectories: Vec<SweepTrajectory>,
}

/// Configuration for ballistic vs. micro-correction flick segmentation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlickConfig {
    /// Minimum peak ballistic speed in counts/sec to classify as a ballistic flick.
    pub min_peak_speed_cps: f64,
    /// Post-peak speed drop threshold ratio (`s <= drop_ratio * s_peak`).
    pub drop_ratio: f64,
    /// Gaussian kernel standard deviation in milliseconds (`1 ms` grid).
    pub smoothing_sigma_ms: f64,
    /// Minimum target distance in counts.
    pub min_target_radius: f64,
}

impl Default for FlickConfig {
    fn default() -> Self {
        Self {
            min_peak_speed_cps: 300.0,
            drop_ratio: 0.15,
            smoothing_sigma_ms: 8.0,
            min_target_radius: 40.0,
        }
    }
}

/// Configuration for IRLS Ridge-regularized Fourier curve fitting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PolarFitConfig {
    /// Fourier harmonic order `K` (`1..=MAX_HARMONICS`).
    pub harmonics_order: usize,
    /// Ridge regularization penalty `lambda` on non-constant harmonics.
    pub ridge_lambda: f64,
    /// Lower safety clamp on fitted gain.
    pub min_gain: f64,
    /// Upper safety clamp on fitted gain.
    pub max_gain: f64,
    /// Whether to normalize mean directional gain `a0` to `1.0`.
    pub preserve_mean_sensitivity: bool,
}

impl Default for PolarFitConfig {
    fn default() -> Self {
        Self {
            harmonics_order: 3,
            ridge_lambda: 0.35,
            min_gain: 0.50,
            max_gain: 2.00,
            preserve_mean_sensitivity: true,
        }
    }
}

/// Reason a flick trial was excluded from calibration fitting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlickRejectReason {
    /// Target radius was below `min_target_radius` or non-finite.
    InvalidTarget,
    /// Trial had too few samples or non-positive duration.
    TooShort,
    /// Peak velocity did not exceed `min_peak_speed_cps` (slow drag, not a flick).
    TooSlow,
    /// User moved substantially opposite to the target (`rho <= 0.25`).
    WrongDirection,
}

/// Extracted kinematic measurements from a single ballistic flick trial.
#[derive(Debug, Clone, PartialEq)]
pub struct FlickMetrics {
    /// Target polar angle in `[-pi, pi]` (screen space, after applying `rotation_deg`).
    pub target_angle_rad: f64,
    /// Target radial distance in counts.
    pub target_radius: f64,
    /// Projected ballistic radial ratio (`< 1.0` underflick, `> 1.0` overshoot).
    pub ballistic_ratio: f64,
    /// Ideal directional gain multiplier (`clamp(1.0 / ballistic_ratio, ...)`).
    pub implied_gain: f64,
    /// Signed angular error at ballistic endpoint in degrees.
    pub angular_error_deg: f64,
    /// Peak smoothed speed in counts/sec.
    pub peak_speed_cps: f64,
    /// Duration of the initial ballistic throw in milliseconds.
    pub ballistic_ms: f64,
    /// Total trial duration until click in milliseconds.
    pub total_ms: f64,
    /// Whether initial ballistic throw overshot target radius (`ballistic_ratio > 1.05`).
    pub overshot: bool,
}

/// Aggregate calibration and kinematics analysis summary.
#[derive(Debug, Clone, PartialEq)]
pub struct AnalysisReport {
    /// Wrist-tilt sweep calibration summary (`None` if no sweeps were recorded).
    pub tilt: Option<TiltEstimate>,
    /// Accepted ballistic flick metrics.
    pub flicks: Vec<FlickMetrics>,
    /// Count of rejected flick trials.
    pub rejected_flicks: usize,
    /// Mean absolute ballistic error `mean(|1.0 - rho|)`.
    pub mean_abs_ballistic_error: f64,
    /// Fraction of trials that overshot the target (`rho > 1.05`).
    pub overshoot_rate: f64,
    /// Ratio of `max_theta g(theta) / min_theta g(theta)` (`1.0` = perfectly isotropic).
    pub anisotropy_index: f64,
    /// Optional blind A/B validation summary.
    pub ab_summary: Option<AbSummary>,
}

/// Estimates natural wrist tilt from horizontal sweep trials.
///
/// # Errors
/// Returns [`PolarError::Calibration`] when fewer than 3 valid sweeps exist.
pub fn estimate_wrist_tilt(
    sweeps: &[SweepTrial],
    cfg: &TiltEstimatorConfig,
) -> Result<TiltEstimate, PolarError> {
    let mut angles_deg = Vec::new();
    let mut raw_sweeps = Vec::new();
    let mut rejected = 0_usize;

    for sweep in sweeps {
        let mut total_us = 0_u64;
        let mut cx = 0_i64;
        let mut cy = 0_i64;
        let mut pts = Vec::with_capacity(sweep.samples.len() + 1);
        pts.push((0.0_f64, 0.0_f64));

        for (idx, s) in sweep.samples.iter().enumerate() {
            if idx > 0 {
                total_us = total_us.saturating_add(u64::from(s.dt_us));
            }
            cx += i64::from(s.dx);
            cy += i64::from(s.dy);
            pts.push((cx as f64, cy as f64));
        }

        let dx = cx as f64;
        let dy = cy as f64;
        let elapsed_ms = total_us / 1_000;

        if dx.abs() < cfg.min_sweep_counts || elapsed_ms > cfg.max_sweep_ms || dy.abs() >= dx.abs()
        {
            rejected += 1;
            continue;
        }

        // Fold leftward sweeps so all angles sit near 0 rad.
        let (fx, fy) = if dx < 0.0 { (-dx, -dy) } else { (dx, dy) };
        let tilt_rad = fy.atan2(fx);
        let tilt_deg = tilt_rad.to_degrees();
        angles_deg.push(tilt_deg);

        let scale = dx.abs().max(1.0);
        let sign = if dx < 0.0 { -1.0 } else { 1.0 };
        let normalized_raw: Vec<(f64, f64)> = pts
            .into_iter()
            .map(|(px, py)| ((px * sign) / scale, (py * sign) / scale))
            .collect();
        raw_sweeps.push((normalized_raw, tilt_deg));
    }

    if angles_deg.len() < 3 {
        return Err(PolarError::Calibration(format!(
            "need at least 3 valid horizontal sweeps for tilt estimation (got {}, rejected {rejected})",
            angles_deg.len()
        )));
    }

    let mut sorted = angles_deg;
    sorted.sort_by(f64::total_cmp);
    let median_tilt = quantile_sorted(&sorted, 0.50);
    let q25 = quantile_sorted(&sorted, 0.25);
    let q75 = quantile_sorted(&sorted, 0.75);
    let iqr_deg = (q75 - q25).max(0.0);
    let correction_deg = (-median_tilt).clamp(-MAX_ROTATION_DEG, MAX_ROTATION_DEG);

    let phi = correction_deg.to_radians();
    let (sin_phi, cos_phi) = phi.sin_cos();

    let trajectories = raw_sweeps
        .into_iter()
        .map(|(raw_points, tilt_deg)| {
            let corrected_points = raw_points
                .iter()
                .map(|&(x, y)| (x * cos_phi - y * sin_phi, x * sin_phi + y * cos_phi))
                .collect();
            SweepTrajectory {
                raw_points,
                corrected_points,
                tilt_deg,
            }
        })
        .collect();

    Ok(TiltEstimate {
        correction_deg,
        iqr_deg,
        valid_sweeps: sorted.len(),
        rejected_sweeps: rejected,
        trajectories,
    })
}

/// Segments a single flick trial into its initial ballistic throw and extracts kinematics.
///
/// # Errors
/// Returns [`FlickRejectReason`] if the trial is invalid, too slow, or off-axis.
pub fn segment_ballistic_flick(
    trial: &FlickTrial,
    rotation_deg: f64,
    cfg: &FlickConfig,
) -> Result<FlickMetrics, FlickRejectReason> {
    if !trial.target_x.is_finite() || !trial.target_y.is_finite() {
        return Err(FlickRejectReason::InvalidTarget);
    }
    let phi = rotation_deg.to_radians();
    let (sin_phi, cos_phi) = phi.sin_cos();

    // Rotate target coordinates if sensor rotation is applied to samples consistently,
    // wait: target is in screen space! Samples are raw sensor counts, so applying R(phi)
    // to raw samples maps them into the corrected screen frame where target lives.
    let target_r = trial.target_x.hypot(trial.target_y);
    if target_r < cfg.min_target_radius {
        return Err(FlickRejectReason::InvalidTarget);
    }

    // Trim leading zero-movement frames so t=0 marks movement onset.
    let first_motion_idx = trial
        .samples
        .iter()
        .position(|s| s.dx != 0 || s.dy != 0)
        .ok_or(FlickRejectReason::TooShort)?;

    let active = &trial.samples[first_motion_idx..];
    if active.len() < 3 {
        return Err(FlickRejectReason::TooShort);
    }

    // Build timeline in milliseconds and rotated cumulative positions.
    let mut times_ms = Vec::with_capacity(active.len());
    let mut pos = Vec::with_capacity(active.len());
    let mut t_us = 0_u64;
    let mut px = 0.0_f64;
    let mut py = 0.0_f64;

    for (idx, s) in active.iter().enumerate() {
        if idx > 0 {
            let dt = u64::from(s.dt_us.max(1));
            t_us = t_us.saturating_add(dt);
        }
        let rdx = f64::from(s.dx) * cos_phi - f64::from(s.dy) * sin_phi;
        let rdy = f64::from(s.dx) * sin_phi + f64::from(s.dy) * cos_phi;
        px += rdx;
        py += rdy;
        times_ms.push(t_us as f64 / 1_000.0);
        pos.push((px, py));
    }

    let total_ms = *times_ms.last().unwrap_or(&0.0);
    if total_ms <= 2.0 {
        return Err(FlickRejectReason::TooShort);
    }

    // Bin displacements onto a uniform 1 ms grid (counts/ms * 1000 = counts/sec).
    let n_bins = (total_ms.ceil() as usize).clamp(3, 5_000);
    let mut speed_bins = vec![0.0_f64; n_bins];
    for i in 1..active.len() {
        let delta_x = pos[i].0 - pos[i - 1].0;
        let delta_y = pos[i].1 - pos[i - 1].1;
        let dist = delta_x.hypot(delta_y);
        let bin = (times_ms[i].floor() as usize).min(n_bins - 1);
        speed_bins[bin] += dist * 1_000.0;
    }

    let smoothed = gaussian_smooth_1d(&speed_bins, cfg.smoothing_sigma_ms);

    let (peak_bin, &peak_speed_cps) = smoothed
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .ok_or(FlickRejectReason::TooShort)?;

    if peak_speed_cps < cfg.min_peak_speed_cps {
        return Err(FlickRejectReason::TooSlow);
    }

    // Find ballistic endpoint: first local minimum after peak below 0.55*peak,
    // or first drop below drop_ratio*peak, or end of trial.
    let drop_thresh = cfg.drop_ratio * peak_speed_cps;
    let min_valley_thresh = 0.55 * peak_speed_cps;
    let mut ball_bin = n_bins - 1;
    for i in (peak_bin + 1)..n_bins {
        if smoothed[i] <= drop_thresh {
            ball_bin = i;
            break;
        }
        if i + 1 < n_bins
            && smoothed[i] <= min_valley_thresh
            && smoothed[i] <= smoothed[i - 1]
            && smoothed[i] < smoothed[i + 1]
        {
            ball_bin = i;
            break;
        }
    }

    let ballistic_ms = (ball_bin as f64).min(total_ms);
    let (bx, by) = interpolate_pos(&times_ms, &pos, ballistic_ms);

    let ux = trial.target_x / target_r;
    let uy = trial.target_y / target_r;
    let proj = bx * ux + by * uy;
    let ballistic_ratio = proj / target_r;

    if ballistic_ratio <= 0.25 {
        return Err(FlickRejectReason::WrongDirection);
    }

    let cross = bx * uy - by * ux;
    let angular_error_deg = (-cross).atan2(proj).to_degrees();
    let target_angle_rad = trial.target_y.atan2(trial.target_x);
    let implied_gain = (1.0 / ballistic_ratio).clamp(0.5, 2.0);

    Ok(FlickMetrics {
        target_angle_rad,
        target_radius: target_r,
        ballistic_ratio,
        implied_gain,
        angular_error_deg,
        peak_speed_cps,
        ballistic_ms,
        total_ms,
        overshot: ballistic_ratio > 1.05,
    })
}

/// Fits a smooth $2\pi$-periodic Fourier polar gain curve using Huber-weighted Ridge regression.
///
/// # Errors
/// Returns [`PolarError::Calibration`] when too few flick observations are provided.
pub fn fit_polar_gain(
    metrics: &[FlickMetrics],
    cfg: &PolarFitConfig,
) -> Result<PolarGainConfig, PolarError> {
    let order = cfg.harmonics_order.clamp(1, MAX_HARMONICS);
    let p = 1 + 2 * order;

    if metrics.len() < 4 {
        return Err(PolarError::Calibration(format!(
            "need at least 4 valid flicks to fit polar gain (got {})",
            metrics.len()
        )));
    }

    let n = metrics.len();
    let mut targets = Vec::with_capacity(n);
    let mut design = Vec::with_capacity(n);

    for m in metrics {
        let y = (1.0 / m.ballistic_ratio).clamp(cfg.min_gain, cfg.max_gain);
        targets.push(y);
        let mut row = Vec::with_capacity(p);
        row.push(1.0);
        for k in 1..=order {
            let (sk, ck) = (k as f64 * m.target_angle_rad).sin_cos();
            row.push(ck);
            row.push(sk);
        }
        design.push(row);
    }

    // IRLS with Huber weights to limit outlier misclick influence.
    let mut weights = vec![1.0_f64; n];
    let mut coeffs = vec![0.0_f64; p];
    coeffs[0] = 1.0;

    let huber_delta = 0.12_f64;
    for _iter in 0..6 {
        let mut xtx = vec![vec![0.0_f64; p]; p];
        let mut xty = vec![0.0_f64; p];

        for i in 0..n {
            let w = weights[i];
            let y = targets[i];
            let row = &design[i];
            for r in 0..p {
                xty[r] += w * row[r] * y;
                for c in 0..p {
                    xtx[r][c] += w * row[r] * row[c];
                }
            }
        }

        // Ridge regularization shrinking harmonics toward 0 and a0 gently toward 1.0.
        let a0_prior = 0.05 * cfg.ridge_lambda;
        xtx[0][0] += a0_prior;
        xty[0] += a0_prior * 1.0;
        for (j, row) in xtx.iter_mut().enumerate().take(p).skip(1) {
            row[j] += cfg.ridge_lambda;
        }

        coeffs = solve_linear_system(xtx, xty)?;

        for i in 0..n {
            let pred: f64 = design[i]
                .iter()
                .zip(coeffs.iter())
                .map(|(x, c)| x * c)
                .sum();
            let resid = (targets[i] - pred).abs();
            weights[i] = if resid <= huber_delta {
                1.0
            } else {
                huber_delta / resid
            };
        }
    }

    let raw_a0 = coeffs[0].max(0.25);
    let scale = if cfg.preserve_mean_sensitivity {
        1.0 / raw_a0
    } else {
        1.0
    };
    let a0 = if cfg.preserve_mean_sensitivity {
        1.0
    } else {
        raw_a0.clamp(cfg.min_gain, cfg.max_gain)
    };

    let mut harmonics = Vec::with_capacity(order);
    for k in 1..=order {
        let a = coeffs[2 * k - 1] * scale;
        let b = coeffs[2 * k] * scale;
        harmonics.push(Harmonic { k, a, b });
    }

    Ok(PolarGainConfig {
        enabled: true,
        min_gain: cfg.min_gain,
        max_gain: cfg.max_gain,
        a0,
        harmonics,
    })
}

/// Runs end-to-end calibration analysis on a [`TrialRecording`] and produces a [`Profile`].
///
/// # Errors
/// Returns [`PolarError::Calibration`] when neither valid sweeps nor valid flicks are present.
pub fn analyze_recording(
    recording: &TrialRecording,
    tilt_cfg: &TiltEstimatorConfig,
    flick_cfg: &FlickConfig,
    fit_cfg: &PolarFitConfig,
) -> Result<(AnalysisReport, Profile), PolarError> {
    let tilt = if recording.sweeps.is_empty() {
        None
    } else {
        Some(estimate_wrist_tilt(&recording.sweeps, tilt_cfg)?)
    };

    let rotation_deg = tilt.as_ref().map_or(0.0, |t| t.correction_deg);

    let mut flick_metrics = Vec::new();
    let mut rejected_flicks = 0_usize;
    for flick in &recording.flicks {
        match segment_ballistic_flick(flick, rotation_deg, flick_cfg) {
            Ok(m) => flick_metrics.push(m),
            Err(_) => rejected_flicks += 1,
        }
    }

    if tilt.is_none() && flick_metrics.is_empty() {
        return Err(PolarError::Calibration(
            "recording contains no valid sweeps or flicks".to_owned(),
        ));
    }

    let polar_gain = if flick_metrics.len() >= 4 {
        fit_polar_gain(&flick_metrics, fit_cfg)?
    } else {
        PolarGainConfig {
            enabled: false,
            ..PolarGainConfig::default()
        }
    };

    let mean_abs_ballistic_error = if flick_metrics.is_empty() {
        0.0
    } else {
        flick_metrics
            .iter()
            .map(|m| (1.0 - m.ballistic_ratio).abs())
            .sum::<f64>()
            / flick_metrics.len() as f64
    };

    let overshoot_rate = if flick_metrics.is_empty() {
        0.0
    } else {
        flick_metrics.iter().filter(|m| m.overshot).count() as f64 / flick_metrics.len() as f64
    };

    let profile = Profile {
        version: PROFILE_VERSION,
        meta: ProfileMeta {
            name: recording
                .mouse_name
                .clone()
                .unwrap_or_else(|| "calibrated".to_owned()),
            device_match: recording.vid_pid.clone().unwrap_or_default(),
            preserve_mean_sensitivity: fit_cfg.preserve_mean_sensitivity,
        },
        rotation: RotationConfig {
            enabled: tilt.is_some(),
            angle_deg: rotation_deg,
        },
        polar_gain,
        daemon: DaemonConfig::default(),
    };
    profile.validate()?;

    let xform = crate::transform::PolarTransform::from_profile(&profile);
    let (mut min_g, mut max_g) = (f64::INFINITY, f64::NEG_INFINITY);
    for deg in 0..360 {
        let g = xform.gain_at(f64::from(deg).to_radians());
        min_g = min_g.min(g);
        max_g = max_g.max(g);
    }
    let anisotropy_index = if min_g > 0.0 { max_g / min_g } else { 1.0 };

    let ab_summary = if recording.ab_flicks.is_empty() {
        None
    } else {
        Some(evaluate_ab_trials(&recording.ab_flicks, flick_cfg)?)
    };

    let report = AnalysisReport {
        tilt,
        flicks: flick_metrics,
        rejected_flicks,
        mean_abs_ballistic_error,
        overshoot_rate,
        anisotropy_index,
        ab_summary,
    };

    Ok((report, profile))
}

fn quantile_sorted(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let idx = q.clamp(0.0, 1.0) * (sorted.len() - 1) as f64;
    let lo = idx.floor() as usize;
    let hi = idx.ceil() as usize;
    let frac = idx - lo as f64;
    sorted[lo] * (1.0 - frac) + sorted[hi] * frac
}

fn gaussian_smooth_1d(signal: &[f64], sigma: f64) -> Vec<f64> {
    if signal.is_empty() || sigma <= 0.25 {
        return signal.to_vec();
    }
    let radius = (sigma * 3.0).ceil() as usize;
    let mut kernel = Vec::with_capacity(2 * radius + 1);
    let denom = 2.0 * sigma * sigma;
    let mut ksum = 0.0;
    for d in 0..=(2 * radius) {
        let offset = d as f64 - radius as f64;
        let w = (-(offset * offset) / denom).exp();
        kernel.push(w);
        ksum += w;
    }
    for w in &mut kernel {
        *w /= ksum;
    }

    let n = signal.len();
    let mut out = vec![0.0_f64; n];
    for (i, slot) in out.iter_mut().enumerate() {
        let mut acc = 0.0;
        let mut w_acc = 0.0;
        for (k_idx, &w) in kernel.iter().enumerate() {
            if let Some(j) = (i + k_idx).checked_sub(radius) {
                if j < n {
                    acc += signal[j] * w;
                    w_acc += w;
                }
            }
        }
        *slot = if w_acc > 0.0 { acc / w_acc } else { 0.0 };
    }
    out
}

fn interpolate_pos(times_ms: &[f64], pos: &[(f64, f64)], t_ms: f64) -> (f64, f64) {
    if pos.is_empty() {
        return (0.0, 0.0);
    }
    if t_ms <= times_ms[0] {
        return pos[0];
    }
    let last = pos.len() - 1;
    if t_ms >= times_ms[last] {
        return pos[last];
    }
    let idx = times_ms.partition_point(|&t| t < t_ms);
    if idx == 0 {
        return pos[0];
    }
    let t0 = times_ms[idx - 1];
    let t1 = times_ms[idx];
    let span = (t1 - t0).max(1e-6);
    let alpha = ((t_ms - t0) / span).clamp(0.0, 1.0);
    let (x0, y0) = pos[idx - 1];
    let (x1, y1) = pos[idx];
    (x0 + alpha * (x1 - x0), y0 + alpha * (y1 - y0))
}

fn solve_linear_system(mut a: Vec<Vec<f64>>, mut b: Vec<f64>) -> Result<Vec<f64>, PolarError> {
    let n = b.len();
    for col in 0..n {
        let mut pivot = col;
        let mut max_val = a[col][col].abs();
        for (row_idx, row) in a.iter().enumerate().skip(col + 1) {
            if row[col].abs() > max_val {
                max_val = row[col].abs();
                pivot = row_idx;
            }
        }
        if max_val < 1e-12 {
            return Err(PolarError::Calibration(
                "singular linear system during Fourier fit".to_owned(),
            ));
        }
        if pivot != col {
            a.swap(pivot, col);
            b.swap(pivot, col);
        }

        let diag = a[col][col];
        for row in (col + 1)..n {
            let factor = a[row][col] / diag;
            a[row][col] = 0.0;
            for k in (col + 1)..n {
                a[row][k] -= factor * a[col][k];
            }
            b[row] -= factor * b[col];
        }
    }

    let mut x = vec![0.0_f64; n];
    for i in (0..n).rev() {
        let mut sum = b[i];
        for j in (i + 1)..n {
            sum -= a[i][j] * x[j];
        }
        x[i] = sum / a[i][i];
    }
    Ok(x)
}
