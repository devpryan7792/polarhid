//! `tiny-skia` 2D canvas renderer for every `polarhid-cal` stage.

use crate::font::{draw_text, draw_text_centered};
use crate::session::{CalSession, FlickPhase, Stage};
use polarhid_core::{AbVerdict, NativeRecommendations, PolarTransform};
use tiny_skia::{Color, FillRule, LineCap, Paint, PathBuilder, Pixmap, Rect, Stroke, Transform};

#[inline]
fn bg() -> Color {
    Color::from_rgba8(13, 17, 23, 255)
}
#[inline]
fn card() -> Color {
    Color::from_rgba8(22, 27, 34, 255)
}
#[inline]
fn border() -> Color {
    Color::from_rgba8(48, 54, 61, 255)
}
#[inline]
fn text_col() -> Color {
    Color::from_rgba8(240, 246, 252, 255)
}
#[inline]
fn muted() -> Color {
    Color::from_rgba8(139, 148, 158, 255)
}
#[inline]
fn cyan() -> Color {
    Color::from_rgba8(56, 189, 248, 255)
}
#[inline]
fn amber() -> Color {
    Color::from_rgba8(245, 158, 11, 255)
}
#[inline]
fn green() -> Color {
    Color::from_rgba8(63, 185, 80, 255)
}
#[inline]
fn red() -> Color {
    Color::from_rgba8(248, 81, 73, 255)
}

/// Renders the entire `CalSession` frame into `pixmap` and copies ARGB pixels into `argb_out`.
pub fn render_frame(session: &CalSession, pixmap: &mut Pixmap, argb_out: &mut [u32]) {
    pixmap.fill(bg());

    let w = pixmap.width() as f32;
    let h = pixmap.height() as f32;

    draw_header(pixmap, session, w);

    match session.stage {
        Stage::Welcome => draw_welcome(pixmap, w, h),
        Stage::WristTiltSweep => draw_sweep_stage(pixmap, session, w, h),
        Stage::PolarFlicks | Stage::BlindAb => draw_flick_stage(pixmap, session, w, h),
        Stage::CurveInspector => draw_inspector_stage(pixmap, session, w, h),
        Stage::Results => draw_results_stage(pixmap, session, w, h),
    }

    draw_footer(pixmap, session, w, h);

    // Convert RGBA8 premultiplied tiny-skia bytes -> softbuffer 0x00RRGGBB u32s.
    let data = pixmap.data();
    for (dst, px) in argb_out.iter_mut().zip(data.chunks_exact(4)) {
        *dst = (u32::from(px[0]) << 16) | (u32::from(px[1]) << 8) | u32::from(px[2]);
    }
}

fn draw_header(pixmap: &mut Pixmap, session: &CalSession, w: f32) {
    fill_rect(pixmap, 0.0, 0.0, w, 54.0, card());
    stroke_line(pixmap, 0.0, 54.0, w, 54.0, 1.0, border());

    draw_text(pixmap, "POLARHID CALIBRATOR", 24.0, 20.0, 2.0, text_col());

    let stage_label = match session.stage {
        Stage::Welcome => "0. READY",
        Stage::WristTiltSweep => "1. WRIST-TILT SWEEP",
        Stage::PolarFlicks => "2. POLAR FLICKS",
        Stage::CurveInspector => "3. CURVE INSPECTOR",
        Stage::BlindAb => "4. BLIND A/B TEST",
        Stage::Results => "5. RESULTS & EXPORT",
    };
    let (done, total) = session.stage_progress();
    let badge = if total > 0 {
        format!("{stage_label} [{done}/{total}]")
    } else {
        stage_label.to_owned()
    };
    draw_text(pixmap, &badge, (w - 360.0).max(300.0), 20.0, 2.0, cyan());
}

fn draw_footer(pixmap: &mut Pixmap, session: &CalSession, w: f32, h: f32) {
    fill_rect(pixmap, 0.0, h - 44.0, w, 44.0, card());
    stroke_line(pixmap, 0.0, h - 44.0, w, h - 44.0, 1.0, border());
    let esc_x = (w - 132.0).max(20.0);
    let max_chars = ((esc_x - 40.0).max(0.0) / 12.0).floor() as usize;
    let banner: String = session.status_banner.chars().take(max_chars).collect();
    draw_text(pixmap, &banner, 24.0, h - 28.0, 2.0, muted());
    draw_text(pixmap, "ESC: QUIT", esc_x, h - 28.0, 2.0, muted());
}

