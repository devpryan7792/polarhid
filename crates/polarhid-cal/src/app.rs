//! Interactive `winit` + `softbuffer` desktop application for `polarhid-cal`.

use crate::canvas::render_frame;
use crate::session::{CalConfig, CalSession, Stage, UiAction};
use polarhid_daemon::ipc::{default_socket_path, send_ipc_request, IpcRequest, IpcResponse};
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;
use tiny_skia::Pixmap;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{DeviceEvent, DeviceId, ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{CursorGrabMode, Window, WindowAttributes, WindowId};

/// Output destinations for interactive export.
#[derive(Debug, Clone)]
pub struct ExportTargets {
    /// Target `profile.toml` path.
    pub profile_path: PathBuf,
    /// Directory for `polarhid-report.svg` and `.html`.
    pub report_dir: PathBuf,
    /// Optional raw `TrialRecording` JSON output path.
    pub recording_out: Option<PathBuf>,
}

/// Temporarily enables raw bypass on a running `polarhidd` during calibration,
/// then restores the previous bypass state on `Drop` so we never calibrate twice.
struct DaemonBypassGuard {
    socket: PathBuf,
    restore_bypass_off: bool,
}

impl DaemonBypassGuard {
    fn acquire() -> Self {
        let socket = default_socket_path();
        let mut restore_bypass_off = false;
        if let Ok(IpcResponse::Status(st)) = send_ipc_request(&socket, &IpcRequest::Status) {
            if !st.bypass
                && send_ipc_request(
                    &socket,
                    &IpcRequest::SetBypass {
                        enabled: Some(true),
                    },
                )
                .is_ok()
            {
                restore_bypass_off = true;
            }
        }
        Self {
            socket,
            restore_bypass_off,
        }
    }
}

impl Drop for DaemonBypassGuard {
    fn drop(&mut self) {
        if self.restore_bypass_off {
            let _ = send_ipc_request(
                &self.socket,
                &IpcRequest::SetBypass {
                    enabled: Some(false),
                },
            );
        }
    }
}

struct CalApp {
    session: CalSession,
    targets: ExportTargets,
    fullscreen: bool,
    window: Option<Rc<Window>>,
    surface: Option<softbuffer::Surface<Rc<Window>, Rc<Window>>>,
    pixmap: Option<Pixmap>,
    last_motion: Instant,
    rem_dx: f64,
    rem_dy: f64,
    last_cursor_pos: Option<(f64, f64)>,
    saw_device_motion: bool,
    cursor_locked: bool,
}

impl CalApp {
    fn new(config: CalConfig, targets: ExportTargets, fullscreen: bool) -> Self {
        Self {
            session: CalSession::new(config),
            targets,
            fullscreen,
            window: None,
            surface: None,
            pixmap: None,
            last_motion: Instant::now(),
            rem_dx: 0.0,
            rem_dy: 0.0,
            last_cursor_pos: None,
            saw_device_motion: false,
            cursor_locked: false,
        }
    }

    fn sync_cursor_lock(&mut self) {
        let want_lock = self.session.wants_cursor_lock();
        if want_lock == self.cursor_locked {
            return;
        }
        let Some(win) = &self.window else {
            return;
        };
        if want_lock {
            if win.set_cursor_grab(CursorGrabMode::Locked).is_err() {
                let _ = win.set_cursor_grab(CursorGrabMode::Confined);
            }
            win.set_cursor_visible(false);
        } else {
            let _ = win.set_cursor_grab(CursorGrabMode::None);
            win.set_cursor_visible(true);
        }
        self.cursor_locked = want_lock;
    }

    fn feed_delta(&mut self, delta_x: f64, delta_y: f64) {
        let now = Instant::now();
        let dt_us = now
            .duration_since(self.last_motion)
            .as_micros()
            .min(u128::from(u32::MAX)) as u32;
        self.last_motion = now;

        let tx = delta_x + self.rem_dx;
        let dx = tx.round() as i32;
        self.rem_dx = tx - f64::from(dx);

        let ty = delta_y + self.rem_dy;
        let dy = ty.round() as i32;
        self.rem_dy = ty - f64::from(dy);

        self.session.on_motion(dt_us.max(1), dx, dy);
    }

    fn trigger_export(&mut self) {
        match self.session.export_outputs(
            &self.targets.profile_path,
            &self.targets.report_dir,
            self.targets.recording_out.as_deref(),
        ) {
            Ok(_) => {
                let sock = default_socket_path();
                if send_ipc_request(&sock, &IpcRequest::Reload).is_ok() {
                    self.session.status_banner = format!(
                        "Exported {} & reloaded polarhidd!",
                        self.targets.profile_path.display()
                    );
                }
                self.session.stage = Stage::Results;
            }
            Err(err) => {
                self.session.status_banner = format!("Export error: {err}");
            }
        }
    }

    fn redraw(&mut self) {
        let Some(win) = &self.window else {
            return;
        };
        let size = win.inner_size();
        let Some(w) = NonZeroU32::new(size.width) else {
            return;
        };
        let Some(h) = NonZeroU32::new(size.height) else {
            return;
        };
        let Some(surface) = &mut self.surface else {
            return;
        };
        if surface.resize(w, h).is_err() {
            return;
        }
        let need_new_pixmap = self
            .pixmap
            .as_ref()
            .map_or(true, |pm| pm.width() != w.get() || pm.height() != h.get());
        if need_new_pixmap {
            self.pixmap = Pixmap::new(w.get(), h.get());
        }
        let Some(pixmap) = &mut self.pixmap else {
            return;
        };
        if let Ok(mut buf) = surface.buffer_mut() {
            render_frame(&self.session, pixmap, &mut buf);
            let _ = buf.present();
        }
    }
}

impl ApplicationHandler for CalApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let mut attrs = WindowAttributes::default()
            .with_title("polarhid-cal — Mouse Kinematics & Polar Calibration")
            .with_inner_size(LogicalSize::new(1080, 720));
        if self.fullscreen {
            attrs = attrs.with_fullscreen(Some(winit::window::Fullscreen::Borderless(None)));
        }
        let Ok(win) = event_loop.create_window(attrs) else {
            event_loop.exit();
            return;
        };
        let win = Rc::new(win);
        let Ok(ctx) = softbuffer::Context::new(Rc::clone(&win)) else {
            event_loop.exit();
            return;
        };
        let Ok(surface) = softbuffer::Surface::new(&ctx, Rc::clone(&win)) else {
            event_loop.exit();
            return;
        };
        self.window = Some(win);
        self.surface = Some(surface);
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }

    fn device_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _device_id: DeviceId,
        event: DeviceEvent,
    ) {
        if let DeviceEvent::MouseMotion { delta: (dx, dy) } = event {
            if self.session.wants_cursor_lock() {
                self.saw_device_motion = true;
                self.feed_delta(dx, dy);
                if let Some(win) = &self.window {
                    win.request_redraw();
                }
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::RedrawRequested => {
                self.sync_cursor_lock();
                self.redraw();
            }
            WindowEvent::CursorMoved { position, .. } => {
                if self.session.wants_cursor_lock() && !self.saw_device_motion {
                    if let Some((lx, ly)) = self.last_cursor_pos {
                        self.feed_delta(position.x - lx, position.y - ly);
                    }
                    self.last_cursor_pos = Some((position.x, position.y));
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                } else {
                    self.last_cursor_pos = Some((position.x, position.y));
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                self.session.on_click();
                self.sync_cursor_lock();
                if let Some(win) = &self.window {
                    win.request_redraw();
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                handle_key(self, event_loop, &event.logical_key);
            }
            _ => {}
        }
    }
}

fn handle_key(app: &mut CalApp, event_loop: &ActiveEventLoop, key: &Key) {
    match key {
        Key::Named(NamedKey::Escape) => event_loop.exit(),
        Key::Named(NamedKey::Space | NamedKey::Enter) => {
            app.session.handle_action(UiAction::Primary);
        }
        Key::Named(NamedKey::ArrowUp) => {
            app.session.handle_action(UiAction::IncreaseSmoothing);
        }
        Key::Named(NamedKey::ArrowDown) => {
            app.session.handle_action(UiAction::DecreaseSmoothing);
        }
        Key::Character(ch) => match ch.as_str() {
            "s" | "S" => app.session.handle_action(UiAction::Skip),
            "r" | "R" => app.session.handle_action(UiAction::ToggleRotationOnly),
            "a" | "A" => app.session.handle_action(UiAction::StartBlindAb),
            "e" | "E" => app.trigger_export(),
            "+" | "=" => app.session.handle_action(UiAction::IncreaseSmoothing),
            "-" | "_" => app.session.handle_action(UiAction::DecreaseSmoothing),
            _ => {}
        },
        _ => {}
    }
    app.sync_cursor_lock();
    if let Some(win) = &app.window {
        win.request_redraw();
    }
}

/// Launches the interactive `polarhid-cal` window.
///
/// # Errors
/// Returns an error if the Wayland/X11 event loop cannot be initialized.
pub fn run_interactive(
    config: CalConfig,
    targets: ExportTargets,
    fullscreen: bool,
) -> Result<(), String> {
    let _bypass_guard = DaemonBypassGuard::acquire();
    let event_loop =
        EventLoop::new().map_err(|e| format!("failed to initialize GUI event loop: {e}"))?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let mut app = CalApp::new(config, targets, fullscreen);
    event_loop
        .run_app(&mut app)
        .map_err(|e| format!("GUI loop exited with error: {e}"))
}
