//! `polarhidd` — Linux sub-compositor polar input filter daemon with hotplug & IPC.

use clap::Parser;
use polarhid_core::PolarFilter;
use polarhid_daemon::config_store::ProfileSet;
use polarhid_daemon::frame::{FrameBatcher, RawInputEvent, EV_SYN, FRAME_OUT_CAPACITY, SYN_REPORT};
use polarhid_daemon::hotplug::{HotplugEvent, UeventMonitor};
use polarhid_daemon::ipc::{
    default_socket_path, ActiveDeviceStatus, DaemonStatus, DiscoveredDeviceDto, IpcRequest,
    IpcResponse, IpcServer,
};
use polarhid_daemon::sys_input::{
    discover_mice, install_panic_ungrab_hook, probe_device, DeviceInfo, EvdevDevice, InputError,
    UinputDevice,
};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM, SIGUSR1};
use signal_hook::flag;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::{error, info, warn};

#[derive(Debug, Parser)]
#[command(
    name = "polarhidd",
    version,
    about = "Sub-compositor polar mouse sensitivity & wrist-tilt filter daemon"
)]
struct Cli {
    /// List candidate physical mouse devices and exit.
    #[arg(long)]
    list: bool,

    /// Restrict to a specific device path (`/dev/input/eventX`), `VID:PID`, or name substring.
    #[arg(short, long)]
    device: Option<String>,

    /// Path to `profile.toml` (defaults to `$XDG_CONFIG_HOME/polarhid/profile.toml`).
    #[arg(short, long)]
    profile: Option<PathBuf>,

    /// Unix socket path for `polarhid` control IPC.
    #[arg(long)]
    socket: Option<PathBuf>,

    /// Start in raw bypass mode (toggle anytime via `polarhid bypass toggle` or `SIGUSR1`).
    #[arg(long)]
    bypass: bool,

    /// Safety timeout: automatically release all grabs and exit after N seconds.
    #[arg(long)]
    test_seconds: Option<u64>,
}

struct DeviceSession {
    evdev: EvdevDevice,
    uinput: UinputDevice,
    filter: PolarFilter,
    batcher: FrameBatcher,
    profile_name: String,
    rotation_deg: f64,
    polar_enabled: bool,
    frames_processed: u64,
    last_syn_ns: Option<u64>,
    estimated_hz: f64,
}

impl DeviceSession {
    fn attach(info: &DeviceInfo, profiles: &ProfileSet, bypass: bool) -> Result<Self, String> {
        let vid_pid = info.vid_pid();
        let prof = profiles.resolve_for_device(&info.name, Some(&vid_pid));
        let mut evdev = EvdevDevice::open(&info.path).map_err(|e| e.to_string())?;
        let uinput = UinputDevice::create_mirror(info).map_err(|e| {
            format!("{e} (ensure `/dev/uinput` is writable via udev rule or `input` group)")
        })?;

        // Allow udev/libinput to settle the virtual pointer before grabbing hardware.
        std::thread::sleep(Duration::from_millis(100));
        evdev.grab().map_err(|e| e.to_string())?;

        info!(
            device = %info.path.display(),
            name = %info.name,
            vid_pid = %vid_pid,
            profile = %prof.meta.name,
            rotation_deg = prof.rotation.angle_deg,
            polar_enabled = prof.polar_gain.enabled,
            "attached mouse session"
        );

        Ok(Self {
            evdev,
            uinput,
            filter: PolarFilter::from_profile(prof),
            batcher: FrameBatcher::new(bypass),
            profile_name: prof.meta.name.clone(),
            rotation_deg: if prof.rotation.enabled {
                prof.rotation.angle_deg
            } else {
                0.0
            },
            polar_enabled: prof.polar_gain.enabled,
            frames_processed: 0,
            last_syn_ns: None,
            estimated_hz: 0.0,
        })
    }

