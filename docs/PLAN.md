# `polarhid` — v1.0 Production Phased Execution Plan

Every phase delivers a tightly scoped, independently verified subsystem. We build **one phase at a time** against [SPEC.md](file:///home/pryan/code/polarhid/docs/SPEC.md).

---

## Phase 0 — Workspace, Tooling & CI Skeleton
**Goal:** Establish the Rust Cargo workspace, formatting/lint rules, license, and CI pipeline.

- **Deliverables:**
  - Workspace `Cargo.toml` with `crates/polarhid-core`, `crates/polarhid-daemon`, `crates/polarhid-cal`.
  - `.gitignore`, `LICENSE` (MIT), `rustfmt.toml`, strict Clippy lints (`-D warnings`).
  - `.github/workflows/ci.yml` running `fmt --check`, `clippy`, and `test`.
- **Acceptance Gate:**
  - `cargo check --workspace`, `cargo clippy --workspace -- -D warnings`, and `cargo test --workspace` pass cleanly.

---

## Phase 1 — `polarhid-core`: Math, Transform Engine & Atomic Profile I/O
**Goal:** Build and mathematically prove the spatial transform pipeline and profile configuration layer with zero OS/I/O side effects.

- **Deliverables:**
  - `Profile` schema (`version = 1`), TOML parser/serializer, validation (NaN/Inf rejection, angle & gain bounds), and atomic file write (`tmp` + `fsync` + `rename`).
  - `PolarTransform` (rotation $R(\phi)$ + truncated Fourier gain $g(\theta)$ + clamping).
  - `RemainderAccumulator` (`(rem_x, rem_y)` rounding + idle reset).
  - `PolarFilter` combining transform + accumulator deterministically.
- **Acceptance Gate:**
  - Unit tests covering cardinal/diagonal rotation, clamping, idle reset, and malformed profile errors.
  - `proptest` suites over 10k-packet random streams proving $|\text{rem}| \le 0.5$, exact count conservation, $2\pi$ continuity at $\pm\pi$, and rotation length invariance.

---

## Phase 2 — `polarhid-core`: Kinematics Analyzer, Blind A/B Stats & SVG/HTML Reports
**Goal:** Build the offline calibration, ballistic segmentation, statistical verification, and report generation engine.

- **Deliverables:**
  - `RawSample` / `TrialRecording` JSON serialization for replayable calibration fixtures.
  - `estimate_wrist_tilt` (folded median sweep angle + IQR confidence score).
  - `segment_ballistic_flick` ($1\text{ ms}$ grid resampling, Gaussian smoothing, peak detection, post-peak drop / local minimum endpoint).
  - `fit_polar_gain` (IRLS/Huber-weighted Ridge Fourier regression + `a0 = 1.0` normalization).
  - `evaluate_ab_trials` (paired comparison of `RAW` vs. `CALIBRATED` blocks: ballistic error delta, time-to-target, overshoot rate, bootstrap/t-test confidence).
  - `render_svg_report` and `render_html_report` (dark-mode polar radar plot, wrist-sweep before/after trajectories, and A/B metrics).
- **Acceptance Gate:**
  - Synthetic trial generator tests recovering known tilt (`+4.5°`) and anisotropic directional bias under injected micro-corrections and outlier misclicks.
  - Determinism & validity checks on generated SVG and HTML outputs.

---

## Phase 3 — `polarhid-daemon` (`polarhidd`): Zero-Alloc `evdev` → `uinput` Engine & Safety
**Goal:** Build the real-time sub-compositor input filter with `EV_SYN` frame batching, `uinput` mirroring, and zero-lockout safety guarantees.

- **Deliverables:**
  - `FrameBatcher` state machine using a fixed-size stack buffer (zero heap allocations per frame), handling `REL_X`/`REL_Y`, buttons, hi-res wheels, `MSC_SCAN`, and `SYN_DROPPED`.
  - `uinput` virtual pointer mirroring capabilities of source device (`"polarhid virtual mouse"`).
  - Safety guards: RAII `UngrabGuard`, `SIGINT`/`SIGTERM` handlers, panic-hook ungrab, self-loop device rejection, `--test-seconds N` auto-exit.
  - `SIGHUP` config reload + `SIGUSR1` live bypass toggle.
- **Acceptance Gate:**
  - Deterministic state-machine tests over synthetic `evdev` event sequences.
  - Live bounded smoke test on Arch (`--test-seconds 5`) verifying grab, transform, passthrough buttons/scroll, and clean ungrab.

---

## Phase 4 — `polarhidd` Hotplug, Multi-Device Profiles & `polarhid` Control CLI
**Goal:** Elevate the daemon from a single-device CLI process into a resilient, daily-drivable system service with `udev` hotplug and IPC.

- **Deliverables:**
  - `udev` hotplug monitor automatically attaching/detaching mice across USB plug/unplug, wireless dongle sleep/wake, and matching per-device `VID:PID` / name profiles.
  - Unix domain socket IPC server (`$XDG_RUNTIME_DIR/polarhid.sock`) reporting live device list, measured polling rate (Hz), throughput, active profile, and bypass control.
  - `polarhid` CLI (`status`, `bypass on|off|toggle`, `reload`, `devices`, `profile list|validate`, `doctor`).
  - `polarhid doctor` pre-flight check (kernel version, `/dev/uinput`, `input` group, `udev` rule, display server, active mice).
- **Acceptance Gate:**
  - Integration tests for multi-device profile matching and IPC request/response roundtrips.
  - `polarhid doctor` and `polarhid status` verified on local Arch host.

---

## Phase 5 — `polarhid-cal`: Full Interactive Calibrator, Curve Inspector & Blind A/B UI
**Goal:** Deliver the polished, responsive native 2D calibrator ("Monkeytype for mouse kinematics") that works zero-setup without the daemon and drives real calibration end-to-end.

- **Deliverables:**
  - Interactive SDL2/SDL3 (or `winit`+`softbuffer`) fullscreen/windowed app with 4 clean flows:
    1. **Wrist-Tilt Sweep Test** with live swept path & detected tilt angle.
    2. **Polar Flick Calibration** (8/16 angles, multi-radius, automatic slow-drag/outlier rejection).
    3. **Live Curve Inspector** (polar radar plot preview, regularization $\lambda$ tuning, rotation-only vs. full polar toggle).
    4. **Controlled Blind A/B Verification** (hidden ON/OFF randomized blocks with live statistical verdict).
  - Dual capture backend: zero-privilege relative pointer capture + optional read-only `evdev` raw-count tap.
  - 1-keypress atomic save to `~/.config/polarhid/profile.toml` + `polarhid-report.svg` + `polarhid-report.html` (and optional `SIGHUP`/IPC reload trigger).
  - Headless `--analyze <recording.json>` CLI mode for batch/CI re-analysis.
- **Acceptance Gate:**
  - Headless `--analyze` integration test against fixture recordings.
  - Interactive end-to-end walkthrough on Arch Wayland: run sweep + flicks + blind A/B -> export SVG/HTML/TOML -> live-reload `polarhidd`.

---

## Phase 6 — Packaging, Latency Benchmarks & Hacker News Launch Readiness
**Goal:** Package `polarhid` cleanly for any Linux/Arch user to install, prove sub-microsecond hot-path latency, and write a standout README.

- **Deliverables:**
  - Packaging assets: `packaging/udev/99-polarhid.rules`, `packaging/systemd/polarhidd.service`, `install.sh` / `Makefile`, and Arch `PKGBUILD`.
  - Criterion microbenchmarks verifying per-frame transform latency ($< 1\,\mu\text{s}$ per `EV_SYN` frame) + polling-rate stress simulation (1000Hz–8000Hz).
  - Flagship `README.md`:
    - Crisp problem framing (universal wrist-tilt + directional kinematics + blind A/B proof).
    - Embedded sample `polarhid-report.svg` visual + system architecture diagram.
    - Copy-pasteable quickstart (run analyzer with zero setup -> install daemon cleanly via `udev` + `systemd --user`).
    - Transparent engineering trade-offs section (`EV_SYN` batching, compositor accel vs. raw input, muscle memory, why `evdev`+`uinput` before `HID-BPF`).
- **Acceptance Gate:**
  - Clean `cargo test --workspace`, `cargo clippy --workspace -- -D warnings`, benchmark numbers recorded, packaging scripts linted, and complete end-to-end install/run verification.

---

## Phase 7 — Post-v1.0 / Optional Stretch: `HID-BPF` Kernel Backend
- Implement an optional `libbpf` / eBPF `hid_device_event` filter behind a shared backend trait for zero-copy USB mouse filtering on Linux $\ge 6.3$ (using Q16.16 fixed-point rotation + polar LUT generated from `profile.toml`).