fn draw_welcome(pixmap: &mut Pixmap, w: f32, h: f32) {
    let cx = w * 0.5;
    let cy = h * 0.5;
    fill_rect(pixmap, cx - 350.0, cy - 170.0, 700.0, 320.0, card());
    stroke_rect(pixmap, cx - 350.0, cy - 170.0, 700.0, 320.0, 1.5, border());

    draw_text_centered(
        pixmap,
        "MOUSE KINEMATICS & DIRECTIONAL CALIBRATION",
        cx,
        cy - 135.0,
        2.0,
        text_col(),
    );
    draw_text_centered(
        pixmap,
        "1. Horizontal Wrist-Tilt Sweeps (fixes swipe angle)",
        cx,
        cy - 75.0,
        2.0,
        cyan(),
    );
    draw_text_centered(
        pixmap,
        "2. Center-Outward Ballistic Flicks (fits polar curve)",
        cx,
        cy - 40.0,
        2.0,
        cyan(),
    );
    draw_text_centered(
        pixmap,
        "3. Controlled Blind A/B Proof (RAW vs CALIBRATED)",
        cx,
        cy - 5.0,
        2.0,
        green(),
    );

    fill_rect(pixmap, cx - 150.0, cy + 50.0, 300.0, 48.0, cyan());
    draw_text_centered(pixmap, "SPACE / CLICK TO START", cx, cy + 67.0, 2.0, bg());
    draw_text_centered(
        pixmap,
        "Press S to skip straight to Polar Flicks",
        cx,
        cy + 118.0,
        2.0,
        muted(),
    );
}

fn draw_sweep_stage(pixmap: &mut Pixmap, session: &CalSession, w: f32, h: f32) {
    let cx = w * 0.5;
    let cy = h * 0.5;

    stroke_line(pixmap, cx - 380.0, cy, cx + 380.0, cy, 1.5, border());
    draw_circle_outline(pixmap, cx - 340.0, cy, 10.0, 2.0, muted());
    draw_circle_outline(pixmap, cx + 340.0, cy, 10.0, 2.0, muted());

    draw_text_centered(
        pixmap,
        "SWIPE NATURALLY LEFT <-> RIGHT WITHOUT STEERING VERTICALLY, THEN CLICK",
        cx,
        92.0,
        2.0,
        text_col(),
    );
    draw_text_centered(pixmap, "Press S to skip sweeps", cx, 124.0, 2.0, muted());

    if let Some(est) = &session.tilt_estimate {
        let info = format!(
            "ESTIMATED TILT: {:+.2} DEG  (IQR {:.2} DEG)",
            est.correction_deg, est.iqr_deg
        );
        draw_text_centered(pixmap, &info, cx, h - 90.0, 2.0, green());
    }

    draw_trail(pixmap, &session.trail, cx, cy, amber());
    draw_reticle(
        pixmap,
        cx + session.reticle.0 as f32,
        cy + session.reticle.1 as f32,
        cyan(),
    );
}

fn draw_flick_stage(pixmap: &mut Pixmap, session: &CalSession, w: f32, h: f32) {
    let cx = w * 0.5;
    let cy = h * 0.5;

    let heading = if session.stage == Stage::BlindAb {
        "BLIND A/B VERIFICATION (RAW vs CALIBRATED HIDDEN)"
    } else {
        "FLICK BRISKLY FROM CENTER TO TARGET IN ONE MOTION"
    };
    draw_text_centered(pixmap, heading, cx, 84.0, 2.0, text_col());
    draw_text_centered(pixmap, "Press S to advance early", cx, 114.0, 2.0, muted());

    match session.flick_phase {
        FlickPhase::WaitingForCenter => {
            draw_circle_fill(pixmap, cx, cy, 14.0, cyan());
            draw_circle_outline(pixmap, cx, cy, 24.0, 2.0, cyan());
            draw_text_centered(pixmap, "CLICK CENTER", cx, cy + 36.0, 2.0, cyan());
        }
        FlickPhase::TargetActive { tx, ty } => {
            draw_circle_outline(pixmap, cx, cy, 6.0, 1.5, border());
            let target_x = cx + tx as f32;
            let target_y = cy + ty as f32;
            draw_circle_fill(pixmap, target_x, target_y, 16.0, amber());
            draw_circle_outline(pixmap, target_x, target_y, 24.0, 2.0, amber());
        }
    }

    draw_trail(
        pixmap,
        &session.trail,
        cx,
        cy,
        Color::from_rgba8(56, 189, 248, 120),
    );
    draw_reticle(
        pixmap,
        cx + session.reticle.0 as f32,
        cy + session.reticle.1 as f32,
        text_col(),
    );
}

