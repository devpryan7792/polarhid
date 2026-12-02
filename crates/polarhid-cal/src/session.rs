//! Pure state machine and trial scheduler for `polarhid-cal`.

use polarhid_core::{
    analyze_recording, estimate_wrist_tilt, render_html_report, render_svg_report,
    segment_ballistic_flick, AbCondition, AnalysisReport, FlickConfig, FlickRejectReason,
    FlickTrial, PolarFilter, PolarFitConfig, Profile, RawSample, SweepTrial, TiltEstimate,
    TiltEstimatorConfig, TrialRecording,
};
use std::f64::consts::PI;
use std::fs;
use std::path::{Path, PathBuf};

/// Interactive session configuration parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct CalConfig {
    /// Number of horizontal sweeps to capture in Stage 1.
    pub sweeps_target: usize,
    /// Number of angular directions (`8` or `16`).
    pub flick_angles: usize,
    /// Number of full passes across all angles.
    pub flick_rounds: usize,
    /// Number of blind A/B trials (split evenly between Raw and Calibrated).
    pub ab_trials: usize,
    /// Initial Ridge regularization `lambda` for Fourier fitting.
    pub ridge_lambda: f64,
    /// If `true`, keeps `polar_gain.enabled = false` (sensor rotation only).
    pub rotation_only: bool,
    /// Preserve overall mean sensitivity (`a0 = 1.0`).
    pub preserve_mean_sensitivity: bool,
}

impl Default for CalConfig {
    fn default() -> Self {
        Self {
            sweeps_target: 12,
            flick_angles: 16,
            flick_rounds: 2,
            ab_trials: 24,
            ridge_lambda: 0.35,
            rotation_only: false,
            preserve_mean_sensitivity: true,
        }
    }
}

/// Active screen/stage in the interactive workflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Intro screen explaining workflow & controls.
    Welcome,
    /// Stage 1: natural horizontal sweeps for wrist-tilt estimation.
    WristTiltSweep,
    /// Stage 2: center-outward flick calibration across angles.
    PolarFlicks,
    /// Stage 3: live polar radar & curve inspector (`lambda` / rotation-only tuning).
    CurveInspector,
    /// Stage 4: controlled randomized blind A/B verification.
    BlindAb,
    /// Stage 5: final results, A/B statistical verdict, and export.
    Results,
}

/// Sub-state inside center-outward flick stages (`PolarFlicks` and `BlindAb`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FlickPhase {
    /// User must click the center anchor dot to arm the next target.
    WaitingForCenter,
    /// Target spawned at `(tx, ty)` relative to screen center; recording motion.
    TargetActive {
        /// Target X offset from screen center in pixels/counts.
        tx: f64,
        /// Target Y offset from screen center in pixels/counts.
        ty: f64,
    },
}

/// Logical key commands dispatched from the window loop into [`CalSession`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiAction {
    /// Start or confirm current stage (`Space` / `Enter`).
    Primary,
    /// Skip Stage 1 sweeps or skip straight to Results (`S`).
    Skip,
    /// Enter Blind A/B verification from `CurveInspector` (`A`).
    StartBlindAb,
    /// Toggle rotation-only vs. full polar gain (`R`).
    ToggleRotationOnly,
    /// Increase smoothing `lambda` (`Up` / `+`).
    IncreaseSmoothing,
    /// Decrease smoothing `lambda` (`Down` / `-`).
    DecreaseSmoothing,
}

/// Result paths written by [`CalSession::export_outputs`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportSummary {
    /// Saved `profile.toml` path.
    pub profile: PathBuf,
    /// Saved `polarhid-report.svg` path.
    pub svg: PathBuf,
    /// Saved `polarhid-report.html` path.
    pub html: PathBuf,
}

/// Stateful calibration session independent of windowing libraries.
#[derive(Debug)]
pub struct CalSession {
    /// Current workflow stage.
    pub stage: Stage,
    /// Session configuration.
    pub config: CalConfig,
    /// Recorded session data (`sweeps`, `flicks`, `ab_flicks`).
    pub recording: TrialRecording,
    /// Current reticle offset from screen center `(dx, dy)`.
    pub reticle: (f64, f64),
    /// Live trail points during an active sweep or flick.
    pub trail: Vec<(f64, f64)>,
    /// Current sub-phase for flick/AB stages.
    pub flick_phase: FlickPhase,
    /// Short status banner shown to the user.
    pub status_banner: String,
    /// Live wrist-tilt estimate once sweeps complete.
    pub tilt_estimate: Option<TiltEstimate>,
    /// Latest full analysis report & candidate profile.
    pub analysis: Option<(AnalysisReport, Profile)>,
    /// Exported artifact paths once saved.
    pub exported: Option<ExportSummary>,

