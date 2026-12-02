//! Replayable raw motion trial recording types and JSON persistence.

use crate::error::PolarError;
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

/// Current recording schema version.
pub const RECORDING_VERSION: u32 = 1;

/// A single time-stamped relative motion sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawSample {
    /// Microseconds elapsed since the previous sample (`0` for the first sample).
    pub dt_us: u32,
    /// Raw horizontal delta counts.
    pub dx: i32,
    /// Raw vertical delta counts.
    pub dy: i32,
}

/// A single horizontal sweep trial for wrist-tilt calibration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SweepTrial {
    /// Ordered relative motion samples collected during the sweep.
    pub samples: Vec<RawSample>,
}

/// Experimental condition tag for controlled blind A/B validation flicks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbCondition {
    /// Unmodified raw input (control).
    Raw,
    /// Candidate `polarhid` transform active (treatment).
    Calibrated,
}

/// A single center-outward flick trial toward `(target_x, target_y)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlickTrial {
    /// Target horizontal offset from origin in sensor counts.
    pub target_x: f64,
    /// Target vertical offset from origin in sensor counts.
    pub target_y: f64,
    /// Ordered relative motion samples from movement onset until click.
    pub samples: Vec<RawSample>,
    /// Optional blind A/B tag (`None` for calibration trials).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ab_condition: Option<AbCondition>,
}

/// Complete calibration and optional blind A/B verification session recording.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrialRecording {
    /// Schema version (must equal `1`).
    pub version: u32,
    /// Optional detected mouse name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mouse_name: Option<String>,
    /// Optional mouse VID:PID string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vid_pid: Option<String>,
    /// Optional polling rate measured during capture (Hz).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polling_rate_hz: Option<u32>,
    /// Horizontal sweep trials for wrist-tilt estimation.
    #[serde(default)]
    pub sweeps: Vec<SweepTrial>,
    /// Center-outward flick trials for polar gain fitting.
    #[serde(default)]
    pub flicks: Vec<FlickTrial>,
    /// Optional blind A/B verification trials.
    #[serde(default)]
    pub ab_flicks: Vec<FlickTrial>,
}

impl Default for TrialRecording {
    fn default() -> Self {
        Self {
            version: RECORDING_VERSION,
            mouse_name: None,
            vid_pid: None,
            polling_rate_hz: None,
            sweeps: Vec::new(),
            flicks: Vec::new(),
            ab_flicks: Vec::new(),
        }
    }
}

impl TrialRecording {
    /// Parses a recording from JSON text.
    ///
    /// # Errors
    /// Returns [`PolarError::Json`] or [`PolarError::UnsupportedVersion`].
    pub fn from_json_str(input: &str) -> Result<Self, PolarError> {
        let rec: Self = serde_json::from_str(input)?;
        if rec.version != RECORDING_VERSION {
            return Err(PolarError::UnsupportedVersion(rec.version));
        }
        Ok(rec)
    }

    /// Serializes this recording to pretty JSON.
    ///
    /// # Errors
    /// Returns [`PolarError::Json`].
    pub fn to_json_string(&self) -> Result<String, PolarError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// Loads a recording from disk.
    ///
    /// # Errors
    /// Returns [`PolarError::Io`] or parse errors.
    pub fn load(path: &Path) -> Result<Self, PolarError> {
        let text = fs::read_to_string(path).map_err(|source| PolarError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_json_str(&text)
    }

    /// Atomically saves this recording to disk (`write tmp -> sync_all -> rename`).
    ///
    /// # Errors
    /// Returns serialization or I/O errors.
    pub fn save_atomic(&self, path: &Path) -> Result<(), PolarError> {
        let content = self.to_json_string()?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|source| PolarError::Io {
                    path: parent.to_path_buf(),
                    source,
                })?;
            }
        }
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("recording.json");
        let tmp_path = path.with_file_name(format!(".{file_name}.tmp.{}", std::process::id()));
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp_path)
            .map_err(|source| PolarError::Io {
                path: tmp_path.clone(),
                source,
            })?;
        if let Err(source) = file
            .write_all(content.as_bytes())
            .and_then(|()| file.sync_all())
        {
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
}
