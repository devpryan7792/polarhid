//! Pure mathematical transform, kinematic calibration, and report engine for `polarhid`.

#![forbid(unsafe_code)]

pub mod ab_stats;
pub mod calibration;
pub mod error;
pub mod profile;
pub mod recommend;
pub mod recording;
pub mod report;
pub mod transform;

pub use ab_stats::{evaluate_ab_trials, AbGroupStats, AbSummary, AbVerdict};
pub use calibration::{
    analyze_recording, estimate_wrist_tilt, fit_polar_gain, segment_ballistic_flick,
    AnalysisReport, FlickConfig, FlickMetrics, FlickRejectReason, PolarFitConfig, SweepTrajectory,
    TiltEstimate, TiltEstimatorConfig,
};
pub use error::PolarError;
pub use profile::{
    DaemonConfig, Harmonic, PolarGainConfig, Profile, ProfileMeta, RotationConfig, MAX_HARMONICS,
    PROFILE_VERSION,
};
pub use recommend::NativeRecommendations;
pub use recording::{AbCondition, FlickTrial, RawSample, SweepTrial, TrialRecording};
pub use report::{render_html_report, render_svg_report};
pub use transform::{PolarFilter, PolarTransform, RemainderAccumulator};

/// Crate version string.
#[must_use]
pub const fn crate_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::f64::consts::PI;

    #[test]
    fn default_profile_is_identity() {
        let profile = Profile::default();
        profile.validate().expect("default profile must validate");
        let mut filter = PolarFilter::from_profile(&profile);

        assert_eq!(filter.apply(10, -7, Some(1_000)), (10, -7));
        assert_eq!(filter.apply(0, 0, Some(2_000)), (0, 0));
        assert_eq!(filter.accumulator().remainders(), (0.0, 0.0));
    }

    #[test]
    fn rotation_ninety_degrees_maps_axes_cleanly() {
        let mut profile = Profile::default();
        profile.rotation.angle_deg = 45.0;
        let xform = PolarTransform::from_profile(&profile);

        let (vx, vy) = xform.transform_vec(10.0, 0.0);
        let expected = 10.0 * std::f64::consts::FRAC_1_SQRT_2;
        assert!((vx - expected).abs() < 1e-12);
        assert!((vy - expected).abs() < 1e-12);
    }

    #[test]
    fn sub_count_remainder_accumulates_small_gains() {
        let mut profile = Profile::default();
        profile.polar_gain.a0 = 1.08;
        let mut filter = PolarFilter::from_profile(&profile);

        let mut total_x = 0_i32;
        for i in 0..25_u64 {
            let (ox, oy) = filter.apply(1, 0, Some(i * 1_000_000));
            assert_eq!(oy, 0);
            total_x += ox;
        }
        assert_eq!(total_x, 27);
        assert!(filter.accumulator().remainders().0.abs() < 1e-12);
    }

    #[test]
    fn idle_reset_clears_stale_remainder() {
        let mut profile = Profile::default();
        profile.polar_gain.a0 = 1.4;
        profile.daemon.idle_reset_ms = 100;
        let mut filter = PolarFilter::from_profile(&profile);

        assert_eq!(filter.apply(1, 0, Some(10_000_000)), (1, 0));
        assert!((filter.accumulator().remainders().0 - 0.4).abs() < 1e-12);

        assert_eq!(filter.apply(1, 0, Some(160_000_000)), (1, 0));
        assert!((filter.accumulator().remainders().0 - 0.4).abs() < 1e-12);
    }

    #[test]
    fn profile_validation_rejects_bad_inputs() {
        let bad_version = Profile {
            version: 99,
            ..Profile::default()
        };
        assert!(matches!(
            bad_version.validate(),
            Err(PolarError::UnsupportedVersion(99))
        ));

        let bad_angle = Profile {
            rotation: RotationConfig {
                enabled: true,
                angle_deg: 60.0,
            },
            ..Profile::default()
        };
        assert!(bad_angle.validate().is_err());

        let bad_dup_harmonic = Profile {
            polar_gain: PolarGainConfig {
                harmonics: vec![
                    Harmonic {
                        k: 2,
                        a: 0.05,
                        b: 0.0,
                    },
                    Harmonic {
                        k: 2,
                        a: 0.01,
                        b: 0.0,
                    },
                ],
                ..PolarGainConfig::default()
            },
            ..Profile::default()
        };
        assert!(bad_dup_harmonic.validate().is_err());

        let bad_nan = Profile {
            polar_gain: PolarGainConfig {
                a0: f64::NAN,
                ..PolarGainConfig::default()
            },
            ..Profile::default()
        };
        assert!(bad_nan.validate().is_err());
    }

    #[test]
    fn toml_roundtrip_and_atomic_save_load() {
        let profile = Profile {
            meta: ProfileMeta {
                name: "viper-v3".to_owned(),
                device_match: "1532:00c1".to_owned(),
                preserve_mean_sensitivity: true,
            },
            rotation: RotationConfig {
                enabled: true,
                angle_deg: -3.75,
            },
            polar_gain: PolarGainConfig {
                enabled: true,
                min_gain: 0.6,
                max_gain: 1.6,
                a0: 1.0,
                harmonics: vec![
                    Harmonic {
                        k: 1,
                        a: 0.02,
                        b: -0.01,
                    },
                    Harmonic {
                        k: 2,
                        a: 0.05,
                        b: 0.03,
                    },
                ],
            },
            daemon: DaemonConfig { idle_reset_ms: 200 },
            ..Profile::default()
        };

        let toml_text = profile.to_toml_string().expect("serialize");
        let parsed = Profile::from_toml_str(&toml_text).expect("parse");
        assert_eq!(parsed, profile);
        assert!(parsed.matches_device("Razer Viper V3", Some("1532:00C1")));
        assert!(!parsed.matches_device("Razer Viper", None));
        assert!(!parsed.matches_device("Logitech G Pro", Some("046D:C094")));

        let mut name_matched = profile.clone();
        name_matched.meta.device_match = "razer viper".to_owned();
        assert!(name_matched.matches_device("Razer Viper V3 Pro", None));

        let tmp_dir = std::env::temp_dir().join(format!("polarhid-test-{}", std::process::id()));
        let path = tmp_dir.join("profile.toml");
        profile.save_atomic(&path).expect("atomic save");
        let loaded = Profile::load(&path).expect("load");
        assert_eq!(loaded, profile);
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn gain_clamps_to_safety_bounds() {
        let profile = Profile {
            polar_gain: PolarGainConfig {
                enabled: true,
                min_gain: 0.7,
                max_gain: 1.3,
                a0: 1.0,
                harmonics: vec![Harmonic {
                    k: 1,
                    a: 2.0,
                    b: 0.0,
                }],
            },
            ..Profile::default()
        };
        let xform = PolarTransform::from_profile(&profile);
        assert!((xform.gain_at(0.0) - 1.3).abs() < 1e-12);
        assert!((xform.gain_at(PI) - 0.7).abs() < 1e-12);
    }

    fn synth_sweep(span_x: f64, tilt_deg: f64, steps: usize) -> SweepTrial {
        let rad = tilt_deg.to_radians();
        let span_y = span_x * rad.tan();
        let mut samples = Vec::with_capacity(steps);
        let mut acc_x = 0.0;
        let mut acc_y = 0.0;
        for i in 1..=steps {
            let frac = i as f64 / steps as f64;
            // Smooth S-curve progress
            let s = frac * frac * (3.0 - 2.0 * frac);
            let tx = span_x * s;
            let ty = span_y * s;
            let dx = (tx - acc_x).round() as i32;
            let dy = (ty - acc_y).round() as i32;
            acc_x += f64::from(dx);
            acc_y += f64::from(dy);
            samples.push(RawSample {
                dt_us: if i == 1 { 0 } else { 4_000 },
                dx,
                dy,
            });
        }
        SweepTrial { samples }
    }

    fn synth_flick_with_correction(
        angle_rad: f64,
        radius: f64,
        ballistic_ratio: f64,
        final_ratio: f64,
        ab_condition: Option<AbCondition>,
    ) -> FlickTrial {
        let ux = angle_rad.cos();
        let uy = angle_rad.sin();
        let mut samples = Vec::new();
        let mut acc_x = 0.0;
        let mut acc_y = 0.0;

        // Phase 1: fast ballistic throw over 100 ms (50 steps @ 2 ms)
        let ball_dist = radius * ballistic_ratio;
        for i in 1..=50_u32 {
            let t = f64::from(i) / 50.0;
            let s = t * t * (3.0 - 2.0 * t);
            let tx = ux * ball_dist * s;
            let ty = uy * ball_dist * s;
            let dx = (tx - acc_x).round() as i32;
            let dy = (ty - acc_y).round() as i32;
            acc_x += f64::from(dx);
            acc_y += f64::from(dy);
            samples.push(RawSample {
                dt_us: if i == 1 { 0 } else { 2_000 },
                dx,
                dy,
            });
        }

        // Phase 2: 36 ms pause between ballistic throw and micro-correction
        for _ in 0..18 {
            samples.push(RawSample {
                dt_us: 2_000,
                dx: 0,
                dy: 0,
            });
        }

        // Phase 3: slower corrective adjustment over 60 ms to final_ratio * radius
        let final_dist = radius * final_ratio;
        let rem_dist = final_dist - ball_dist;
        for i in 1..=30_u32 {
            let t = f64::from(i) / 30.0;
            let s = t * t * (3.0 - 2.0 * t);
            let tx = ux * (ball_dist + rem_dist * s);
            let ty = uy * (ball_dist + rem_dist * s);
            let dx = (tx - acc_x).round() as i32;
            let dy = (ty - acc_y).round() as i32;
            acc_x += f64::from(dx);
            acc_y += f64::from(dy);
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

    #[test]
    fn wrist_tilt_estimator_recovers_angle_and_rejects_bad_sweeps() {
        let mut sweeps = Vec::new();
        for i in 0..12 {
            let dir = if i % 2 == 0 { 400.0 } else { -400.0 };
            let jitter = if i % 3 == 0 { 0.25 } else { -0.15 };
            sweeps.push(synth_sweep(dir, 4.5 + jitter, 60));
        }
        // Add 1 too-short sweep and 1 vertical accident
        sweeps.push(synth_sweep(40.0, 2.0, 20));
        sweeps.push(SweepTrial {
            samples: vec![
                RawSample {
                    dt_us: 0,
                    dx: 10,
                    dy: 200,
                },
                RawSample {
                    dt_us: 4_000,
                    dx: 10,
                    dy: 200,
                },
            ],
        });

        let est = estimate_wrist_tilt(&sweeps, &TiltEstimatorConfig::default())
            .expect("should estimate tilt");
        assert_eq!(est.valid_sweeps, 12);
        assert_eq!(est.rejected_sweeps, 2);
        assert!(
            (est.correction_deg + 4.5).abs() < 0.4,
            "got {}",
            est.correction_deg
        );
        assert!(est.iqr_deg < 0.8);
    }

    #[test]
    fn ballistic_segmentation_isolates_initial_throw_from_micro_correction() {
        let trial = synth_flick_with_correction(0.4, 300.0, 0.84, 1.00, None);
        let m = segment_ballistic_flick(&trial, 0.0, &FlickConfig::default())
            .expect("should segment ballistic throw");
        assert!(
            (m.ballistic_ratio - 0.84).abs() < 0.04,
            "expected ~0.84 before correction, got {}",
            m.ballistic_ratio
        );
        assert!(m.ballistic_ms < 140.0);
        assert!(m.total_ms > 180.0);
        assert!(!m.overshot);

        // Slow drag should be rejected as TooSlow
        let slow_trial = FlickTrial {
            target_x: 200.0,
            target_y: 0.0,
            samples: (0..100)
                .map(|i| RawSample {
                    dt_us: if i == 0 { 0 } else { 20_000 },
                    dx: 2,
                    dy: 0,
                })
                .collect(),
            ab_condition: None,
        };
        assert_eq!(
            segment_ballistic_flick(&slow_trial, 0.0, &FlickConfig::default()),
            Err(FlickRejectReason::TooSlow)
        );
    }

    #[test]
    fn end_to_end_analysis_fits_anisotropy_evaluates_ab_and_renders_reports() {
        let mut rec = TrialRecording {
            mouse_name: Some("Logitech & <Test>".to_owned()),
            vid_pid: Some("046d:c094".to_owned()),
            polling_rate_hz: Some(1_000),
            ..TrialRecording::default()
        };

        for i in 0..8 {
            let dir = if i % 2 == 0 { 380.0 } else { -380.0 };
            rec.sweeps.push(synth_sweep(dir, 3.8, 50));
        }

        // 16 angles with cos(2*theta) anisotropy: undershoot horizontally (~0.88), overshoot vertically (~1.12)
        for idx in 0..16_u32 {
            let theta = -PI + f64::from(idx) * (2.0 * PI / 16.0);
            let raw_rho = 1.0 - 0.12 * (2.0 * theta).cos();
            // Rotate sample frame opposite to -3.8 deg so calibrated rotation aligns it
            let rot = 3.8_f64.to_radians();
            let raw_theta = theta + rot;
            rec.flicks.push(synth_flick_with_correction(
                raw_theta, 280.0, raw_rho, 1.0, None,
            ));
        }

        // Add 1 wild outlier misclick to verify IRLS robustness
        rec.flicks
            .push(synth_flick_with_correction(0.0, 280.0, 0.35, 1.0, None));

        // Add 8 raw + 8 calibrated blind A/B trials where calibrated reduces error
        for idx in 0..8_u32 {
            let theta = f64::from(idx) * (PI / 4.0);
            rec.ab_flicks.push(synth_flick_with_correction(
                theta,
                260.0,
                0.86,
                1.0,
                Some(AbCondition::Raw),
            ));
            rec.ab_flicks.push(synth_flick_with_correction(
                theta,
                260.0,
                0.98,
                1.0,
                Some(AbCondition::Calibrated),
            ));
        }

        let json_str = rec.to_json_string().expect("json serialize");
        let parsed_rec = TrialRecording::from_json_str(&json_str).expect("json parse");

        let (report, profile) = analyze_recording(
            &parsed_rec,
            &TiltEstimatorConfig::default(),
            &FlickConfig::default(),
            &PolarFitConfig::default(),
        )
        .expect("analysis should succeed");

        let xform = PolarTransform::from_profile(&profile);
        // Horizontal gain (0 rad) must exceed vertical gain (pi/2 rad)
        assert!(xform.gain_at(0.0) > xform.gain_at(PI / 2.0) + 0.12);
        assert!(report.anisotropy_index > 1.10);

        let ab = report.ab_summary.as_ref().expect("ab summary present");
        assert_eq!(ab.verdict, AbVerdict::Improved);
        assert!(ab.error_reduction > 0.08);

        let svg = render_svg_report(&report, &profile);
        assert!(svg.starts_with("<svg "));
        assert!(svg.contains("</svg>"));
        assert!(svg.contains("Logitech &amp; &lt;Test&gt;"));
        assert!(svg.contains("IMPROVED"));

        let html = render_html_report(&report, &profile);
        assert!(html.contains("<!DOCTYPE html>"));
        assert!(html.contains("Zero-Daemon Configs"));
        assert!(html.contains("hyprland.conf"));
        assert!(html.contains("profile.toml"));

        let rec_out = NativeRecommendations::from_profile(&report, &profile);
        assert_eq!(rec_out.rotation_cw_int, 356);
        assert!(rec_out.vert_to_horiz_ratio < 0.90);
    }

    proptest! {
        #[test]
        fn remainder_bound_and_exact_conservation(
            angle_deg in -20.0_f64..20.0_f64,
            a0 in 0.75_f64..1.35_f64,
            a1 in -0.15_f64..0.15_f64,
            b1 in -0.15_f64..0.15_f64,
            a2 in -0.15_f64..0.15_f64,
            b2 in -0.15_f64..0.15_f64,
            packets in prop::collection::vec((-40_i32..=40_i32, -40_i32..=40_i32), 1..500),
        ) {
            let profile = Profile {
                rotation: RotationConfig { enabled: true, angle_deg },
                polar_gain: PolarGainConfig {
                    enabled: true,
                    min_gain: 0.5,
                    max_gain: 2.0,
                    a0,
                    harmonics: vec![
                        Harmonic { k: 1, a: a1, b: b1 },
                        Harmonic { k: 2, a: a2, b: b2 },
                    ],
                },
                daemon: DaemonConfig { idle_reset_ms: 0 },
                ..Profile::default()
            };

            let xform = PolarTransform::from_profile(&profile);
            let mut filter = PolarFilter::from_profile(&profile);

            let mut sum_cont_x = 0.0_f64;
            let mut sum_cont_y = 0.0_f64;
            let mut sum_out_x = 0_i64;
            let mut sum_out_y = 0_i64;

            for (dx, dy) in packets {
                let (vx, vy) = xform.transform_vec(f64::from(dx), f64::from(dy));
                sum_cont_x += vx;
                sum_cont_y += vy;

                let (ox, oy) = filter.apply(dx, dy, None);
                sum_out_x += i64::from(ox);
                sum_out_y += i64::from(oy);

                let (rx, ry) = filter.accumulator().remainders();
                prop_assert!(rx.abs() <= 0.5 + 1e-12);
                prop_assert!(ry.abs() <= 0.5 + 1e-12);
            }

            let (rx, ry) = filter.accumulator().remainders();
            prop_assert!(((sum_out_x as f64 + rx) - sum_cont_x).abs() < 1e-8);
            prop_assert!(((sum_out_y as f64 + ry) - sum_cont_y).abs() < 1e-8);
        }

        #[test]
        fn polar_gain_is_continuous_across_branch_cut(
            a0 in 0.8_f64..1.2_f64,
            a1 in -0.2_f64..0.2_f64,
            b1 in -0.2_f64..0.2_f64,
            a2 in -0.2_f64..0.2_f64,
            b2 in -0.2_f64..0.2_f64,
            a3 in -0.2_f64..0.2_f64,
            b3 in -0.2_f64..0.2_f64,
        ) {
            let profile = Profile {
                polar_gain: PolarGainConfig {
                    enabled: true,
                    min_gain: 0.5,
                    max_gain: 2.0,
                    a0,
                    harmonics: vec![
                        Harmonic { k: 1, a: a1, b: b1 },
                        Harmonic { k: 2, a: a2, b: b2 },
                        Harmonic { k: 3, a: a3, b: b3 },
                    ],
                },
                ..Profile::default()
            };
            let xform = PolarTransform::from_profile(&profile);
            let eps = 1e-6;
            let g_pos = xform.gain_at(PI - eps);
            let g_neg = xform.gain_at(-PI + eps);
            prop_assert!((g_pos - g_neg).abs() < 1e-4);
        }

        #[test]
        fn pure_rotation_preserves_vector_norm(
            angle_deg in -45.0_f64..45.0_f64,
            dx in -500_i32..=500_i32,
            dy in -500_i32..=500_i32,
        ) {
            let profile = Profile {
                rotation: RotationConfig { enabled: true, angle_deg },
                polar_gain: PolarGainConfig { enabled: false, ..PolarGainConfig::default() },
                ..Profile::default()
            };
            let xform = PolarTransform::from_profile(&profile);
            let (rx, ry) = xform.transform_vec(f64::from(dx), f64::from(dy));
            let in_norm = f64::from(dx).hypot(f64::from(dy));
            let out_norm = rx.hypot(ry);
            prop_assert!((in_norm - out_norm).abs() < 1e-9);
        }
    }
}
