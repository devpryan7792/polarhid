//! Profile schema, validation, device matching, and atomic TOML persistence.

use crate::error::PolarError;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Current supported profile schema version.
pub const PROFILE_VERSION: u32 = 1;

/// Maximum supported Fourier harmonic order (`k <= MAX_HARMONICS`).
pub const MAX_HARMONICS: usize = 16;

/// Maximum allowed absolute sensor rotation correction in degrees.
pub const MAX_ROTATION_DEG: f64 = 45.0;

/// Minimum allowed safety gain multiplier.
pub const MIN_ALLOWED_GAIN: f64 = 0.05;

/// Maximum allowed safety gain multiplier.
pub const MAX_ALLOWED_GAIN: f64 = 10.0;

/// Maximum allowed daemon idle remainder reset timeout in milliseconds.
pub const MAX_IDLE_RESET_MS: u64 = 60_000;

/// Complete user calibration and filter profile (`~/.config/polarhid/profile.toml`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    /// Schema version (must equal `1`).
    pub version: u32,
    /// Metadata and optional device matching rule.
    #[serde(default)]
    pub meta: ProfileMeta,
    /// Rigid sensor rotation (wrist-tilt compensation).
    #[serde(default)]
    pub rotation: RotationConfig,
    /// Smooth periodic polar gain curve $g(\theta)$.
    #[serde(default)]
    pub polar_gain: PolarGainConfig,
    /// Daemon runtime tuning parameters.
    #[serde(default)]
    pub daemon: DaemonConfig,
}

/// Descriptive profile metadata and device matcher.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileMeta {
    /// Human-readable profile name.
    #[serde(default = "default_name")]
    pub name: String,
    /// Optional substring or `"VID:PID"` matcher (empty matches fallback profile).
    #[serde(default)]
    pub device_match: String,
    /// Whether calibration normalizes mean directional gain `a0` to `1.0`.
    #[serde(default = "default_true")]
    pub preserve_mean_sensitivity: bool,
}

/// Rigid sensor rotation configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RotationConfig {
    /// Enables or disables rotation correction.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Counter-clockwise rotation angle in degrees applied to raw `(dx, dy)`.
    #[serde(default)]
    pub angle_deg: f64,
}

/// Truncated Fourier series polar gain configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PolarGainConfig {
    /// Enables or disables directional scaling.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Lower safety clamp on $g(\theta)$.
    #[serde(default = "default_min_gain")]
    pub min_gain: f64,
    /// Upper safety clamp on $g(\theta)$.
    #[serde(default = "default_max_gain")]
    pub max_gain: f64,
    /// Constant isotropic term `a0`.
    #[serde(default = "default_a0")]
    pub a0: f64,
    /// Harmonic terms `(k, a_k, b_k)` for `a_k * cos(k * theta) + b_k * sin(k * theta)`.
    #[serde(default)]
    pub harmonics: Vec<Harmonic>,
}

/// Single Fourier harmonic term of order `k`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Harmonic {
    /// Positive integer harmonic frequency (`1..=MAX_HARMONICS`).
    pub k: usize,
    /// Cosine coefficient `a_k`.
    pub a: f64,
    /// Sine coefficient `b_k`.
    pub b: f64,
}

/// Runtime parameters consumed by `polarhidd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonConfig {
    /// Milliseconds of pointer inactivity before resetting fractional remainders (`0` disables).
    #[serde(default = "default_idle_reset_ms")]
    pub idle_reset_ms: u64,
}

fn default_name() -> String {
    "default".to_owned()
}

const fn default_true() -> bool {
    true
}

const fn default_min_gain() -> f64 {
    0.50
}

const fn default_max_gain() -> f64 {
    2.00
}

const fn default_a0() -> f64 {
    1.0
}

const fn default_idle_reset_ms() -> u64 {
    250
}

impl Default for ProfileMeta {
    fn default() -> Self {
        Self {
            name: default_name(),
            device_match: String::new(),
            preserve_mean_sensitivity: true,
        }
    }
}

impl Default for RotationConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            angle_deg: 0.0,
        }
    }
}

impl Default for PolarGainConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            min_gain: default_min_gain(),
            max_gain: default_max_gain(),
            a0: default_a0(),
            harmonics: Vec::new(),
        }
    }
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            idle_reset_ms: default_idle_reset_ms(),
        }
    }
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            version: PROFILE_VERSION,
            meta: ProfileMeta::default(),
            rotation: RotationConfig::default(),
            polar_gain: PolarGainConfig::default(),
            daemon: DaemonConfig::default(),
        }
    }
}

