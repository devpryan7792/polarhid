//! `polarhid` — Control CLI and pre-flight system diagnostics (`doctor`, `status`, `bypass`).

use clap::{Parser, Subcommand, ValueEnum};
use polarhid_core::Profile;
use polarhid_daemon::config_store::ProfileSet;
use polarhid_daemon::ipc::{default_socket_path, send_ipc_request, IpcRequest, IpcResponse};
use polarhid_daemon::sys_input::discover_mice;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Debug, Parser)]
#[command(
    name = "polarhid",
    version,
    about = "Control CLI and diagnostics for polarhid"
)]
struct Cli {
    /// Unix socket path for `polarhidd` IPC.
    #[arg(long)]
    socket: Option<PathBuf>,

    /// Emit machine-readable JSON output where supported.
    #[arg(long)]
    json: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Show live daemon status, attached mice, polling rate, and bypass state.
    Status,
    /// Enable, disable, or toggle raw bypass mode on a running `polarhidd`.
    Bypass {
        /// Desired bypass mode.
        #[arg(value_enum)]
        mode: BypassMode,
    },
    /// Reload `profile.toml` and `profiles/*.toml` in a running `polarhidd`.
    Reload,
    /// List candidate physical mouse devices and matched profiles.
    Devices,
    /// Inspect or validate calibration profiles.
    Profile {
        #[command(subcommand)]
        action: ProfileAction,
    },
    /// Stop the running `polarhidd` daemon cleanly.
    Stop,
    /// Run system pre-flight diagnostics (kernel, `/dev/uinput`, groups, udev, display, mice).
    Doctor,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum BypassMode {
    On,
    Off,
    Toggle,
}

#[derive(Debug, Subcommand)]
enum ProfileAction {
    /// List active `profile.toml` and `profiles/*.toml` overrides.
    List,
    /// Validate a TOML profile file (defaults to `~/.config/polarhid/profile.toml`).
    Validate {
        /// Optional path to a profile TOML file.
        path: Option<PathBuf>,
    },
    /// Print the active default profile TOML.
    Show,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let socket = cli.socket.clone().unwrap_or_else(default_socket_path);

    match &cli.command {
        Command::Status => cmd_status(&socket, cli.json),
        Command::Bypass { mode } => cmd_bypass(&socket, *mode, cli.json),
        Command::Reload => cmd_simple(&socket, &IpcRequest::Reload, cli.json),
        Command::Stop => cmd_simple(&socket, &IpcRequest::Stop, cli.json),
        Command::Devices => cmd_devices(&socket, cli.json),
        Command::Profile { action } => cmd_profile(action),
        Command::Doctor => cmd_doctor(),
    }
}

fn cmd_status(socket: &Path, json: bool) -> ExitCode {
    match send_ipc_request(socket, &IpcRequest::Status) {
        Ok(IpcResponse::Status(st)) => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&st).unwrap_or_else(|_| "{}".to_owned())
                );
            } else {
                println!(
                    "polarhidd pid={}  uptime={}s  bypass={}",
                    st.pid, st.uptime_secs, st.bypass
                );
                println!("config_dir: {}", st.config_dir);
                if st.active_devices.is_empty() {
                    println!("active_devices: (none attached)");
                } else {
                    for d in &st.active_devices {
                        println!(
                            "  - {} [{}] {}  profile={}  rot={:+.2}deg  polar={}  ~{:.0}Hz  frames={}",
                            d.path,
                            d.vid_pid,
                            d.name,
                            d.profile_name,
                            d.rotation_deg,
                            if d.polar_enabled { "on" } else { "off" },
                            d.estimated_hz,
                            d.frames_processed
                        );
                    }
                }
            }
            ExitCode::SUCCESS
        }
        Ok(IpcResponse::Error { message }) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
        Ok(_) => {
            eprintln!("unexpected IPC response");
            ExitCode::FAILURE
        }
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_bypass(socket: &Path, mode: BypassMode, json: bool) -> ExitCode {
    let enabled = match mode {
        BypassMode::On => Some(true),
        BypassMode::Off => Some(false),
        BypassMode::Toggle => None,
    };
    cmd_simple(socket, &IpcRequest::SetBypass { enabled }, json)
}