fn draw_inspector_stage(pixmap: &mut Pixmap, session: &CalSession, w: f32, h: f32) {
    let margin = 28.0_f32;
    let gap = 24.0_f32;
    let top = 74.0_f32;
    let card_h = (h - top - 64.0).clamp(380.0, 480.0);

    let avail_w = (w - 2.0 * margin - gap).max(600.0);
    let side_w = (avail_w * 0.44).clamp(360.0, 430.0);
    let radar_w = (avail_w - side_w).max(340.0);
    let radar_x = margin;
    let side_x = radar_x + radar_w + gap;

    let cx = radar_x + radar_w * 0.5;
    let cy = top + card_h * 0.52;
    let r_scale = (radar_w.min(card_h) * 0.30).clamp(95.0, 145.0);

    fill_rect(pixmap, radar_x, top, radar_w, card_h, card());
    stroke_rect(pixmap, radar_x, top, radar_w, card_h, 1.2, border());
    draw_text_centered(
        pixmap,
        "POLAR GAIN RADAR g(theta)",
        cx,
        top + 18.0,
        2.0,
        text_col(),
    );

    for deg in (0..180).step_by(45) {
        let rad = f32::from(deg as u16).to_radians();
        let dx = (1.35 * r_scale) * rad.cos();
        let dy = (1.35 * r_scale) * rad.sin();
        stroke_line(pixmap, cx - dx, cy - dy, cx + dx, cy + dy, 1.0, border());
    }

    draw_circle_outline(pixmap, cx, cy, 0.75 * r_scale, 1.0, border());
    draw_circle_outline(pixmap, cx, cy, 1.00 * r_scale, 1.6, muted());
    draw_circle_outline(pixmap, cx, cy, 1.25 * r_scale, 1.0, border());
    draw_text(pixmap, "1.0x", cx + 6.0, cy - r_scale - 16.0, 2.0, muted());

    let Some((report, profile)) = &session.analysis else {
        draw_text_centered(pixmap, "Insufficient flick data.", cx, cy, 2.0, red());
        return;
    };

    let xform = PolarTransform::from_profile(profile);
    let mut pb = PathBuilder::new();
    for deg in 0..=360 {
        let theta = f64::from(deg).to_radians();
        let g = xform.gain_at(theta).clamp(0.4, 1.55) as f32;
        let px = cx + g * r_scale * (theta.cos() as f32);
        let py = cy + g * r_scale * (theta.sin() as f32);
        if deg == 0 {
            pb.move_to(px, py);
        } else {
            pb.line_to(px, py);
        }
    }
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(cyan());
        paint.anti_alias = true;
        let stroke = Stroke {
            width: 2.6,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }

    for m in &report.flicks {
        let r = (m.implied_gain.clamp(0.4, 1.55) as f32) * r_scale;
        let px = cx + r * (m.target_angle_rad.cos() as f32);
        let py = cy + r * (m.target_angle_rad.sin() as f32);
        draw_circle_fill(pixmap, px, py, 4.0, amber());
    }

    draw_circle_fill(pixmap, radar_x + 24.0, top + card_h - 22.0, 4.0, amber());
    draw_text(
        pixmap,
        "1/rho",
        radar_x + 36.0,
        top + card_h - 29.0,
        2.0,
        muted(),
    );
    stroke_line(
        pixmap,
        radar_x + 120.0,
        top + card_h - 22.0,
        radar_x + 144.0,
        top + card_h - 22.0,
        2.5,
        cyan(),
    );
    draw_text(
        pixmap,
        "g(theta)",
        radar_x + 154.0,
        top + card_h - 29.0,
        2.0,
        muted(),
    );

    draw_inspector_sidebar(pixmap, session, side_x, top, side_w, card_h);
}

