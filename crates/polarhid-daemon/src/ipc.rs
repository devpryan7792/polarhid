//! Unix domain socket JSON-line IPC control plane for `polarhidd` <-> `polarhid`.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Control request sent from `polarhid` CLI to `polarhidd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcRequest {
    /// Query daemon status, active devices, and live polling rates.
    Status,
    /// Enable, disable, or toggle raw bypass mode (`None` = toggle).
    SetBypass {
        /// Target bypass state, or `None` to flip current state.
        enabled: Option<bool>,
    },
    /// Reload `profile.toml` and `profiles/*.toml`.
    Reload,
    /// List physical mice and whether each is currently attached.
    Devices,
    /// Gracefully stop the daemon (releasing all grabs).
    Stop,
}

/// Live metrics for a single attached physical mouse.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActiveDeviceStatus {
    /// Physical `/dev/input/event*` path.
    pub path: String,
    /// Device name.
    pub name: String,
    /// Hardware `VID:PID`.
    pub vid_pid: String,
    /// Active profile name.
    pub profile_name: String,
    /// Active rotation correction in degrees (`0.0` if disabled).
    pub rotation_deg: f64,
    /// Whether directional polar gain is enabled.
    pub polar_enabled: bool,
    /// Exponentially smoothed hardware polling rate in Hz.
    pub estimated_hz: f64,
    /// Total `EV_SYN` motion/report frames processed.
    pub frames_processed: u64,
}

/// Snapshot returned by [`IpcRequest::Status`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DaemonStatus {
    /// Daemon process ID.
    pub pid: u32,
    /// Daemon uptime in seconds.
    pub uptime_secs: u64,
    /// Whether global raw bypass is active.
    pub bypass: bool,
    /// Configuration directory in use.
    pub config_dir: String,
    /// Attached mouse sessions.
    pub active_devices: Vec<ActiveDeviceStatus>,
}

/// Discovered device record returned by [`IpcRequest::Devices`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredDeviceDto {
    /// Device path.
    pub path: String,
    /// Device name.
    pub name: String,
    /// Hardware `VID:PID`.
    pub vid_pid: String,
    /// Whether `polarhidd` currently holds a filter session on it.
    pub attached: bool,
    /// Matched profile name.
    pub profile_name: String,
}

/// Control response sent from `polarhidd` back to `polarhid` CLI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum IpcResponse {
    /// Response to `Status`.
    Status(DaemonStatus),
    /// Response to `Devices`.
    Devices {
        /// Discovered mouse devices.
        devices: Vec<DiscoveredDeviceDto>,
    },
    /// Generic success acknowledgement.
    Ok {
        /// Human-readable message.
        message: String,
    },
    /// Error message.
    Error {
        /// Failure details.
        message: String,
    },
}

/// Returns the default Unix socket path (`$XDG_RUNTIME_DIR/polarhid.sock`).
#[must_use]
pub fn default_socket_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        PathBuf::from(dir).join("polarhid.sock")
    } else {
        #[allow(unsafe_code)]
        let uid = unsafe {
            // SAFETY: `getuid()` is always safe and infallible on POSIX.
            libc::getuid()
        };
        PathBuf::from(format!("/tmp/polarhid-{uid}.sock"))
    }
}

/// Non-blocking Unix domain socket server with automatic cleanup on drop.
#[derive(Debug)]
pub struct IpcServer {
    listener: UnixListener,
    path: PathBuf,
}

impl IpcServer {
    /// Binds a non-blocking Unix domain socket at `path`, removing stale dead sockets first.
    ///
    /// # Errors
    /// Returns an error if another live daemon already owns the socket or bind fails.
    pub fn bind(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| {
                    format!("failed to create socket dir {}: {e}", parent.display())
                })?;
            }
        }

        if path.exists() {
            // Probe whether an existing daemon is actively listening before removing stale socket.
            if UnixStream::connect(path).is_ok() {
                return Err(format!(
                    "another polarhidd instance is already listening at {}",
                    path.display()
                ));
            }
            let _ = fs::remove_file(path);
        }

        let listener = UnixListener::bind(path)
            .map_err(|e| format!("failed to bind IPC socket {}: {e}", path.display()))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("failed to set IPC socket non-blocking: {e}"))?;

        Ok(Self {
            listener,
            path: path.to_path_buf(),
        })
    }

    /// Raw file descriptor for `poll(2)`.
    #[must_use]
    pub fn as_raw_fd(&self) -> RawFd {
        self.listener.as_raw_fd()
    }

    /// Accepts one pending client connection and parses its [`IpcRequest`], if any.
    #[must_use]
    pub fn try_accept(&self) -> Option<(UnixStream, IpcRequest)> {
        match self.listener.accept() {
            Ok((stream, _addr)) => {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
                let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                if reader.read_line(&mut line).ok()? == 0 {
                    return None;
                }
                let req: IpcRequest = serde_json::from_str(line.trim()).ok()?;
                Some((stream, req))
            }
            Err(_) => None,
        }
    }

    /// Sends a serialized [`IpcResponse`] over an accepted client stream.
    pub fn send_response(mut stream: UnixStream, resp: &IpcResponse) {
        if let Ok(mut json) = serde_json::to_string(resp) {
            json.push('\n');
            let _ = stream.write_all(json.as_bytes());
        }
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Sends a single [`IpcRequest`] to a running `polarhidd` socket and reads its response.
///
/// # Errors
/// Returns an error if the socket is unreachable or the response cannot be parsed.
pub fn send_ipc_request(socket_path: &Path, req: &IpcRequest) -> Result<IpcResponse, String> {
    let mut stream = UnixStream::connect(socket_path).map_err(|e| {
        format!(
            "cannot connect to polarhidd at {} ({e})",
            socket_path.display()
        )
    })?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

    let mut payload =
        serde_json::to_string(req).map_err(|e| format!("failed to serialize IPC request: {e}"))?;
    payload.push('\n');
    stream
        .write_all(payload.as_bytes())
        .map_err(|e| format!("IPC write failed: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let n = reader
        .read_line(&mut line)
        .map_err(|e| format!("IPC read failed: {e}"))?;
    if n == 0 {
        return Err("polarhidd closed IPC connection without a response".to_owned());
    }
    serde_json::from_str(line.trim()).map_err(|e| format!("invalid IPC response JSON: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipc_roundtrip_over_unix_socket() {
        let dir = std::env::temp_dir().join(format!("polarhid-ipc-{}", std::process::id()));
        let sock = dir.join("test.sock");
        let server = IpcServer::bind(&sock).expect("bind server");

        let handle = std::thread::spawn({
            let sock = sock.clone();
            move || {
                send_ipc_request(
                    &sock,
                    &IpcRequest::SetBypass {
                        enabled: Some(true),
                    },
                )
                .expect("client roundtrip")
            }
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut accepted = None;
        while std::time::Instant::now() < deadline {
            if let Some(pair) = server.try_accept() {
                accepted = Some(pair);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let (stream, req) = accepted.expect("accepted request");
        assert_eq!(
            req,
            IpcRequest::SetBypass {
                enabled: Some(true)
            }
        );
        IpcServer::send_response(
            stream,
            &IpcResponse::Ok {
                message: "bypass=true".to_owned(),
            },
        );

        let resp = handle.join().expect("client thread");
        assert_eq!(
            resp,
            IpcResponse::Ok {
                message: "bypass=true".to_owned()
            }
        );

        drop(server);
        let _ = fs::remove_dir_all(&dir);
    }
}
