//! Zero-daemon native compositor, X11, and in-game configuration recommendations.

use crate::calibration::AnalysisReport;
use crate::profile::Profile;
use crate::transform::PolarTransform;
use std::f64::consts::PI;

/// Actionable, zero-daemon settings derived from a calibrated [`Profile`].
#[derive(Debug, Clone, PartialEq)]
pub struct NativeRecommendations {
    /// Device name placeholder or detected device name.
    pub device_label: String,
    /// Clockwise rotation in `[0.0, 360.0)` degrees for Sway `rotation_angle`.
    pub rotation_cw_deg: f64,
    /// Nearest integer clockwise rotation in `0..360` for Hyprland `rotation`.
    pub rotation_cw_int: u16,
    /// Average horizontal directional gain (`0.5 * (g(0) + g(pi))`).
    pub horiz_gain: f64,
    /// Average vertical directional gain (`0.5 * (g(pi/2) + g(-pi/2))`).
    pub vert_gain: f64,
    /// Recommended vertical-to-horizontal sensitivity ratio (`vert_gain / horiz_gain`).
    pub vert_to_horiz_ratio: f64,
    /// Ready-to-paste Hyprland snippet.
    pub hyprland_snippet: String,
    /// Ready-to-paste Sway snippet.
    pub sway_snippet: String,
    /// Ready-to-paste X11 `xinput` `Coordinate Transformation Matrix` snippet.
    pub x11_snippet: String,
    /// Human-readable in-game / aim-trainer tuning guidance.
    pub game_advice: String,
}

impl NativeRecommendations {
    /// Computes zero-daemon compositor/X11/game recommendations from an [`AnalysisReport`] and [`Profile`].
    #[must_use]
    pub fn from_profile(report: &AnalysisReport, profile: &Profile) -> Self {
        let device_label = if profile.meta.name.trim().is_empty()
            || profile.meta.name == "default"
            || profile.meta.name == "calibrated"
        {
            "<your-mouse-from-hyprctl-devices>".to_owned()
        } else {
            profile.meta.name.clone()
        };

        let raw_rot = if profile.rotation.enabled {
            profile.rotation.angle_deg
        } else {
            0.0
        };
        let rotation_cw_deg = raw_rot.rem_euclid(360.0);
        let rotation_cw_int = (raw_rot.round().rem_euclid(360.0) as u16) % 360;

        let xform = PolarTransform::from_profile(profile);
        let horiz_gain = 0.5 * (xform.gain_at(0.0) + xform.gain_at(PI));
        let vert_gain = 0.5 * (xform.gain_at(PI / 2.0) + xform.gain_at(-PI / 2.0));
        let vert_to_horiz_ratio = if horiz_gain > 1e-6 {
            vert_gain / horiz_gain
        } else {
            1.0
        };

        let hyprland_snippet = format!(
            "# ~/.config/hypr/hyprland.conf (rotation is integer 0..359 deg CW via libinput)\ndevice {{\n    name = {device_label}\n    accel_profile = flat\n    rotation = {rotation_cw_int}\n}}"
        );

        let sway_snippet = format!(
            "# ~/.config/sway/config (find identifier via `swaymsg -t get_inputs`)\ninput type:pointer {{\n    accel_profile flat\n    rotation_angle {rotation_cw_deg:.2}\n}}"
        );

        // 2D affine matrix M = S(horiz_gain, vert_gain) * R(phi)
        let phi = raw_rot.to_radians();
        let (s, c) = phi.sin_cos();
        let m00 = horiz_gain * c;
        let m01 = -horiz_gain * s;
        let m10 = vert_gain * s;
        let m11 = vert_gain * c;
        let x11_snippet = format!(
            "# X11 (`xinput list` to get device name/id)\nxinput set-prop \"<device>\" \"Coordinate Transformation Matrix\" \\\n  {m00:.4} {m01:.4} 0  {m10:.4} {m11:.4} 0  0 0 1"
        );

        let game_advice = if report.flicks.is_empty() {
            format!(
                "Apply {raw_rot:+.2} deg sensor rotation (CW {rotation_cw_deg:.2} deg) in compositor/mouse driver."
            )
        } else if (vert_to_horiz_ratio - 1.0).abs() < 0.03 {
            format!(
                "Your horizontal/vertical balance is nearly isotropic ({vert_to_horiz_ratio:.2}x); wrist-tilt rotation ({raw_rot:+.2} deg) alone covers most of your bias."
            )
        } else {
            format!(
                "Set Vertical/Horizontal sensitivity ratio (or Source/CS2 `m_pitch` scale) to {vert_to_horiz_ratio:.2}x (H={horiz_gain:.2}x, V={vert_gain:.2}x)."
            )
        };

        Self {
            device_label,
            rotation_cw_deg,
            rotation_cw_int,
            horiz_gain,
            vert_gain,
            vert_to_horiz_ratio,
            hyprland_snippet,
            sway_snippet,
            x11_snippet,
            game_advice,
        }
    }
}