    active_samples: Vec<RawSample>,
    sweep_last_dir: i32,
    flick_queue: Vec<(f64, f64)>,
    ab_queue: Vec<(f64, f64, AbCondition)>,
    ab_filter: Option<PolarFilter>,
    ab_active_cond: Option<AbCondition>,
    rng_state: u64,
}

impl CalSession {
    /// Creates a new interactive calibration session.
    #[must_use]
    pub fn new(config: CalConfig) -> Self {
        let mut session = Self {
            stage: Stage::Welcome,
            config,
            recording: TrialRecording::default(),
            reticle: (0.0, 0.0),
            trail: Vec::with_capacity(256),
            flick_phase: FlickPhase::WaitingForCenter,
            status_banner: "Press SPACE or click Start to begin.".to_owned(),
            tilt_estimate: None,
            analysis: None,
            exported: None,
            active_samples: Vec::with_capacity(256),
            sweep_last_dir: 0,
            flick_queue: Vec::new(),
            ab_queue: Vec::new(),
            ab_filter: None,
            ab_active_cond: None,
            rng_state: 0x517C_C1B7_2722_0A95,
        };
        session.rebuild_flick_queue();
        session
    }

    /// Returns whether cursor should be locked to raw relative capture in the current stage.
    #[must_use]
    pub const fn wants_cursor_lock(&self) -> bool {
        matches!(
            self.stage,
            Stage::WristTiltSweep | Stage::PolarFlicks | Stage::BlindAb
        )
    }

    /// Progress counters `(completed, total)` for the active capture stage.
    #[must_use]
    pub fn stage_progress(&self) -> (usize, usize) {
        match self.stage {
            Stage::WristTiltSweep => (self.recording.sweeps.len(), self.config.sweeps_target),
            Stage::PolarFlicks => {
                let done = self.recording.flicks.len();
                (done, done + self.flick_queue.len())
            }
            Stage::BlindAb => {
                let done = self.recording.ab_flicks.len();
                (done, done + self.ab_queue.len())
            }
            _ => (0, 0),
        }
    }

    /// Handles a keyboard/UI command.
    pub fn handle_action(&mut self, action: UiAction) {
        match (self.stage, action) {
            (Stage::Welcome, UiAction::Primary) => {
                self.begin_sweeps();
            }
            (Stage::Welcome, UiAction::Skip) => {
                self.begin_flicks();
            }
            (Stage::WristTiltSweep, UiAction::Skip) => {
                self.finish_sweeps_or_skip();
            }
            (Stage::PolarFlicks, UiAction::Skip) => {
                self.enter_inspector();
            }
            (Stage::CurveInspector, UiAction::ToggleRotationOnly) => {
                self.config.rotation_only = !self.config.rotation_only;
                self.recompute_analysis();
            }
            (Stage::CurveInspector, UiAction::IncreaseSmoothing) => {
                self.config.ridge_lambda = (self.config.ridge_lambda + 0.15).min(3.0);
                self.recompute_analysis();
            }
            (Stage::CurveInspector, UiAction::DecreaseSmoothing) => {
                self.config.ridge_lambda = (self.config.ridge_lambda - 0.15).max(0.05);
                self.recompute_analysis();
            }
            (Stage::CurveInspector, UiAction::StartBlindAb | UiAction::Primary) => {
                self.begin_blind_ab();
            }
            (Stage::CurveInspector, UiAction::Skip) => {
                self.stage = Stage::Results;
                "Ready to export profile & reports (press E).".clone_into(&mut self.status_banner);
            }
            (Stage::BlindAb, UiAction::Skip) => {
                self.finish_blind_ab();
            }
            _ => {}
        }
    }