fn draw_inspector_sidebar(
    pixmap: &mut Pixmap,
    session: &CalSession,
    rx: f32,
    ry: f32,
    rw: f32,
    rh: f32,
) {
    let Some((report, profile)) = &session.analysis else {
        return;
    };
    fill_rect(pixmap, rx, ry, rw, rh, card());
    stroke_rect(pixmap, rx, ry, rw, rh, 1.2, border());

    let lx = rx + 22.0;
    draw_text(pixmap, "CANDIDATE PROFILE", lx, ry + 20.0, 2.0, text_col());
    draw_text(
        pixmap,
        &format!("Wrist Tilt: {:+.2} deg", profile.rotation.angle_deg),
        lx,
        ry + 62.0,
        2.0,
        cyan(),
    );
    draw_text(
        pixmap,
        &format!(
            "Mode: {}",
            if session.config.rotation_only {
                "ROTATION ONLY"
            } else {
                "ROT + POLAR GAIN"
            }
        ),
        lx,
        ry + 94.0,
        2.0,
        text_col(),
    );
    draw_text(
        pixmap,
        &format!("Smoothing lambda: {:.2}", session.config.ridge_lambda),
        lx,
        ry + 126.0,
        2.0,
        text_col(),
    );
    draw_text(
        pixmap,
        &format!("Anisotropy: {:.3}x", report.anisotropy_index),
        lx,
        ry + 158.0,
        2.0,
        amber(),
    );
    draw_text(
        pixmap,
        &format!(
            "Mean |1-rho|: {:.1}%",
            report.mean_abs_ballistic_error * 100.0
        ),
        lx,
        ry + 190.0,
        2.0,
        muted(),
    );

    if report.anisotropy_index > 1.45 {
        draw_text(pixmap, "High spread: press UP", lx, ry + 224.0, 2.0, red());
    }

    draw_text(
        pixmap,
        "[UP/DN] Adjust Smoothing",
        lx,
        ry + 264.0,
        2.0,
        muted(),
    );
    draw_text(
        pixmap,
        "[R] Rotation-Only Toggle",
        lx,
        ry + 294.0,
        2.0,
        muted(),
    );
    draw_text(
        pixmap,
        "[A / ENTER] Run Blind A/B",
        lx,
        ry + 330.0,
        2.0,
        green(),
    );
    draw_text(
        pixmap,
        "[E] Export Profile & SVG",
        lx,
        ry + 362.0,
        2.0,
        cyan(),
    );
}

fn draw_results_stage(pixmap: &mut Pixmap, session: &CalSession, w: f32, h: f32) {
    let cx = w * 0.5;
    let cy = h * 0.5;
    fill_rect(pixmap, cx - 370.0, cy - 190.0, 740.0, 360.0, card());
    stroke_rect(pixmap, cx - 370.0, cy - 190.0, 740.0, 360.0, 1.4, border());

    draw_text_centered(
        pixmap,
        "CALIBRATION & VERIFICATION SUMMARY",
        cx,
        cy - 160.0,
        2.0,
        text_col(),
    );

    let Some((report, profile)) = &session.analysis else {
        return;
    };

    draw_text(
        pixmap,
        &format!(
            "Rotation: {:+.2} deg  |  Anisotropy: {:.3}x  |  Flicks: {}",
            profile.rotation.angle_deg,
            report.anisotropy_index,
            report.flicks.len()
        ),
        cx - 340.0,
        cy - 105.0,
        2.0,
        cyan(),
    );

    draw_ab_summary_lines(pixmap, report.ab_summary.as_ref(), cx - 340.0, cy);

    let rec = NativeRecommendations::from_profile(report, profile);
    draw_text(
        pixmap,
        &format!(
            "No-daemon: Hyprland rot={} | Sway {:.2} | V/H {:.2}x",
            rec.rotation_cw_int, rec.rotation_cw_deg, rec.vert_to_horiz_ratio
        ),
        cx - 340.0,
        cy + 56.0,
        2.0,
        cyan(),
    );

    if let Some(exp) = &session.exported {
        draw_text(
            pixmap,
            &format!("Saved: {}", exp.profile.display()),
            cx - 340.0,
            cy + 90.0,
            2.0,
            green(),
        );
        draw_text(
            pixmap,
            &format!("Report: {}", exp.svg.display()),
            cx - 340.0,
            cy + 120.0,
            2.0,
            green(),
        );
    } else {
        fill_rect(pixmap, cx - 170.0, cy + 85.0, 340.0, 44.0, green());
        draw_text_centered(pixmap, "PRESS E TO EXPORT ALL", cx, cy + 100.0, 2.0, bg());
    }
}

