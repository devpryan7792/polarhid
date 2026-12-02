//! Deterministic dark-mode SVG and standalone HTML kinematics report renderers.

use crate::ab_stats::AbVerdict;
use crate::calibration::AnalysisReport;
use crate::profile::Profile;
use crate::recommend::NativeRecommendations;
use crate::transform::PolarTransform;
use std::fmt::Write as _;

/// Renders a standalone dark-mode SVG report summarizing wrist tilt, polar gain, and A/B stats.
#[must_use]
pub fn render_svg_report(report: &AnalysisReport, profile: &Profile) -> String {
    let mut svg = String::with_capacity(16_384);
    let title = escape_xml(&profile.meta.name);

    write_svg_header(&mut svg, &title, report);
    write_radar_panel(&mut svg, report, profile);
    write_tilt_panel(&mut svg, report);
    write_summary_panel(&mut svg, report, profile);

    let _ = writeln!(svg, "</svg>");
    svg
}

fn write_svg_header(svg: &mut String, title: &str, report: &AnalysisReport) {
    let _ = writeln!(
        svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 980 540" width="980" height="540" role="img" aria-label="polarhid kinematics report">"#
    );
    let _ = writeln!(
        svg,
        r"  <defs>
    <style>
      .bg {{ fill: #0d1117; }}
      .card {{ fill: #161b22; stroke: #30363d; stroke-width: 1.2; rx: 12; }}
      .title {{ fill: #f0f6fc; font: 700 20px ui-sans-serif, system-ui, -apple-system, sans-serif; }}
      .subtitle {{ fill: #8b949e; font: 500 12.5px ui-sans-serif, system-ui, -apple-system, sans-serif; }}
      .label {{ fill: #8b949e; font: 500 12px ui-monospace, SFMono-Regular, Menlo, monospace; }}
      .val {{ fill: #f0f6fc; font: 700 15px ui-monospace, SFMono-Regular, Menlo, monospace; }}
      .accent {{ fill: #58a6ff; }}
      .good {{ fill: #3fb950; }}
      .warn {{ fill: #d29922; }}
      .ring {{ fill: none; stroke: #30363d; stroke-width: 1; stroke-dasharray: 3 4; }}
      .ring-unit {{ fill: none; stroke: #6e7681; stroke-width: 1.4; }}
      .axis {{ stroke: #21262d; stroke-width: 1; }}
      .curve {{ fill: rgba(56, 189, 248, 0.14); stroke: #38bdf8; stroke-width: 2.6; stroke-linejoin: round; }}
      .raw-dot {{ fill: #f59e0b; fill-opacity: 0.78; }}
      .sweep-raw {{ fill: none; stroke: #f85149; stroke-opacity: 0.42; stroke-width: 1.5; }}
      .sweep-cal {{ fill: none; stroke: #3fb950; stroke-opacity: 0.78; stroke-width: 1.8; }}
    </style>
  </defs>"
    );

    let _ = writeln!(svg, r#"  <rect class="bg" width="980" height="540" />"#);
    let _ = writeln!(
        svg,
        r#"  <text class="title" x="28" y="38">polarhid — Mouse Kinematics &amp; Directional Profile ({title})</text>"#
    );
    let _ = writeln!(
        svg,
        r#"  <text class="subtitle" x="28" y="58">Sub-compositor rotation R(phi) + smooth C^inf Fourier polar gain g(theta) | {} flicks, {} sweeps</text>"#,
        report.flicks.len(),
        report.tilt.as_ref().map_or(0, |t| t.valid_sweeps)
    );
}

fn write_radar_panel(svg: &mut String, report: &AnalysisReport, profile: &Profile) {
    let xform = PolarTransform::from_profile(profile);
    let _ = writeln!(
        svg,
        r#"  <rect class="card" x="24" y="76" width="460" height="440" rx="12" />"#
    );
    let _ = writeln!(
        svg,
        r#"  <text class="subtitle" x="44" y="102">POLAR GAIN RADAR g(theta) &amp; IMPLIED TARGET GAIN (1 / rho)</text>"#
    );

    let cx = 254.0_f64;
    let cy = 304.0_f64;
    let r_scale = 140.0_f64;

    for (g_ring, label) in [(0.75, "0.75x"), (1.00, "1.00x"), (1.25, "1.25x")] {
        let r = g_ring * r_scale;
        let cls = if (g_ring - 1.0).abs() < 1e-6 {
            "ring-unit"
        } else {
            "ring"
        };
        let _ = writeln!(
            svg,
            r#"  <circle class="{cls}" cx="{cx:.1}" cy="{cy:.1}" r="{r:.1}" />"#
        );
        let _ = writeln!(
            svg,
            r#"  <text class="label" x="{:.1}" y="{:.1}">{label}</text>"#,
            cx + 4.0,
            cy - r - 4.0
        );
    }

    for deg in (0..360).step_by(45) {
        let rad = f64::from(deg).to_radians();
        let x2 = cx + 185.0 * rad.cos();
        let y2 = cy + 185.0 * rad.sin();
        let _ = writeln!(
            svg,
            r#"  <line class="axis" x1="{cx:.1}" y1="{cy:.1}" x2="{x2:.1}" y2="{y2:.1}" />"#
        );
    }

    let mut curve_pts = String::new();
    for deg in 0..360 {
        let theta = f64::from(deg).to_radians();
        let g = xform.gain_at(theta).clamp(0.4, 1.5);
        let r = g * r_scale;
        let x = cx + r * theta.cos();
        let y = cy + r * theta.sin();
        let _ = write!(curve_pts, "{x:.1},{y:.1} ");
    }
    let _ = writeln!(
        svg,
        r#"  <polygon class="curve" points="{}" />"#,
        curve_pts.trim_end()
    );

    for m in &report.flicks {
        let r = m.implied_gain.clamp(0.4, 1.5) * r_scale;
        let x = cx + r * m.target_angle_rad.cos();
        let y = cy + r * m.target_angle_rad.sin();
        let _ = writeln!(
            svg,
            r#"  <circle class="raw-dot" cx="{x:.1}" cy="{y:.1}" r="3.4" />"#
        );
    }

    let _ = writeln!(
        svg,
        r##"  <circle cx="46" cy="496" r="4" fill="#f59e0b" />
  <text class="label" x="56" y="500">Observed 1/rho</text>
  <line x1="190" y1="496" x2="212" y2="496" stroke="#38bdf8" stroke-width="2.6" />
  <text class="label" x="220" y="500">Fitted g(theta)</text>"##
    );
}

fn write_tilt_panel(svg: &mut String, report: &AnalysisReport) {
    let _ = writeln!(
        svg,
        r#"  <rect class="card" x="504" y="76" width="452" height="214" rx="12" />"#
    );
    let _ = writeln!(
        svg,
        r#"  <text class="subtitle" x="524" y="102">WRIST-TILT SWEEP TRAJECTORIES (RAW RED vs ROTATED GREEN)</text>"#
    );
    let sx0 = 540.0_f64;
    let sy0 = 194.0_f64;
    let sw = 380.0_f64;
    let sh = 140.0_f64;
    let _ = writeln!(
        svg,
        r#"  <line class="axis" x1="{sx0:.1}" y1="{sy0:.1}" x2="{:.1}" y2="{sy0:.1}" />"#,
        sx0 + sw
    );

    if let Some(tilt) = &report.tilt {
        for traj in tilt.trajectories.iter().take(16) {
            let raw_d = polyline_points(&traj.raw_points, sx0, sy0, sw, sh);
            let cal_d = polyline_points(&traj.corrected_points, sx0, sy0, sw, sh);
            let _ = writeln!(svg, r#"  <polyline class="sweep-raw" points="{raw_d}" />"#);
            let _ = writeln!(svg, r#"  <polyline class="sweep-cal" points="{cal_d}" />"#);
        }
        let _ = writeln!(
            svg,
            r#"  <text class="label" x="524" y="274">Correction phi: {:+.2} deg   |   IQR: {:.2} deg   |   Valid: {}</text>"#,
            tilt.correction_deg, tilt.iqr_deg, tilt.valid_sweeps
        );
    } else {
        let _ = writeln!(
            svg,
            r#"  <text class="label" x="524" y="196">No wrist-tilt sweep trials recorded.</text>"#
        );
    }
}

fn write_summary_panel(svg: &mut String, report: &AnalysisReport, profile: &Profile) {
    let _ = writeln!(
        svg,
        r#"  <rect class="card" x="504" y="306" width="452" height="210" rx="12" />"#
    );
    let _ = writeln!(
        svg,
        r#"  <text class="subtitle" x="524" y="332">KINEMATICS &amp; BLIND A/B VERIFICATION SUMMARY</text>"#
    );

    let rot_str = if profile.rotation.enabled {
        format!("{:+.2} deg", profile.rotation.angle_deg)
    } else {
        "off".to_owned()
    };
    let _ = writeln!(
        svg,
        r#"  <text class="label" x="524" y="362">Wrist Rotation</text>
  <text class="val accent" x="524" y="382">{rot_str}</text>
  <text class="label" x="676" y="362">Anisotropy (max/min)</text>
  <text class="val" x="676" y="382">{:.3}x</text>
  <text class="label" x="832" y="362">Mean |1 - rho|</text>
  <text class="val" x="832" y="382">{:.1}%</text>"#,
        report.anisotropy_index,
        report.mean_abs_ballistic_error * 100.0
    );

    if let Some(ab) = &report.ab_summary {
        let (verdict_txt, v_cls) = match ab.verdict {
            AbVerdict::Improved => ("IMPROVED (95% CI > 0)", "good"),
            AbVerdict::Neutral => ("NEUTRAL (within noise)", "warn"),
            AbVerdict::NeedsRecalibration => ("RECALIBRATE (95% CI < 0)", "warn"),
            AbVerdict::InsufficientData => ("INSUFFICIENT A/B DATA", "label"),
        };
        let _ = writeln!(
            svg,
            r#"  <text class="label" x="524" y="424">Blind A/B Verdict ({} raw / {} cal)</text>
  <text class="val {v_cls}" x="524" y="445">{verdict_txt}</text>
  <text class="label" x="524" y="474">Error Delta: {:+.2}% pts (95% CI [{:+.2}%, {:+.2}%])</text>
  <text class="label" x="524" y="495">Time Delta: {:+.1} ms   |   Overshoot: {:.1}% -> {:.1}%</text>"#,
            ab.raw.count,
            ab.calibrated.count,
            ab.error_reduction * 100.0,
            ab.error_reduction_ci95.0 * 100.0,
            ab.error_reduction_ci95.1 * 100.0,
            ab.time_reduction_ms,
            ab.raw.overshoot_rate * 100.0,
            ab.calibrated.overshoot_rate * 100.0
        );
    } else {
        let _ = writeln!(
            svg,
            r#"  <text class="label" x="524" y="430">Overshoot Rate: {:.1}%   |   Rejected Flicks: {}</text>
  <text class="label" x="524" y="456">Run blind A/B verification in polarhid-cal to populate</text>
  <text class="label" x="524" y="474">paired accuracy &amp; time-to-target statistics.</text>"#,
            report.overshoot_rate * 100.0,
            report.rejected_flicks
        );
    }
}

/// Renders a self-contained HTML report embedding the SVG plot, angle breakdown, and TOML profile.
#[must_use]
pub fn render_html_report(report: &AnalysisReport, profile: &Profile) -> String {
    let svg = render_svg_report(report, profile);
    let toml_text = profile
        .to_toml_string()
        .unwrap_or_else(|e| format!("# validation error: {e}"));
    let title = escape_xml(&profile.meta.name);
    let escaped_toml = escape_xml(&toml_text);
    let rec = NativeRecommendations::from_profile(report, profile);
    let escaped_hypr = escape_xml(&rec.hyprland_snippet);
    let escaped_sway = escape_xml(&rec.sway_snippet);
    let escaped_x11 = escape_xml(&rec.x11_snippet);
    let escaped_game = escape_xml(&rec.game_advice);

    let mut rows = String::new();
    for (idx, m) in report.flicks.iter().enumerate() {
        let _ = writeln!(
            rows,
            "<tr><td>{}</td><td>{:.1}&deg;</td><td>{:.0}</td><td>{:.3}</td><td>{:.2}x</td><td>{:.1} ms</td><td>{:.1} ms</td></tr>",
            idx + 1,
            m.target_angle_rad.to_degrees(),
            m.target_radius,
            m.ballistic_ratio,
            m.implied_gain,
            m.ballistic_ms,
            m.total_ms
        );
    }

    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<title>polarhid report — {title}</title>
<style>
  body {{ margin: 0; padding: 32px; background: #0d1117; color: #e6edf3; font: 14px/1.5 ui-sans-serif, system-ui, sans-serif; }}
  .wrap {{ max-width: 1020px; margin: 0 auto; }}
  .svg-box {{ overflow-x: auto; border-radius: 12px; }}
  h2 {{ margin-top: 28px; font-size: 16px; color: #f0f6fc; border-bottom: 1px solid #30363d; padding-bottom: 6px; }}
  pre {{ background: #161b22; border: 1px solid #30363d; border-radius: 8px; padding: 14px; overflow-x: auto; font: 12.5px/1.45 ui-monospace, monospace; }}
  table {{ width: 100%; border-collapse: collapse; margin-top: 12px; background: #161b22; border: 1px solid #30363d; }}
  th, td {{ padding: 8px 10px; border-bottom: 1px solid #21262d; text-align: right; font: 12.5px ui-monospace, monospace; }}
  th {{ color: #8b949e; font-weight: 600; }}
</style>
</head>
<body>
<div class="wrap">
  <div class="svg-box">{svg}</div>
  <h2>Zero-Daemon Configs (Use Without Installing <code>polarhidd</code>)</h2>
  <p style="color:#8b949e">{escaped_game}</p>
  <pre>{escaped_hypr}

{escaped_sway}

{escaped_x11}</pre>
  <h2>Optional Full-Polar Daemon Profile (<code>~/.config/polarhid/profile.toml</code>)</h2>
  <pre>{escaped_toml}</pre>
  <h2>Flick Trial Kinematics ({count} accepted)</h2>
  <table>
    <thead><tr><th>#</th><th>Angle</th><th>Radius</th><th>Ballistic rho</th><th>Implied Gain</th><th>Ballistic Time</th><th>Total Time</th></tr></thead>
    <tbody>{rows}</tbody>
  </table>
</div>
</body>
</html>
"#,
        count = report.flicks.len()
    )
}

fn polyline_points(pts: &[(f64, f64)], sx0: f64, sy0: f64, sw: f64, sh: f64) -> String {
    let mut out = String::new();
    for &(nx, ny) in pts {
        let px = sx0 + nx.clamp(0.0, 1.0) * sw;
        let py = sy0 + ny.clamp(-0.5, 0.5) * sh;
        let _ = write!(out, "{px:.1},{py:.1} ");
    }
    out.trim_end().to_owned()
}

fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}