    /// Feeds one raw motion sample `(dt_us, dx, dy)` into the session.
    pub fn on_motion(&mut self, dt_us: u32, dx: i32, dy: i32) {
        if dx == 0 && dy == 0 {
            return;
        }
        match self.stage {
            Stage::WristTiltSweep => self.on_sweep_motion(dt_us, dx, dy),
            Stage::PolarFlicks => self.on_flick_motion(dt_us, dx, dy, false),
            Stage::BlindAb => self.on_flick_motion(dt_us, dx, dy, true),
            _ => {}
        }
    }

    /// Handles a left mouse click in relative-reticle coordinates.
    pub fn on_click(&mut self) {
        match self.stage {
            Stage::Welcome => self.begin_sweeps(),
            Stage::WristTiltSweep => self.commit_current_sweep(),
            Stage::PolarFlicks => self.on_flick_click(false),
            Stage::BlindAb => self.on_flick_click(true),
            _ => {}
        }
    }

    /// Recomputes `analysis` from recorded sweeps, flicks, and blind A/B trials.
    pub fn recompute_analysis(&mut self) {
        let fit_cfg = PolarFitConfig {
            ridge_lambda: self.config.ridge_lambda,
            preserve_mean_sensitivity: self.config.preserve_mean_sensitivity,
            ..PolarFitConfig::default()
        };
        if let Ok((report, mut profile)) = analyze_recording(
            &self.recording,
            &TiltEstimatorConfig::default(),
            &FlickConfig::default(),
            &fit_cfg,
        ) {
            if self.config.rotation_only {
                profile.polar_gain.enabled = false;
            }
            self.analysis = Some((report, profile));
        }
    }

    /// Exports `profile.toml`, `polarhid-report.svg`, and `polarhid-report.html`.
    ///
    /// # Errors
    /// Returns an error if no valid analysis exists or file writes fail.
    pub fn export_outputs(
        &mut self,
        profile_path: &Path,
        report_dir: &Path,
        recording_out: Option<&Path>,
    ) -> Result<ExportSummary, String> {
        self.recompute_analysis();
        let (report, profile) = self
            .analysis
            .as_ref()
            .ok_or_else(|| "no valid calibration data to export".to_owned())?;

        profile
            .save_atomic(profile_path)
            .map_err(|e| format!("failed to save profile: {e}"))?;

        fs::create_dir_all(report_dir)
            .map_err(|e| format!("failed to create {}: {e}", report_dir.display()))?;

        let svg_path = report_dir.join("polarhid-report.svg");
        let html_path = report_dir.join("polarhid-report.html");
        fs::write(&svg_path, render_svg_report(report, profile))
            .map_err(|e| format!("failed to write {}: {e}", svg_path.display()))?;
        fs::write(&html_path, render_html_report(report, profile))
            .map_err(|e| format!("failed to write {}: {e}", html_path.display()))?;

        if let Some(rec_path) = recording_out {
            self.recording
                .save_atomic(rec_path)
                .map_err(|e| format!("failed to save recording: {e}"))?;
        }

        let summary = ExportSummary {
            profile: profile_path.to_path_buf(),
            svg: svg_path,
            html: html_path,
        };
        self.exported = Some(summary.clone());
        self.status_banner = format!("Exported {}", summary.profile.display());
        Ok(summary)
    }

    fn begin_sweeps(&mut self) {
        self.stage = Stage::WristTiltSweep;
        self.reticle = (0.0, 0.0);
        self.trail.clear();
        self.active_samples.clear();
        self.sweep_last_dir = 0;
        "Swipe naturally side-to-side, then CLICK at the end of each sweep."
            .clone_into(&mut self.status_banner);
    }

    fn on_sweep_motion(&mut self, dt_us: u32, dx: i32, dy: i32) {
        self.reticle.0 = (self.reticle.0 + f64::from(dx)).clamp(-420.0, 420.0);
        self.reticle.1 = (self.reticle.1 + f64::from(dy)).clamp(-240.0, 240.0);
        self.active_samples.push(RawSample {
            dt_us: if self.active_samples.is_empty() {
                0
            } else {
                dt_us
            },
            dx,
            dy,
        });
        if self.trail.len() < 512 {
            self.trail.push(self.reticle);
        }
    }