fn cmd_simple(socket: &Path, req: &IpcRequest, json: bool) -> ExitCode {
    match send_ipc_request(socket, req) {
        Ok(resp) => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&resp).unwrap_or_else(|_| "{}".to_owned())
                );
                return if matches!(resp, IpcResponse::Error { .. }) {
                    ExitCode::FAILURE
                } else {
                    ExitCode::SUCCESS
                };
            }
            match resp {
                IpcResponse::Ok { message } => {
                    println!("{message}");
                    ExitCode::SUCCESS
                }
                IpcResponse::Error { message } => {
                    eprintln!("error: {message}");
                    ExitCode::FAILURE
                }
                _ => {
                    eprintln!("unexpected IPC response");
                    ExitCode::FAILURE
                }
            }
        }
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_devices(socket: &Path, json: bool) -> ExitCode {
    if let Ok(IpcResponse::Devices { devices }) = send_ipc_request(socket, &IpcRequest::Devices) {
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&devices).unwrap_or_else(|_| "[]".to_owned())
            );
        } else if devices.is_empty() {
            println!("No physical mouse devices detected.");
        } else {
            for d in devices {
                let tag = if d.attached { "attached" } else { "idle" };
                println!(
                    "{}  [{}]  {}  ({})  profile={}",
                    d.path, d.vid_pid, d.name, tag, d.profile_name
                );
            }
        }
        return ExitCode::SUCCESS;
    }

    let profiles = ProfileSet::load(None).ok();
    let mice = discover_mice();
    if json {
        println!("[]");
        if mice.is_empty() {
            return ExitCode::SUCCESS;
        }
    }
    if mice.is_empty() {
        println!("No readable physical mice under /dev/input/event* (daemon offline).");
    } else {
        for m in mice {
            let vp = m.vid_pid();
            let prof_name = profiles.as_ref().map_or("default", |ps| {
                ps.resolve_for_device(&m.name, Some(&vp)).meta.name.as_str()
            });
            println!(
                "{}  [{vp}]  {}  (daemon offline)  profile={prof_name}",
                m.path.display(),
                m.name
            );
        }
    }
    ExitCode::SUCCESS
}

fn cmd_profile(action: &ProfileAction) -> ExitCode {
    match action {
        ProfileAction::List => match ProfileSet::load(None) {
            Ok(set) => {
                let default_exists = set.default_path.exists();
                println!(
                    "default: {} ({})",
                    set.default_path.display(),
                    if default_exists {
                        "present"
                    } else {
                        "using built-in identity"
                    }
                );
                if set.device_profiles.is_empty() {
                    println!(
                        "per-device overrides: (none in {}/profiles)",
                        set.config_dir.display()
                    );
                } else {
                    for (path, prof) in &set.device_profiles {
                        println!(
                            "  - {}  name={}  match=`{}`  rot={:+.2}deg",
                            path.display(),
                            prof.meta.name,
                            prof.meta.device_match,
                            prof.rotation.angle_deg
                        );
                    }
                }
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("{err}");
                ExitCode::FAILURE
            }
        },
        ProfileAction::Validate { path } => {
            let target = path
                .clone()
                .unwrap_or_else(|| ProfileSet::default_config_dir().join("profile.toml"));
            match Profile::load(&target) {
                Ok(prof) => {
                    println!(
                        "OK: {} (name={}, rot={:+.2}deg, polar_enabled={})",
                        target.display(),
                        prof.meta.name,
                        prof.rotation.angle_deg,
                        prof.polar_gain.enabled
                    );
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("INVALID {}: {err}", target.display());
                    ExitCode::FAILURE
                }
            }
        }
        ProfileAction::Show => match ProfileSet::load(None) {
            Ok(set) => match set.default_profile.to_toml_string() {
                Ok(txt) => {
                    print!("{txt}");
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("{err}");
                    ExitCode::FAILURE
                }
            },
            Err(err) => {
                eprintln!("{err}");
                ExitCode::FAILURE
            }
        },
    }
}

