//! Controlled blind A/B statistical evaluation for calibrated vs. raw flicks.

use crate::calibration::{segment_ballistic_flick, FlickConfig};
use crate::error::PolarError;
use crate::recording::{AbCondition, FlickTrial};

/// Summary statistics for one arm (`Raw` or `Calibrated`) of a blind A/B run.
#[derive(Debug, Clone, PartialEq)]
pub struct AbGroupStats {
    /// Number of accepted ballistic flick trials in this arm.
    pub count: usize,
    /// Mean absolute ballistic radial error `mean(|1.0 - rho|)`.
    pub mean_abs_error: f64,
    /// Mean total time-to-click in milliseconds.
    pub mean_total_ms: f64,
    /// Fraction of trials that overshot (`rho > 1.05`).
    pub overshoot_rate: f64,
}

/// Overall statistical verdict from a controlled blind A/B run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbVerdict {
    /// Calibrated profile measurably reduced ballistic error (95% CI > 0).
    Improved,
    /// Difference is within noise / statistically indistinguishable.
    Neutral,
    /// Calibrated profile degraded ballistic accuracy (95% CI < 0).
    NeedsRecalibration,
    /// Not enough valid trials in one or both arms (`< 6` per arm).
    InsufficientData,
}

/// Paired/group comparison report between `Raw` and `Calibrated` A/B trials.
#[derive(Debug, Clone, PartialEq)]
pub struct AbSummary {
    /// Control arm (`AbCondition::Raw`).
    pub raw: AbGroupStats,
    /// Treatment arm (`AbCondition::Calibrated`).
    pub calibrated: AbGroupStats,
    /// Mean ballistic error reduction (`raw.mean_abs_error - calibrated.mean_abs_error`; positive = better).
    pub error_reduction: f64,
    /// Mean time-to-target reduction in ms (`raw.mean_total_ms - calibrated.mean_total_ms`; positive = faster).
    pub time_reduction_ms: f64,
    /// Deterministic 95% bootstrap confidence interval `(low, high)` for `error_reduction`.
    pub error_reduction_ci95: (f64, f64),
    /// Statistical conclusion.
    pub verdict: AbVerdict,
}

/// Evaluates randomized blind A/B flick trials.
///
/// Expects `FlickTrial.samples` to represent the effective reticle deltas rendered
/// on screen during each trial (raw counts in `Raw` arm, `PolarFilter`-transformed
/// counts in `Calibrated` arm).
///
/// # Errors
/// Returns [`PolarError::Calibration`] if no A/B-tagged trials are present.
pub fn evaluate_ab_trials(
    trials: &[FlickTrial],
    flick_cfg: &FlickConfig,
) -> Result<AbSummary, PolarError> {
    let mut raw_errs = Vec::new();
    let mut raw_times = Vec::new();
    let mut raw_overshoots = 0_usize;

    let mut cal_errs = Vec::new();
    let mut cal_times = Vec::new();
    let mut cal_overshoots = 0_usize;

    for trial in trials {
        let Some(cond) = trial.ab_condition else {
            continue;
        };
        let Ok(m) = segment_ballistic_flick(trial, 0.0, flick_cfg) else {
            continue;
        };
        let err = (1.0 - m.ballistic_ratio).abs();
        match cond {
            AbCondition::Raw => {
                raw_errs.push(err);
                raw_times.push(m.total_ms);
                if m.overshot {
                    raw_overshoots += 1;
                }
            }
            AbCondition::Calibrated => {
                cal_errs.push(err);
                cal_times.push(m.total_ms);
                if m.overshot {
                    cal_overshoots += 1;
                }
            }
        }
    }

    if raw_errs.is_empty() && cal_errs.is_empty() {
        return Err(PolarError::Calibration(
            "no valid blind A/B trials found".to_owned(),
        ));
    }

    let raw = build_group_stats(&raw_errs, &raw_times, raw_overshoots);
    let calibrated = build_group_stats(&cal_errs, &cal_times, cal_overshoots);

    let error_reduction = raw.mean_abs_error - calibrated.mean_abs_error;
    let time_reduction_ms = raw.mean_total_ms - calibrated.mean_total_ms;

    if raw.count < 6 || calibrated.count < 6 {
        return Ok(AbSummary {
            raw,
            calibrated,
            error_reduction,
            time_reduction_ms,
            error_reduction_ci95: (error_reduction, error_reduction),
            verdict: AbVerdict::InsufficientData,
        });
    }

    let ci = deterministic_bootstrap_diff_ci(&raw_errs, &cal_errs, 2_000);
    let verdict = if ci.0 > 0.0 {
        AbVerdict::Improved
    } else if ci.1 < 0.0 {
        AbVerdict::NeedsRecalibration
    } else {
        AbVerdict::Neutral
    };

    Ok(AbSummary {
        raw,
        calibrated,
        error_reduction,
        time_reduction_ms,
        error_reduction_ci95: ci,
        verdict,
    })
}

fn build_group_stats(errs: &[f64], times: &[f64], overshoots: usize) -> AbGroupStats {
    if errs.is_empty() {
        return AbGroupStats {
            count: 0,
            mean_abs_error: 0.0,
            mean_total_ms: 0.0,
            overshoot_rate: 0.0,
        };
    }
    let n = errs.len() as f64;
    AbGroupStats {
        count: errs.len(),
        mean_abs_error: errs.iter().sum::<f64>() / n,
        mean_total_ms: times.iter().sum::<f64>() / n,
        overshoot_rate: overshoots as f64 / n,
    }
}

fn deterministic_bootstrap_diff_ci(raw: &[f64], cal: &[f64], resamples: usize) -> (f64, f64) {
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let mut diffs = Vec::with_capacity(resamples);
    let nr = raw.len();
    let nc = cal.len();

    for _ in 0..resamples {
        let mut r_sum = 0.0;
        for _ in 0..nr {
            let idx = (xorshift64(&mut state) as usize) % nr;
            r_sum += raw[idx];
        }
        let mut c_sum = 0.0;
        for _ in 0..nc {
            let idx = (xorshift64(&mut state) as usize) % nc;
            c_sum += cal[idx];
        }
        diffs.push((r_sum / nr as f64) - (c_sum / nc as f64));
    }

    diffs.sort_by(f64::total_cmp);
    let lo_idx = ((resamples as f64) * 0.025).floor() as usize;
    let hi_idx = (((resamples as f64) * 0.975).ceil() as usize).min(resamples - 1);
    (diffs[lo_idx], diffs[hi_idx])
}

const fn xorshift64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}