    fn commit_current_sweep(&mut self) {
        if self.active_samples.len() < 4 {
            self.active_samples.clear();
            self.trail.clear();
            self.reticle = (0.0, 0.0);
            "Sweep too short—make a smooth horizontal swipe then click."
                .clone_into(&mut self.status_banner);
            return;
        }
        let samples = std::mem::take(&mut self.active_samples);
        let net_dx: i32 = samples.iter().map(|s| s.dx).sum();
        let dir = net_dx.signum();
        if dir == 0 || net_dx.abs() < 120 {
            self.trail.clear();
            self.reticle = (0.0, 0.0);
            "Swipe wider horizontally (>120 counts) then click."
                .clone_into(&mut self.status_banner);
            return;
        }
        if self.sweep_last_dir != 0 && dir == self.sweep_last_dir {
            "Tip: alternate left and right sweeps for balanced tilt."
                .clone_into(&mut self.status_banner);
        } else {
            self.status_banner = format!(
                "Sweep {}/{} recorded.",
                self.recording.sweeps.len() + 1,
                self.config.sweeps_target
            );
        }
        self.sweep_last_dir = dir;
        self.recording.sweeps.push(SweepTrial { samples });
        self.trail.clear();
        self.reticle = (0.0, 0.0);

        if let Ok(est) =
            estimate_wrist_tilt(&self.recording.sweeps, &TiltEstimatorConfig::default())
        {
            self.status_banner = format!(
                "Sweep {}/{} | Est tilt {:+.2} deg (IQR {:.2})",
                self.recording.sweeps.len(),
                self.config.sweeps_target,
                est.correction_deg,
                est.iqr_deg
            );
            self.tilt_estimate = Some(est);
        }

        if self.recording.sweeps.len() >= self.config.sweeps_target {
            self.begin_flicks();
        }
    }

    fn finish_sweeps_or_skip(&mut self) {
        if self.recording.sweeps.len() >= 3 {
            self.tilt_estimate =
                estimate_wrist_tilt(&self.recording.sweeps, &TiltEstimatorConfig::default()).ok();
        }
        self.begin_flicks();
    }

    fn begin_flicks(&mut self) {
        self.stage = Stage::PolarFlicks;
        self.flick_phase = FlickPhase::WaitingForCenter;
        self.reticle = (0.0, 0.0);
        self.trail.clear();
        self.active_samples.clear();
        "Click the CENTER dot, then flick briskly to the target."
            .clone_into(&mut self.status_banner);
    }

    fn on_flick_motion(&mut self, dt_us: u32, dx: i32, dy: i32, is_ab: bool) {
        let (step_x, step_y) = if is_ab && self.ab_active_cond == Some(AbCondition::Calibrated) {
            if let Some(filter) = &mut self.ab_filter {
                filter.apply(dx, dy, None)
            } else {
                (dx, dy)
            }
        } else {
            (dx, dy)
        };

        self.reticle.0 = (self.reticle.0 + f64::from(step_x)).clamp(-520.0, 520.0);
        self.reticle.1 = (self.reticle.1 + f64::from(step_y)).clamp(-360.0, 360.0);

        if matches!(self.flick_phase, FlickPhase::TargetActive { .. }) {
            self.active_samples.push(RawSample {
                dt_us: if self.active_samples.is_empty() {
                    0
                } else {
                    dt_us
                },
                dx: step_x,
                dy: step_y,
            });
            if self.trail.len() < 512 {
                self.trail.push(self.reticle);
            }
        }
    }