    fn apply_profiles(&mut self, profiles: &ProfileSet) {
        let info = self.evdev.info();
        let vp = info.vid_pid();
        let prof = profiles.resolve_for_device(&info.name, Some(&vp));
        self.filter.update_profile(prof);
        self.profile_name.clone_from(&prof.meta.name);
        self.rotation_deg = if prof.rotation.enabled {
            prof.rotation.angle_deg
        } else {
            0.0
        };
        self.polar_enabled = prof.polar_gain.enabled;
    }

    fn update_telemetry(&mut self, ev: RawInputEvent) {
        if ev.type_ == EV_SYN && ev.code == SYN_REPORT {
            self.frames_processed = self.frames_processed.saturating_add(1);
            let ts_ns = (ev.tv_sec.max(0) as u64)
                .saturating_mul(1_000_000_000)
                .saturating_add((ev.tv_usec.max(0) as u64).saturating_mul(1_000));
            if let Some(prev) = self.last_syn_ns {
                let dt_ns = ts_ns.saturating_sub(prev);
                if (20_000..=100_000_000).contains(&dt_ns) {
                    let inst_hz = 1_000_000_000.0 / dt_ns as f64;
                    self.estimated_hz = if self.estimated_hz == 0.0 {
                        inst_hz
                    } else {
                        0.95 * self.estimated_hz + 0.05 * inst_hz
                    };
                }
            }
            self.last_syn_ns = Some(ts_ns);
        }
    }

    fn to_status_dto(&self) -> ActiveDeviceStatus {
        let info = self.evdev.info();
        ActiveDeviceStatus {
            path: info.path.display().to_string(),
            name: info.name.clone(),
            vid_pid: info.vid_pid(),
            profile_name: self.profile_name.clone(),
            rotation_deg: self.rotation_deg,
            polar_enabled: self.polar_enabled,
            estimated_hz: self.estimated_hz,
            frames_processed: self.frames_processed,
        }
    }
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let cli = Cli::parse();

    if cli.list {
        let mice = discover_mice();
        if mice.is_empty() {
            println!("No readable mouse devices found under /dev/input/event*.");
            println!(
                "Tip: ensure your user is in the `input` group (`sudo usermod -aG input $USER`)."
            );
        } else {
            for m in mice {
                println!("{}  [{}]  {}", m.path.display(), m.vid_pid(), m.name);
            }
        }
        return ExitCode::SUCCESS;
    }

    match run_daemon(&cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            error!("{err}");
            ExitCode::FAILURE
        }
    }
}

fn matches_selector(info: &DeviceInfo, selector: Option<&str>) -> bool {
    let Some(sel) = selector else {
        return true;
    };
    if Path::new(sel) == info.path.as_path() {
        return true;
    }
    let needle = sel.to_ascii_lowercase();
    info.vid_pid().eq_ignore_ascii_case(&needle) || info.name.to_ascii_lowercase().contains(&needle)
}

fn attach_matching_devices(
    sessions: &mut Vec<DeviceSession>,
    profiles: &ProfileSet,
    selector: Option<&str>,
    bypass: bool,
) {
    let candidates = discover_mice();
    for info in candidates {
        if !matches_selector(&info, selector) {
            continue;
        }
        if sessions.iter().any(|s| s.evdev.info().path == info.path) {
            continue;
        }
        match DeviceSession::attach(&info, profiles, bypass) {
            Ok(sess) => sessions.push(sess),
            Err(err) => warn!(device = %info.path.display(), "skipping mouse: {err}"),
        }
    }
}

fn try_attach_path(
    path: &Path,
    sessions: &mut Vec<DeviceSession>,
    profiles: &ProfileSet,
    selector: Option<&str>,
    bypass: bool,
) {
    if sessions.iter().any(|s| s.evdev.info().path == path) {
        return;
    }
    // Wait briefly for udev node permissions on hotplug add.
    std::thread::sleep(Duration::from_millis(50));
    let Ok(info) = probe_device(path) else {
        return;
    };
    if !info.caps.is_physical_mouse(&info.name) || !matches_selector(&info, selector) {
        return;
    }
    match DeviceSession::attach(&info, profiles, bypass) {
        Ok(sess) => sessions.push(sess),
        Err(err) => warn!(device = %path.display(), "hotplug attach failed: {err}"),
    }
}

