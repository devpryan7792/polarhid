//! `polarhid-cal` — Interactive 2D kinematics calibrator, blind A/B validator, and headless analyzer.

mod app;
mod canvas;
mod font;
mod session;

use app::{run_interactive, ExportTargets};
use clap::Parser;
use polarhid_core::{
    analyze_recording, render_html_report, render_svg_report, AbCondition, AbVerdict, FlickConfig,
    FlickTrial, NativeRecommendations, PolarFitConfig, RawSample, SweepTrial, TiltEstimatorConfig,
    TrialRecording,
};
use polarhid_daemon::config_store::ProfileSet;
use session::CalConfig;
use std::f64::consts::PI;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Debug, Parser)]
#[command(
    name = "polarhid-cal",
    version,
    about = "Interactive 2D mouse kinematics calibrator, blind A/B validator, and headless analyzer"
)]
struct Cli {
    /// Headless mode: analyze an existing `TrialRecording` JSON file and export reports.
    #[arg(long, value_name = "RECORDING_JSON")]
    analyze: Option<PathBuf>,

    /// Generate a realistic synthetic `TrialRecording` fixture JSON file and exit.
    #[arg(long, value_name = "OUT_JSON")]
    generate_demo: Option<PathBuf>,

    /// Launch interactive window in borderless fullscreen.
    #[arg(long)]
    fullscreen: bool,

    /// Number of horizontal wrist-tilt sweeps.
    #[arg(long, default_value_t = 12)]
    sweeps: usize,

    /// Number of angular directions (`8` or `16`).
    #[arg(long, default_value_t = 16)]
    angles: usize,

    /// Number of full flick rounds across all angles.
    #[arg(long, default_value_t = 2)]
    rounds: usize,

    /// Number of blind A/B trials (balanced between Raw and Calibrated).
    #[arg(long, default_value_t = 24)]
    ab_trials: usize,

    /// Ridge smoothing penalty `lambda` for Fourier gain fitting.
    #[arg(long, default_value_t = 0.85)]
    lambda: f64,

    /// Fit rotation only (`polar_gain.enabled = false`).
    #[arg(long)]
    rotation_only: bool,

    /// Output path for `profile.toml`.
    #[arg(long)]
    profile_out: Option<PathBuf>,

    /// Output directory for `polarhid-report.svg` and `polarhid-report.html`.
    #[arg(long, default_value = ".")]
    report_dir: PathBuf,

    /// Optional path to save raw session `recording.json`.
    #[arg(long)]
    record_out: Option<PathBuf>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    if let Some(demo_path) = &cli.generate_demo {
        let rec = build_demo_recording();
        if let Err(err) = rec.save_atomic(demo_path) {
            eprintln!("failed to write demo recording: {err}");
            return ExitCode::FAILURE;
        }
        println!("Generated synthetic recording at {}", demo_path.display());
        return ExitCode::SUCCESS;
    }

    let profile_path = cli
        .profile_out
        .clone()
        .unwrap_or_else(|| ProfileSet::default_config_dir().join("profile.toml"));

    if let Some(rec_path) = &cli.analyze {
        return match run_headless_analyze(rec_path, &cli, &profile_path) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("analysis failed: {err}");
                ExitCode::FAILURE
            }
        };
    }

    let cal_cfg = CalConfig {
        sweeps_target: cli.sweeps,
        flick_angles: cli.angles,
        flick_rounds: cli.rounds,
        ab_trials: cli.ab_trials,
        ridge_lambda: cli.lambda,
        rotation_only: cli.rotation_only,
        preserve_mean_sensitivity: true,
    };
    let targets = ExportTargets {
        profile_path,
        report_dir: cli.report_dir,
        recording_out: cli.record_out,
    };

    match run_interactive(cal_cfg, targets, cli.fullscreen) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}