fn draw_ab_summary_lines(
    pixmap: &mut Pixmap,
    ab_opt: Option<&polarhid_core::AbSummary>,
    lx: f32,
    cy: f32,
) {
    let Some(ab) = ab_opt else {
        draw_text(
            pixmap,
            "Blind A/B skipped (run Stage 4 for paired statistics).",
            lx,
            cy - 30.0,
            2.0,
            muted(),
        );
        return;
    };
    let (verdict_str, color) = match ab.verdict {
        AbVerdict::Improved => ("VERDICT: IMPROVED (95% CI > 0)", green()),
        AbVerdict::Neutral => ("VERDICT: NEUTRAL (WITHIN NOISE)", amber()),
        AbVerdict::NeedsRecalibration => ("VERDICT: NEEDS RECALIBRATION", red()),
        AbVerdict::InsufficientData => ("VERDICT: INSUFFICIENT A/B SAMPLES", muted()),
    };
    draw_text(pixmap, verdict_str, lx, cy - 50.0, 2.0, color);
    draw_text(
        pixmap,
        &format!(
            "Error: {:.1}% (raw) -> {:.1}% (cal) | Delta {:+.2}%",
            ab.raw.mean_abs_error * 100.0,
            ab.calibrated.mean_abs_error * 100.0,
            ab.error_reduction * 100.0
        ),
        lx,
        cy - 8.0,
        2.0,
        text_col(),
    );
    draw_text(
        pixmap,
        &format!(
            "Time: {:.0} ms -> {:.0} ms  |  Overshoot: {:.1}% -> {:.1}%",
            ab.raw.mean_total_ms,
            ab.calibrated.mean_total_ms,
            ab.raw.overshoot_rate * 100.0,
            ab.calibrated.overshoot_rate * 100.0
        ),
        lx,
        cy + 28.0,
        2.0,
        muted(),
    );
}

fn draw_reticle(pixmap: &mut Pixmap, x: f32, y: f32, color: Color) {
    stroke_line(pixmap, x - 9.0, y, x + 9.0, y, 2.0, color);
    stroke_line(pixmap, x, y - 9.0, x, y + 9.0, 2.0, color);
    draw_circle_fill(pixmap, x, y, 2.5, color);
}

fn draw_trail(pixmap: &mut Pixmap, pts: &[(f64, f64)], cx: f32, cy: f32, color: Color) {
    if pts.len() < 2 {
        return;
    }
    let mut pb = PathBuilder::new();
    for (idx, &(x, y)) in pts.iter().enumerate() {
        let px = cx + x as f32;
        let py = cy + y as f32;
        if idx == 0 {
            pb.move_to(px, py);
        } else {
            pb.line_to(px, py);
        }
    }
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        let stroke = Stroke {
            width: 2.0,
            line_cap: LineCap::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

fn fill_rect(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, color: Color) {
    if let Some(rect) = Rect::from_xywh(x, y, w, h) {
        let mut paint = Paint::default();
        paint.set_color(color);
        pixmap.fill_rect(rect, &paint, Transform::identity(), None);
    }
}

fn stroke_rect(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, width: f32, color: Color) {
    if let Some(rect) = Rect::from_xywh(x, y, w, h) {
        let path = PathBuilder::from_rect(rect);
        let mut paint = Paint::default();
        paint.set_color(color);
        let stroke = Stroke {
            width,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

fn stroke_line(pixmap: &mut Pixmap, x1: f32, y1: f32, x2: f32, y2: f32, width: f32, color: Color) {
    let mut pb = PathBuilder::new();
    pb.move_to(x1, y1);
    pb.line_to(x2, y2);
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        let stroke = Stroke {
            width,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

fn draw_circle_fill(pixmap: &mut Pixmap, cx: f32, cy: f32, r: f32, color: Color) {
    if let Some(path) = PathBuilder::from_circle(cx, cy, r) {
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
}

fn draw_circle_outline(pixmap: &mut Pixmap, cx: f32, cy: f32, r: f32, width: f32, color: Color) {
    if let Some(path) = PathBuilder::from_circle(cx, cy, r) {
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        let stroke = Stroke {
            width,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}