    fn on_flick_click(&mut self, is_ab: bool) {
        match self.flick_phase {
            FlickPhase::WaitingForCenter => {
                if self.reticle.0.hypot(self.reticle.1) <= 26.0 {
                    self.spawn_next_target(is_ab);
                } else {
                    // Gently snap reticle back to center if user clicked while far away
                    self.reticle = (0.0, 0.0);
                    "Reticle centered. Click the CENTER dot to spawn target."
                        .clone_into(&mut self.status_banner);
                }
            }
            FlickPhase::TargetActive { tx, ty } => {
                if self.reticle.0.hypot(self.reticle.1) < 20.0 {
                    return;
                }
                let samples = std::mem::take(&mut self.active_samples);
                self.trail.clear();
                let trial = FlickTrial {
                    target_x: tx,
                    target_y: ty,
                    samples,
                    ab_condition: if is_ab { self.ab_active_cond } else { None },
                };

                let rot_deg = if is_ab {
                    0.0
                } else {
                    self.tilt_estimate
                        .as_ref()
                        .map_or(0.0, |t| t.correction_deg)
                };

                match segment_ballistic_flick(&trial, rot_deg, &FlickConfig::default()) {
                    Ok(m) => {
                        let pct = (m.ballistic_ratio - 1.0) * 100.0;
                        if is_ab {
                            self.recording.ab_flicks.push(trial);
                            self.status_banner = format!(
                                "A/B trial {}/{} recorded ({:.0} ms)",
                                self.recording.ab_flicks.len(),
                                self.recording.ab_flicks.len() + self.ab_queue.len(),
                                m.total_ms
                            );
                        } else {
                            self.recording.flicks.push(trial);
                            self.status_banner = format!(
                                "Flick {} | ballistic {:+.1}% | {:.0} ms",
                                self.recording.flicks.len(),
                                pct,
                                m.ballistic_ms
                            );
                        }
                    }
                    Err(reason) => {
                        // Re-queue target so noisy/slow clicks don't leave gaps
                        let msg = match reason {
                            FlickRejectReason::TooSlow => "Too slow—flick briskly in one throw.",
                            FlickRejectReason::WrongDirection => {
                                "Missed direction—retrying target."
                            }
                            _ => "Invalid trial—retrying target.",
                        };
                        msg.clone_into(&mut self.status_banner);
                        if is_ab {
                            if let Some(cond) = self.ab_active_cond {
                                self.ab_queue.push((tx, ty, cond));
                            }
                        } else {
                            self.flick_queue.push((tx, ty));
                        }
                    }
                }

                self.reticle = (0.0, 0.0);
                self.flick_phase = FlickPhase::WaitingForCenter;
                self.ab_active_cond = None;

                if !is_ab && self.flick_queue.is_empty() {
                    self.enter_inspector();
                } else if is_ab && self.ab_queue.is_empty() {
                    self.finish_blind_ab();
                }
            }
        }
    }

    fn spawn_next_target(&mut self, is_ab: bool) {
        self.reticle = (0.0, 0.0);
        self.trail.clear();
        self.active_samples.clear();

        if is_ab {
            if let Some((tx, ty, cond)) = self.ab_queue.pop() {
                self.ab_active_cond = Some(cond);
                if let Some(f) = &mut self.ab_filter {
                    f.reset();
                }
                self.flick_phase = FlickPhase::TargetActive { tx, ty };
            } else {
                self.finish_blind_ab();
            }
        } else if let Some((tx, ty)) = self.flick_queue.pop() {
            self.flick_phase = FlickPhase::TargetActive { tx, ty };
        } else {
            self.enter_inspector();
        }
    }

    fn enter_inspector(&mut self) {
        self.recompute_analysis();
        self.stage = Stage::CurveInspector;
        self.reticle = (0.0, 0.0);
        "UP/DN: smooth | R: rot-only | A: Blind A/B | E: export"
            .clone_into(&mut self.status_banner);
    }

    fn begin_blind_ab(&mut self) {
        self.recompute_analysis();
        let Some((_, profile)) = &self.analysis else {
            "Need >= 4 flicks before Blind A/B test.".clone_into(&mut self.status_banner);
            return;
        };
        self.ab_filter = Some(PolarFilter::from_profile(profile));
        self.rebuild_ab_queue();
        self.recording.ab_flicks.clear();
        self.stage = Stage::BlindAb;
        self.flick_phase = FlickPhase::WaitingForCenter;
        self.reticle = (0.0, 0.0);
        "Blind A/B: RAW vs CALIBRATED blocks are hidden. Click CENTER to begin."
            .clone_into(&mut self.status_banner);
    }

    fn finish_blind_ab(&mut self) {
        self.recompute_analysis();
        self.stage = Stage::Results;
        self.reticle = (0.0, 0.0);
        "Blind A/B complete. Press E to export profile & reports."
            .clone_into(&mut self.status_banner);
    }

    fn rebuild_flick_queue(&mut self) {
        self.flick_queue.clear();
        let angles = self.config.flick_angles.max(4);
        let rounds = self.config.flick_rounds.max(1);
        for r in 0..rounds {
            for a in 0..angles {
                let theta = -PI + (a as f64) * (2.0 * PI / angles as f64);
                let radius = match (a + r) % 3 {
                    0 => 160.0,
                    1 => 210.0,
                    _ => 260.0,
                };
                self.flick_queue
                    .push((radius * theta.cos(), radius * theta.sin()));
            }
        }
        shuffle_slice(&mut self.rng_state, &mut self.flick_queue);
    }