fn run_headless_analyze(rec_path: &Path, cli: &Cli, profile_path: &Path) -> Result<(), String> {
    let rec = TrialRecording::load(rec_path).map_err(|e| e.to_string())?;
    let fit_cfg = PolarFitConfig {
        ridge_lambda: cli.lambda,
        ..PolarFitConfig::default()
    };
    let (report, mut profile) = analyze_recording(
        &rec,
        &TiltEstimatorConfig::default(),
        &FlickConfig::default(),
        &fit_cfg,
    )
    .map_err(|e| e.to_string())?;

    if cli.rotation_only {
        profile.polar_gain.enabled = false;
    }

    profile
        .save_atomic(profile_path)
        .map_err(|e| e.to_string())?;

    fs::create_dir_all(&cli.report_dir)
        .map_err(|e| format!("failed to create {}: {e}", cli.report_dir.display()))?;
    let svg_path = cli.report_dir.join("polarhid-report.svg");
    let html_path = cli.report_dir.join("polarhid-report.html");
    fs::write(&svg_path, render_svg_report(&report, &profile)).map_err(|e| e.to_string())?;
    fs::write(&html_path, render_html_report(&report, &profile)).map_err(|e| e.to_string())?;

    println!("polarhid-cal analysis complete");
    println!("  rotation:        {:+.2} deg", profile.rotation.angle_deg);
    println!("  anisotropy:      {:.3}x", report.anisotropy_index);
    println!(
        "  mean |1 - rho|:  {:.1}% ({} flicks, {} rejected)",
        report.mean_abs_ballistic_error * 100.0,
        report.flicks.len(),
        report.rejected_flicks
    );
    if let Some(ab) = &report.ab_summary {
        let verdict = match ab.verdict {
            AbVerdict::Improved => "IMPROVED (95% CI > 0)",
            AbVerdict::Neutral => "NEUTRAL",
            AbVerdict::NeedsRecalibration => "NEEDS RECALIBRATION",
            AbVerdict::InsufficientData => "INSUFFICIENT DATA",
        };
        println!(
            "  blind A/B:       {verdict} | error {:+.2}% pts | time {:+.1} ms",
            ab.error_reduction * 100.0,
            ab.time_reduction_ms
        );
    }
    let rec_out = NativeRecommendations::from_profile(&report, &profile);
    println!(
        "  no-daemon tips:  Hyprland rotation={} | Sway rotation_angle={:.2} | V/H ratio={:.2}x",
        rec_out.rotation_cw_int, rec_out.rotation_cw_deg, rec_out.vert_to_horiz_ratio
    );
    println!("  game advice:     {}", rec_out.game_advice);
    println!("  profile saved:   {}", profile_path.display());
    println!("  svg report:      {}", svg_path.display());
    println!("  html report:     {}", html_path.display());
    Ok(())
}

fn build_demo_recording() -> TrialRecording {
    let mut rec = TrialRecording {
        mouse_name: Some("Demo Optical Mouse (1000Hz)".to_owned()),
        vid_pid: Some("046d:c094".to_owned()),
        polling_rate_hz: Some(1_000),
        ..TrialRecording::default()
    };

    for i in 0..12_u32 {
        let span = if i % 2 == 0 { 420.0 } else { -420.0 };
        let tilt = (4.2_f64 + if i % 3 == 0 { 0.3 } else { -0.2 }).to_radians();
        rec.sweeps.push(make_demo_sweep(span, tilt));
    }

    let rot = 4.2_f64.to_radians();
    for round in 0..2_u32 {
        for idx in 0..16_u32 {
            let theta = -PI + f64::from(idx) * (2.0 * PI / 16.0);
            let radius = if (idx + round) % 2 == 0 { 240.0 } else { 300.0 };
            // Typical human wrist profile: slight horizontal underflick & vertical overshoot
            let rho = 1.0 - 0.11 * (2.0 * theta).cos() + 0.04 * theta.sin();
            rec.flicks
                .push(make_demo_flick(theta + rot, radius, rho, None));
        }
    }

    for idx in 0..12_u32 {
        let theta = f64::from(idx) * (2.0 * PI / 12.0);
        rec.ab_flicks
            .push(make_demo_flick(theta, 250.0, 0.87, Some(AbCondition::Raw)));
        rec.ab_flicks.push(make_demo_flick(
            theta,
            250.0,
            0.98,
            Some(AbCondition::Calibrated),
        ));
    }
    rec
}

