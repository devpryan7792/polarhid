//! Configuration directory discovery and multi-device profile resolution.

use polarhid_core::Profile;
use std::fs;
use std::path::{Path, PathBuf};
use tracing::warn;

/// Resolved collection of user profiles (per-device overrides + default fallback).
#[derive(Debug, Clone, PartialEq)]
pub struct ProfileSet {
    /// Base configuration directory (`~/.config/polarhid`).
    pub config_dir: PathBuf,
    /// Specific profiles from `profiles/*.toml` (sorted by filename).
    pub device_profiles: Vec<(PathBuf, Profile)>,
    /// Fallback profile (`profile.toml` or explicit `--profile` override).
    pub default_profile: Profile,
    /// Source path of `default_profile` (if backed by a file).
    pub default_path: PathBuf,
}

impl ProfileSet {
    /// Returns the default `polarhid` configuration directory (`$XDG_CONFIG_HOME/polarhid`).
    #[must_use]
    pub fn default_config_dir() -> PathBuf {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            PathBuf::from(xdg).join("polarhid")
        } else if let Some(home) = std::env::var_os("HOME") {
            PathBuf::from(home).join(".config").join("polarhid")
        } else {
            PathBuf::from(".")
        }
    }

    /// Loads `profile.toml` (or an explicit `--profile` file) and any `profiles/*.toml` overrides.
    ///
    /// # Errors
    /// Returns an error if an explicit `--profile` path fails to load or if `profile.toml`
    /// exists on disk but fails parsing/validation.
    pub fn load(explicit_profile: Option<&Path>) -> Result<Self, String> {
        let config_dir = explicit_profile
            .and_then(|p| p.parent())
            .filter(|p| !p.as_os_str().is_empty())
            .map_or_else(Self::default_config_dir, Path::to_path_buf);

        let default_path =
            explicit_profile.map_or_else(|| config_dir.join("profile.toml"), Path::to_path_buf);

        let default_profile = if let Some(path) = explicit_profile {
            Profile::load(path).map_err(|e| format!("failed to load {}: {e}", path.display()))?
        } else if default_path.exists() {
            Profile::load(&default_path)
                .map_err(|e| format!("failed to load {}: {e}", default_path.display()))?
        } else {
            Profile::default()
        };

        let mut device_profiles = Vec::new();
        if explicit_profile.is_none() {
            let profiles_dir = config_dir.join("profiles");
            if profiles_dir.is_dir() {
                if let Ok(entries) = fs::read_dir(&profiles_dir) {
                    let mut paths: Vec<PathBuf> = entries
                        .flatten()
                        .map(|e| e.path())
                        .filter(|p| p.extension().is_some_and(|ext| ext == "toml"))
                        .collect();
                    paths.sort();

                    for p in paths {
                        match Profile::load(&p) {
                            Ok(prof) => device_profiles.push((p, prof)),
                            Err(err) => warn!(
                                path = %p.display(),
                                "ignoring invalid per-device profile: {err}"
                            ),
                        }
                    }
                }
            }
        }

        Ok(Self {
            config_dir,
            device_profiles,
            default_profile,
            default_path,
        })
    }

    /// Resolves the best matching profile for a physical mouse device.
    ///
    /// Precedence:
    /// 1. Specific `profiles/*.toml` with non-empty `device_match` matching `VID:PID` exact
    /// 2. Specific `profiles/*.toml` with non-empty `device_match` matching name substring
    /// 3. Fallback `default_profile` (if its `device_match` is empty or matches)
    #[must_use]
    pub fn resolve_for_device(&self, name: &str, vid_pid: Option<&str>) -> &Profile {
        if let Some(vp) = vid_pid {
            for (_, prof) in &self.device_profiles {
                let rule = prof.meta.device_match.trim();
                if !rule.is_empty() && vp.eq_ignore_ascii_case(rule) {
                    return prof;
                }
            }
        }

        for (_, prof) in &self.device_profiles {
            let rule = prof.meta.device_match.trim();
            if !rule.is_empty() && prof.matches_device(name, vid_pid) {
                return prof;
            }
        }

        &self.default_profile
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use polarhid_core::{ProfileMeta, RotationConfig};

    #[test]
    fn resolves_vid_pid_over_name_over_fallback() {
        let mut set = ProfileSet {
            config_dir: PathBuf::from("/tmp"),
            device_profiles: Vec::new(),
            default_profile: Profile {
                meta: ProfileMeta {
                    name: "fallback".to_owned(),
                    device_match: String::new(),
                    preserve_mean_sensitivity: true,
                },
                ..Profile::default()
            },
            default_path: PathBuf::from("/tmp/profile.toml"),
        };

        let logi_name = Profile {
            meta: ProfileMeta {
                name: "logitech-generic".to_owned(),
                device_match: "logitech".to_owned(),
                preserve_mean_sensitivity: true,
            },
            rotation: RotationConfig {
                enabled: true,
                angle_deg: -2.0,
            },
            ..Profile::default()
        };
        let gpro_exact = Profile {
            meta: ProfileMeta {
                name: "gpro-superlight".to_owned(),
                device_match: "046d:c094".to_owned(),
                preserve_mean_sensitivity: true,
            },
            rotation: RotationConfig {
                enabled: true,
                angle_deg: -5.5,
            },
            ..Profile::default()
        };

        set.device_profiles
            .push((PathBuf::from("01-logi.toml"), logi_name));
        set.device_profiles
            .push((PathBuf::from("02-gpro.toml"), gpro_exact));

        assert_eq!(
            set.resolve_for_device("Logitech G Pro X", Some("046d:c094"))
                .meta
                .name,
            "gpro-superlight"
        );
        assert_eq!(
            set.resolve_for_device("Logitech MX Master 3", Some("046d:b023"))
                .meta
                .name,
            "logitech-generic"
        );
        assert_eq!(
            set.resolve_for_device("Razer Viper V3", Some("1532:00c1"))
                .meta
                .name,
            "fallback"
        );
    }
}