struct SignalFlags {
    stop: Arc<AtomicBool>,
    reload: Arc<AtomicBool>,
    toggle_bypass: Arc<AtomicBool>,
}

fn register_signals() -> Result<SignalFlags, String> {
    let stop = Arc::new(AtomicBool::new(false));
    let reload = Arc::new(AtomicBool::new(false));
    let toggle_bypass = Arc::new(AtomicBool::new(false));

    flag::register(SIGINT, Arc::clone(&stop)).map_err(|e| e.to_string())?;
    flag::register(SIGTERM, Arc::clone(&stop)).map_err(|e| e.to_string())?;
    flag::register(SIGHUP, Arc::clone(&reload)).map_err(|e| e.to_string())?;
    flag::register(SIGUSR1, Arc::clone(&toggle_bypass)).map_err(|e| e.to_string())?;
    Ok(SignalFlags {
        stop,
        reload,
        toggle_bypass,
    })
}

fn run_daemon(cli: &Cli) -> Result<(), String> {
    install_panic_ungrab_hook();

    let mut profiles = ProfileSet::load(cli.profile.as_deref())?;
    let socket_path = cli.socket.clone().unwrap_or_else(default_socket_path);
    let ipc = IpcServer::bind(&socket_path)?;
    let uevent = match UeventMonitor::open() {
        Ok(mon) => Some(mon),
        Err(err) => {
            warn!("netlink uevent monitor unavailable ({err}); using periodic device scan");
            None
        }
    };

    let signals = register_signals()?;
    let stop_flag = signals.stop;
    let reload_flag = signals.reload;
    let toggle_bypass_flag = signals.toggle_bypass;

    let mut global_bypass = cli.bypass;
    let mut sessions: Vec<DeviceSession> = Vec::new();
    attach_matching_devices(
        &mut sessions,
        &profiles,
        cli.device.as_deref(),
        global_bypass,
    );

    if sessions.is_empty() {
        warn!("no matching mouse attached yet; waiting for hotplug...");
    }

    let started = Instant::now();
    let deadline = cli
        .test_seconds
        .map(|secs| started + Duration::from_secs(secs));
    if let Some(secs) = cli.test_seconds {
        info!("bounded test mode active: auto-exiting in {secs}s");
    }

    let mut last_rescan = Instant::now();
    let mut in_buf = [RawInputEvent::default(); 64];
    let mut out_buf = [RawInputEvent::default(); FRAME_OUT_CAPACITY];
    let mut poll_fds: Vec<libc::pollfd> = Vec::with_capacity(18);

    while !stop_flag.load(Ordering::Relaxed) {
        if let Some(end) = deadline {
            if Instant::now() >= end {
                info!("test timeout reached; releasing all grabs");
                break;
            }
        }

        if reload_flag.swap(false, Ordering::AcqRel) {
            reload_profiles(cli.profile.as_deref(), &mut profiles, &mut sessions);
        }

        if toggle_bypass_flag.swap(false, Ordering::AcqRel) {
            let next = !global_bypass;
            set_global_bypass(&mut global_bypass, next, &mut sessions);
        }

        // Periodic fallback scan when netlink uevent isn't active or no mice are attached yet.
        if (uevent.is_none() || sessions.is_empty())
            && last_rescan.elapsed() >= Duration::from_secs(3)
        {
            last_rescan = Instant::now();
            attach_matching_devices(
                &mut sessions,
                &profiles,
                cli.device.as_deref(),
                global_bypass,
            );
        }

        let Some((ipc_idx, uevent_idx)) =
            poll_all_fds(&mut poll_fds, &sessions, &ipc, uevent.as_ref())?
        else {
            continue;
        };

        drain_device_sessions(&mut sessions, &poll_fds, &mut in_buf, &mut out_buf);

        if (poll_fds[ipc_idx].revents & libc::POLLIN) != 0 {
            while let Some((stream, req)) = ipc.try_accept() {
                let resp = handle_ipc_request(
                    &req,
                    cli.profile.as_deref(),
                    &mut profiles,
                    &mut sessions,
                    &mut global_bypass,
                    started.elapsed().as_secs(),
                    &stop_flag,
                );
                IpcServer::send_response(stream, &resp);
            }
        }

        if let (Some(mon), Some(u_idx)) = (&uevent, uevent_idx) {
            if (poll_fds[u_idx].revents & libc::POLLIN) != 0 {
                process_uevents(
                    mon,
                    &mut sessions,
                    &profiles,
                    cli.device.as_deref(),
                    global_bypass,
                );
            }
        }
    }

    for sess in &mut sessions {
        sess.evdev.ungrab();
    }
    info!("polarhidd exited cleanly; all physical devices ungrabbed");
    Ok(())
}