fn make_demo_sweep(span_x: f64, tilt_rad: f64) -> SweepTrial {
    let span_y = span_x * tilt_rad.tan();
    let mut samples = Vec::with_capacity(60);
    let mut ax = 0.0;
    let mut ay = 0.0;
    for i in 1..=60_u32 {
        let t = f64::from(i) / 60.0;
        let s = t * t * (3.0 - 2.0 * t);
        let dx = (span_x * s - ax).round() as i32;
        let dy = (span_y * s - ay).round() as i32;
        ax += f64::from(dx);
        ay += f64::from(dy);
        samples.push(RawSample {
            dt_us: if i == 1 { 0 } else { 4_000 },
            dx,
            dy,
        });
    }
    SweepTrial { samples }
}

fn make_demo_flick(
    angle_rad: f64,
    radius: f64,
    ballistic_ratio: f64,
    ab_condition: Option<AbCondition>,
) -> FlickTrial {
    let ux = angle_rad.cos();
    let uy = angle_rad.sin();
    let mut samples = Vec::new();
    let mut ax = 0.0;
    let mut ay = 0.0;

    let ball_dist = radius * ballistic_ratio;
    for i in 1..=50_u32 {
        let t = f64::from(i) / 50.0;
        let s = t * t * (3.0 - 2.0 * t);
        let dx = (ux * ball_dist * s - ax).round() as i32;
        let dy = (uy * ball_dist * s - ay).round() as i32;
        ax += f64::from(dx);
        ay += f64::from(dy);
        samples.push(RawSample {
            dt_us: if i == 1 { 0 } else { 2_000 },
            dx,
            dy,
        });
    }
    for _ in 0..16 {
        samples.push(RawSample {
            dt_us: 2_000,
            dx: 0,
            dy: 0,
        });
    }
    let rem_dist = radius - ball_dist;
    for i in 1..=30_u32 {
        let t = f64::from(i) / 30.0;
        let s = t * t * (3.0 - 2.0 * t);
        let dx = (ux * (ball_dist + rem_dist * s) - ax).round() as i32;
        let dy = (uy * (ball_dist + rem_dist * s) - ay).round() as i32;
        ax += f64::from(dx);
        ay += f64::from(dy);
        samples.push(RawSample {
            dt_us: 2_000,
            dx,
            dy,
        });
    }

    FlickTrial {
        target_x: ux * radius,
        target_y: uy * radius,
        samples,
        ab_condition,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_demo_and_analyze_roundtrip() {
        let tmp = std::env::temp_dir().join(format!("polarhid-cli-demo-{}", std::process::id()));
        fs::create_dir_all(&tmp).expect("create temp dir");
        let rec_path = tmp.join("demo.json");
        let prof_path = tmp.join("profile.toml");

        let rec = build_demo_recording();
        rec.save_atomic(&rec_path).expect("save demo");

        let cli = Cli::parse_from([
            "polarhid-cal",
            "--analyze",
            rec_path.to_str().unwrap(),
            "--profile-out",
            prof_path.to_str().unwrap(),
            "--report-dir",
            tmp.to_str().unwrap(),
        ]);

        let exit = run_headless_analyze(&rec_path, &cli, &prof_path);
        assert!(exit.is_ok());
        assert!(prof_path.exists());
        assert!(tmp.join("polarhid-report.svg").exists());
        assert!(tmp.join("polarhid-report.html").exists());
        let _ = fs::remove_dir_all(&tmp);
    }
}