impl Profile {
    /// Validates all profile fields against safety and mathematical invariants.
    ///
    /// # Errors
    /// Returns [`PolarError::UnsupportedVersion`] or [`PolarError::InvalidProfile`]
    /// when any parameter is non-finite or out of bounds.
    pub fn validate(&self) -> Result<(), PolarError> {
        if self.version != PROFILE_VERSION {
            return Err(PolarError::UnsupportedVersion(self.version));
        }

        if !self.rotation.angle_deg.is_finite() || self.rotation.angle_deg.abs() > MAX_ROTATION_DEG
        {
            return Err(PolarError::InvalidProfile {
                field: "rotation.angle_deg",
                reason: format!(
                    "must be finite and within [-{MAX_ROTATION_DEG}, {MAX_ROTATION_DEG}], got {}",
                    self.rotation.angle_deg
                ),
            });
        }

        let pg = &self.polar_gain;
        if !pg.min_gain.is_finite() || pg.min_gain < MIN_ALLOWED_GAIN {
            return Err(PolarError::InvalidProfile {
                field: "polar_gain.min_gain",
                reason: format!(
                    "must be finite and >= {MIN_ALLOWED_GAIN}, got {}",
                    pg.min_gain
                ),
            });
        }
        if !pg.max_gain.is_finite() || pg.max_gain > MAX_ALLOWED_GAIN || pg.max_gain < pg.min_gain {
            return Err(PolarError::InvalidProfile {
                field: "polar_gain.max_gain",
                reason: format!(
                    "must be finite, <= {MAX_ALLOWED_GAIN}, and >= min_gain ({}), got {}",
                    pg.min_gain, pg.max_gain
                ),
            });
        }
        if !pg.a0.is_finite() || pg.a0 <= 0.0 {
            return Err(PolarError::InvalidProfile {
                field: "polar_gain.a0",
                reason: format!("must be finite and > 0.0, got {}", pg.a0),
            });
        }

        if pg.harmonics.len() > MAX_HARMONICS {
            return Err(PolarError::InvalidProfile {
                field: "polar_gain.harmonics",
                reason: format!(
                    "at most {MAX_HARMONICS} harmonics supported, got {}",
                    pg.harmonics.len()
                ),
            });
        }

        let mut seen_k = HashSet::with_capacity(pg.harmonics.len());
        for h in &pg.harmonics {
            if h.k == 0 || h.k > MAX_HARMONICS {
                return Err(PolarError::InvalidProfile {
                    field: "polar_gain.harmonics.k",
                    reason: format!(
                        "harmonic order k must be in 1..={MAX_HARMONICS}, got {}",
                        h.k
                    ),
                });
            }
            if !seen_k.insert(h.k) {
                return Err(PolarError::InvalidProfile {
                    field: "polar_gain.harmonics.k",
                    reason: format!("duplicate harmonic order k={}", h.k),
                });
            }
            if !h.a.is_finite() || !h.b.is_finite() {
                return Err(PolarError::InvalidProfile {
                    field: "polar_gain.harmonics",
                    reason: format!("non-finite coefficients at k={}", h.k),
                });
            }
        }

        if self.daemon.idle_reset_ms > MAX_IDLE_RESET_MS {
            return Err(PolarError::InvalidProfile {
                field: "daemon.idle_reset_ms",
                reason: format!(
                    "must be <= {MAX_IDLE_RESET_MS}, got {}",
                    self.daemon.idle_reset_ms
                ),
            });
        }

        Ok(())
    }

    /// Parses and validates a profile from TOML text.
    ///
    /// # Errors
    /// Returns [`PolarError::TomlParse`] or validation errors.
    pub fn from_toml_str(input: &str) -> Result<Self, PolarError> {
        let profile: Self = toml::from_str(input)?;
        profile.validate()?;
        Ok(profile)
    }

    /// Validates and serializes this profile to pretty TOML.
    ///
    /// # Errors
    /// Returns validation or serialization errors.
    pub fn to_toml_string(&self) -> Result<String, PolarError> {
        self.validate()?;
        Ok(toml::to_string_pretty(self)?)
    }

    /// Loads and validates a profile from disk.
    ///
    /// # Errors
    /// Returns [`PolarError::Io`], parse, or validation errors.
    pub fn load(path: &Path) -> Result<Self, PolarError> {
        let content = fs::read_to_string(path).map_err(|source| PolarError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_toml_str(&content)
    }

    /// Atomically persists a validated profile (`write tmp -> sync_all -> rename`).
    ///
    /// # Errors
    /// Returns validation, serialization, or filesystem I/O errors.
    pub fn save_atomic(&self, path: &Path) -> Result<(), PolarError> {
        let serialized = self.to_toml_string()?;

        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|source| PolarError::Io {
                    path: parent.to_path_buf(),
                    source,
                })?;
            }
        }

        let tmp_path = temp_sibling_path(path);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|source| PolarError::Io {
                path: tmp_path.clone(),
                source,
            })?;

        let write_res = (|| -> std::io::Result<()> {
            file.write_all(serialized.as_bytes())?;
            file.sync_all()?;
            Ok(())
        })();

        if let Err(source) = write_res {
            let _ = fs::remove_file(&tmp_path);
            return Err(PolarError::Io {
                path: tmp_path,
                source,
            });
        }

        fs::rename(&tmp_path, path).map_err(|source| {
            let _ = fs::remove_file(&tmp_path);
            PolarError::Io {
                path: path.to_path_buf(),
                source,
            }
        })?;

        Ok(())
    }

    /// Checks whether this profile's `device_match` rule targets a physical device.
    ///
    /// Empty `device_match` acts as a wildcard fallback. Non-empty matchers compare
    /// case-insensitively against `"VID:PID"` (exact) or device name (substring).
    #[must_use]
    pub fn matches_device(&self, device_name: &str, vid_pid: Option<&str>) -> bool {
        let rule = self.meta.device_match.trim();
        if rule.is_empty() {
            return true;
        }
        if let Some(vp) = vid_pid {
            if vp.eq_ignore_ascii_case(rule) {
                return true;
            }
        }
        device_name
            .to_ascii_lowercase()
            .contains(&rule.to_ascii_lowercase())
    }
}

fn temp_sibling_path(target: &Path) -> PathBuf {
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("profile.toml");
    let tmp_name = format!(".{file_name}.tmp.{pid}.{nanos}");
    target.with_file_name(tmp_name)
}