fn poll_all_fds(
    poll_fds: &mut Vec<libc::pollfd>,
    sessions: &[DeviceSession],
    ipc: &IpcServer,
    uevent: Option<&UeventMonitor>,
) -> Result<Option<(usize, Option<usize>)>, String> {
    poll_fds.clear();
    for sess in sessions {
        poll_fds.push(libc::pollfd {
            fd: sess.evdev.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
    }
    let ipc_idx = poll_fds.len();
    poll_fds.push(libc::pollfd {
        fd: ipc.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    });
    let uevent_idx = uevent.map(|mon| {
        let idx = poll_fds.len();
        poll_fds.push(libc::pollfd {
            fd: mon.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
        idx
    });

    #[allow(unsafe_code)]
    let rc = unsafe {
        // SAFETY: `poll_fds` is a valid contiguous slice of `libc::pollfd`.
        libc::poll(poll_fds.as_mut_ptr(), poll_fds.len() as libc::nfds_t, 100)
    };
    if rc < 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINTR) {
            return Ok(None);
        }
        return Err(format!("poll error: {err}"));
    }
    if rc == 0 {
        return Ok(None);
    }
    Ok(Some((ipc_idx, uevent_idx)))
}

fn drain_device_sessions(
    sessions: &mut Vec<DeviceSession>,
    poll_fds: &[libc::pollfd],
    in_buf: &mut [RawInputEvent; 64],
    out_buf: &mut [RawInputEvent; FRAME_OUT_CAPACITY],
) {
    let mut detach_indices = Vec::new();
    for (idx, sess) in sessions.iter_mut().enumerate() {
        let rev = poll_fds[idx].revents;
        if (rev & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
            detach_indices.push(idx);
            continue;
        }
        if (rev & libc::POLLIN) == 0 {
            continue;
        }
        loop {
            match sess.evdev.read_events(in_buf) {
                Ok(0) => break,
                Ok(n) => {
                    for &ev in &in_buf[..n] {
                        sess.update_telemetry(ev);
                        let out_n = sess.batcher.push_event(ev, &mut sess.filter, out_buf);
                        if out_n > 0 {
                            if let Err(err) = sess.uinput.write_events(&out_buf[..out_n]) {
                                warn!(
                                    device = %sess.evdev.info().path.display(),
                                    "uinput write failed: {err}"
                                );
                                detach_indices.push(idx);
                                break;
                            }
                        }
                    }
                }
                Err(InputError::Disconnected(_)) => {
                    detach_indices.push(idx);
                    break;
                }
                Err(err) => {
                    warn!(
                        device = %sess.evdev.info().path.display(),
                        "read error: {err}"
                    );
                    detach_indices.push(idx);
                    break;
                }
            }
        }
    }
    for idx in detach_indices.into_iter().rev() {
        let removed = sessions.swap_remove(idx);
        info!(
            device = %removed.evdev.info().path.display(),
            name = %removed.evdev.info().name,
            "detached mouse session"
        );
    }
}

fn process_uevents(
    mon: &UeventMonitor,
    sessions: &mut Vec<DeviceSession>,
    profiles: &ProfileSet,
    selector: Option<&str>,
    global_bypass: bool,
) {
    while let Some(ev) = mon.try_read_event() {
        match ev {
            HotplugEvent::Add(path) => {
                try_attach_path(&path, sessions, profiles, selector, global_bypass);
            }
            HotplugEvent::Remove(path) => {
                if let Some(pos) = sessions.iter().position(|s| s.evdev.info().path == path) {
                    let removed = sessions.swap_remove(pos);
                    info!(
                        device = %removed.evdev.info().path.display(),
                        "hotplug removed mouse session"
                    );
                }
            }
        }
    }
}

fn reload_profiles(
    explicit: Option<&Path>,
    profiles: &mut ProfileSet,
    sessions: &mut [DeviceSession],
) {
    match ProfileSet::load(explicit) {
        Ok(next) => {
            *profiles = next;
            for sess in sessions.iter_mut() {
                sess.apply_profiles(profiles);
            }
            info!(
                config_dir = %profiles.config_dir.display(),
                overrides = profiles.device_profiles.len(),
                "reloaded profiles"
            );
        }
        Err(err) => warn!("failed to reload profiles: {err}"),
    }
}

fn set_global_bypass(global_bypass: &mut bool, enabled: bool, sessions: &mut [DeviceSession]) {
    *global_bypass = enabled;
    for sess in sessions {
        sess.batcher.set_bypass(enabled, &mut sess.filter);
    }
    info!(bypass = enabled, "updated bypass state");
}

fn handle_ipc_request(
    req: &IpcRequest,
    explicit_profile: Option<&Path>,
    profiles: &mut ProfileSet,
    sessions: &mut [DeviceSession],
    global_bypass: &mut bool,
    uptime_secs: u64,
    stop_flag: &AtomicBool,
) -> IpcResponse {
    match req {
        IpcRequest::Status => IpcResponse::Status(DaemonStatus {
            pid: std::process::id(),
            uptime_secs,
            bypass: *global_bypass,
            config_dir: profiles.config_dir.display().to_string(),
            active_devices: sessions.iter().map(DeviceSession::to_status_dto).collect(),
        }),
        IpcRequest::SetBypass { enabled } => {
            let next = enabled.unwrap_or(!*global_bypass);
            set_global_bypass(global_bypass, next, sessions);
            IpcResponse::Ok {
                message: format!("bypass={next}"),
            }
        }
        IpcRequest::Reload => match ProfileSet::load(explicit_profile) {
            Ok(next) => {
                *profiles = next;
                for sess in sessions.iter_mut() {
                    sess.apply_profiles(profiles);
                }
                IpcResponse::Ok {
                    message: format!(
                        "reloaded {} device override(s)",
                        profiles.device_profiles.len()
                    ),
                }
            }
            Err(err) => IpcResponse::Error { message: err },
        },
        IpcRequest::Devices => {
            let discovered = discover_mice();
            let devices = discovered
                .into_iter()
                .map(|d| {
                    let vp = d.vid_pid();
                    let attached = sessions.iter().any(|s| s.evdev.info().path == d.path);
                    let prof = profiles.resolve_for_device(&d.name, Some(&vp));
                    DiscoveredDeviceDto {
                        path: d.path.display().to_string(),
                        name: d.name,
                        vid_pid: vp,
                        attached,
                        profile_name: prof.meta.name.clone(),
                    }
                })
                .collect();
            IpcResponse::Devices { devices }
        }
        IpcRequest::Stop => {
            stop_flag.store(true, Ordering::Release);
            IpcResponse::Ok {
                message: "stopping polarhidd".to_owned(),
            }
        }
    }
}