fn cmd_doctor() -> ExitCode {
    let mut warnings = 0_u32;
    let mut failures = 0_u32;

    println!("polarhid doctor");
    println!("---------------");

    // 1. Kernel release
    if let Ok(rel) = fs::read_to_string("/proc/sys/kernel/osrelease") {
        println!("[OK]   kernel: {}", rel.trim());
    }

    // 2. Display session
    let session_type = std::env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| "unknown".to_owned());
    let wayland = std::env::var("WAYLAND_DISPLAY").ok();
    let x11 = std::env::var("DISPLAY").ok();
    println!(
        "[OK]   session: type={session_type} wayland={} x11={}",
        wayland.as_deref().unwrap_or("-"),
        x11.as_deref().unwrap_or("-")
    );

    // 3. `/dev/uinput` availability and write access
    let uinput_path = Path::new("/dev/uinput");
    if !uinput_path.exists() {
        println!("[FAIL] /dev/uinput missing (try `sudo modprobe uinput`)");
        failures += 1;
    } else if OpenOptions::new().write(true).open(uinput_path).is_ok() {
        println!("[OK]   /dev/uinput is writable");
    } else {
        println!(
            "[WARN] /dev/uinput exists but is not writable by current user (install 99-polarhid.rules)"
        );
        warnings += 1;
    }

    // 4. udev rules check
    let udev_found = [
        "/etc/udev/rules.d/99-polarhid.rules",
        "/usr/lib/udev/rules.d/99-polarhid.rules",
    ]
    .iter()
    .any(|p| Path::new(p).exists());
    if udev_found {
        println!("[OK]   99-polarhid.rules udev rule installed");
    } else {
        println!(
            "[WARN] 99-polarhid.rules not found in /etc/udev/rules.d or /usr/lib/udev/rules.d"
        );
        warnings += 1;
    }

    // 5. `input` group membership
    if user_in_input_group() {
        println!("[OK]   user belongs to `input` group");
    } else {
        println!("[WARN] user is not in `input` group (`sudo usermod -aG input $USER` + re-login)");
        warnings += 1;
    }

    // 6. Readable physical mice
    let mice = discover_mice();
    if mice.is_empty() {
        println!("[WARN] no readable physical mice under /dev/input/event*");
        warnings += 1;
    } else {
        println!("[OK]   detected {} physical mouse device(s):", mice.len());
        for m in &mice {
            println!("       {} [{}] {}", m.path.display(), m.vid_pid(), m.name);
        }
    }

    // 7. Profile check
    let default_prof = ProfileSet::default_config_dir().join("profile.toml");
    if default_prof.exists() {
        match Profile::load(&default_prof) {
            Ok(p) => println!(
                "[OK]   profile valid: {} (rot={:+.2}deg, polar={})",
                default_prof.display(),
                p.rotation.angle_deg,
                p.polar_gain.enabled
            ),
            Err(err) => {
                println!("[FAIL] invalid profile {}: {err}", default_prof.display());
                failures += 1;
            }
        }
    } else {
        println!(
            "[INFO] no profile yet at {} (run `polarhid-cal` to calibrate)",
            default_prof.display()
        );
    }

    // 8. Daemon IPC socket check
    let sock = default_socket_path();
    match send_ipc_request(&sock, &IpcRequest::Status) {
        Ok(IpcResponse::Status(st)) => {
            println!(
                "[OK]   polarhidd running (pid={}, attached={}, bypass={})",
                st.pid,
                st.active_devices.len(),
                st.bypass
            );
        }
        _ => {
            println!("[INFO] polarhidd not running at {}", sock.display());
        }
    }

    println!();
    println!("Summary: {failures} failure(s), {warnings} warning(s).");
    if failures > 0 {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn user_in_input_group() -> bool {
    let Ok(group_file) = fs::read_to_string("/etc/group") else {
        return false;
    };
    let Some(input_gid) = group_file.lines().find_map(|line| {
        let mut parts = line.split(':');
        let name = parts.next()?;
        let _pw = parts.next()?;
        let gid = parts.next()?.parse::<libc::gid_t>().ok()?;
        (name == "input").then_some(gid)
    }) else {
        return false;
    };

    #[allow(unsafe_code)]
    unsafe {
        // SAFETY: `getgid()` and `getgroups()` follow standard POSIX contracts.
        if libc::getgid() == input_gid {
            return true;
        }
        let n = libc::getgroups(0, std::ptr::null_mut());
        if n <= 0 {
            return false;
        }
        let mut gids = vec![0 as libc::gid_t; n as usize];
        let m = libc::getgroups(n, gids.as_mut_ptr());
        if m <= 0 {
            return false;
        }
        gids[..m as usize].contains(&input_gid)
    }
}