    fn rebuild_ab_queue(&mut self) {
        self.ab_queue.clear();
        let half = (self.config.ab_trials / 2).max(4);
        // Balanced randomized 4-trial blocks (2 Raw + 2 Calibrated per block).
        let blocks = half.div_ceil(2);
        for b in 0..blocks {
            let mut block = [
                AbCondition::Raw,
                AbCondition::Raw,
                AbCondition::Calibrated,
                AbCondition::Calibrated,
            ];
            shuffle_slice(&mut self.rng_state, &mut block);
            for (slot, cond) in block.into_iter().enumerate() {
                let idx = b * 4 + slot;
                let theta = -PI + ((idx % 8) as f64) * (2.0 * PI / 8.0);
                let radius = if idx % 2 == 0 { 220.0 } else { 280.0 };
                self.ab_queue
                    .push((radius * theta.cos(), radius * theta.sin(), cond));
            }
        }
    }
}

fn shuffle_slice<T>(rng_state: &mut u64, slice: &mut [T]) {
    for i in (1..slice.len()).rev() {
        let j = (next_rand(rng_state) as usize) % (i + 1);
        slice.swap(i, j);
    }
}

const fn next_rand(rng_state: &mut u64) -> u64 {
    let mut x = *rng_state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *rng_state = x;
    x
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simulated_full_calibration_and_export_flow() {
        let cfg = CalConfig {
            sweeps_target: 4,
            flick_angles: 4,
            flick_rounds: 1,
            ab_trials: 12,
            ..CalConfig::default()
        };
        let mut session = CalSession::new(cfg);
        assert_eq!(session.stage, Stage::Welcome);

        session.handle_action(UiAction::Primary);
        assert_eq!(session.stage, Stage::WristTiltSweep);

        // Perform 4 horizontal sweeps
        for s in 0..4 {
            let dir = if s % 2 == 0 { 10 } else { -10 };
            for _ in 0..25 {
                session.on_motion(4_000, dir, 1);
            }
            session.on_click();
        }
        assert_eq!(session.stage, Stage::PolarFlicks);
        assert!(session.tilt_estimate.is_some());

        // Complete all queued flicks
        while session.stage == Stage::PolarFlicks {
            session.on_click(); // click center
            if let FlickPhase::TargetActive { tx, ty } = session.flick_phase {
                let steps = 40;
                let mut ax = 0.0;
                let mut ay = 0.0;
                for i in 1..=steps {
                    let frac = f64::from(i) / f64::from(steps);
                    let dx = (tx * 0.90 * frac - ax).round() as i32;
                    let dy = (ty * 0.90 * frac - ay).round() as i32;
                    ax += f64::from(dx);
                    ay += f64::from(dy);
                    session.on_motion(2_000, dx, dy);
                }
                session.on_click();
            }
        }
        assert_eq!(session.stage, Stage::CurveInspector);
        assert!(session.analysis.is_some());

        // Enter Blind A/B
        session.handle_action(UiAction::StartBlindAb);
        assert_eq!(session.stage, Stage::BlindAb);
        while session.stage == Stage::BlindAb {
            session.on_click(); // click center
            if let FlickPhase::TargetActive { tx, ty } = session.flick_phase {
                let steps = 40;
                let mut ax = 0.0;
                let mut ay = 0.0;
                for i in 1..=steps {
                    let frac = f64::from(i) / f64::from(steps);
                    let dx = (tx * frac - ax).round() as i32;
                    let dy = (ty * frac - ay).round() as i32;
                    ax += f64::from(dx);
                    ay += f64::from(dy);
                    session.on_motion(2_000, dx, dy);
                }
                session.on_click();
            }
        }
        assert_eq!(session.stage, Stage::Results);

        let tmp = std::env::temp_dir().join(format!("polarhid-cal-test-{}", std::process::id()));
        let summary = session
            .export_outputs(
                &tmp.join("profile.toml"),
                &tmp,
                Some(&tmp.join("recording.json")),
            )
            .expect("export should succeed");
        assert!(summary.profile.exists());
        assert!(summary.svg.exists());
        assert!(summary.html.exists());
        assert!(tmp.join("recording.json").exists());
        let _ = fs::remove_dir_all(&tmp);
    }
}
