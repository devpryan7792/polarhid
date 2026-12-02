//! Error types for `polarhid-core`.

use std::path::PathBuf;
use thiserror::Error;

/// Errors returned by profile parsing, validation, and calibration routines.
#[derive(Debug, Error)]
pub enum PolarError {
    /// Profile version is not supported by this version of `polarhid`.
    #[error("unsupported profile version {0} (expected 1)")]
    UnsupportedVersion(u32),

    /// A profile field contains an invalid or out-of-range value.
    #[error("invalid profile parameter `{field}`: {reason}")]
    InvalidProfile {
        /// Name of the offending field.
        field: &'static str,
        /// Human-readable validation failure reason.
        reason: String,
    },

    /// Failed to deserialize profile TOML.
    #[error("failed to parse profile TOML: {0}")]
    TomlParse(#[from] toml::de::Error),

    /// Failed to serialize profile TOML.
    #[error("failed to serialize profile TOML: {0}")]
    TomlSerialize(#[from] toml::ser::Error),

    /// Failed to parse or serialize JSON trial recording.
    #[error("failed to process recording JSON: {0}")]
    Json(#[from] serde_json::Error),

    /// Insufficient or invalid calibration input data.
    #[error("calibration failed: {0}")]
    Calibration(String),

    /// Filesystem I/O error while reading or atomically writing a profile.
    #[error("I/O error at `{path}`: {source}")]
    Io {
        /// Path associated with the failing I/O call.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: std::io::Error,
    },
}
