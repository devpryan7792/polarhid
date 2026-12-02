# `polarhid` — v1.0 Production Engineering & Mathematical Specification

> **Tagline:** Hardware-agnostic mouse kinematics analyzer, wrist-tilt calibrator, and sub-compositor polar sensitivity filter for Linux.

---

## 1. Product Vision & Positioning

Commercial peripherals (e.g., Corsair PureVector) lock **directional sensitivity calibration** behind proprietary Windows drivers and specific $150+ mice. Existing Linux input tools (`leetmouse`, `yeetmouse`) handle speed-based acceleration curves, leaving **spatial anisotropy**, **wrist-tilt compensation**, and **automated human-kinematic calibration** unaddressed.

`polarhid` is a complete, daily-drivable Linux toolset—not a minimal prototype—designed for both **everyday desktop users** and **competitive gamers** across Wayland, X11, and Proton:

1. **Universal Desktop Utility — Wrist-Tilt (Sensor Rotation) Calibration:**
   Natural wrist sweeps arc off-axis by ~2°–8° relative to the physical sensor axis. Measuring and compensating this angle makes horizontal pointer motion flat and predictable in everyday desktop use.
2. **Directional Aim Diagnostics & Polar Gain Filter:**
   Separates initial ballistic flicks from post-flick micro-corrections, quantifies directional undershoot/overshoot across angles, fits a smooth $2\pi$-periodic gain curve $g(\theta)$, and enforces it below the compositor.
3. **Scientific Blind A/B Validation ("Prove It, Don't Guess"):**
   Includes a randomized, hidden-state ON/OFF verification test comparing calibrated vs. raw performance with paired statistics—eliminating placebo and rhythm bias.
4. **Zero-Privilege Diagnostics ("Monkeytype for Mouse Kinematics"):**
   Users can run the full analyzer and export rich SVG/HTML polar radar reports without installing a daemon or touching root/udev rules.

### Scope Boundaries (v1.0)
- **Deterministic static spatial transform:** `polarhid` applies a time-invariant transform $f(\Delta x, \Delta y)$ from the user's saved profile (never dynamic target-tracking or aim-assist).
- **Universal device support first:** `evdev` + `uinput` runs across USB, 2.4GHz dongles, Bluetooth mice, and trackballs on any modern Linux kernel. An optional `HID-BPF` backend slots behind the same profile/transform contract as an experimental/post-1.0 accelerator.

---

## 2. System Architecture

`polarhid` is a three-crate Rust workspace producing two cohesive user-facing binaries (`polarhid` CLI + `polarhidd` daemon, plus `polarhid-cal` GUI/analyzer—or unified subcommands):

```
polarhid/
├── crates/
│   ├── polarhid-core/      # Pure math, transforms, calibration fitting, A/B stats, profile I/O, SVG/HTML reports
│   ├── polarhid-daemon/    # `polarhidd`: udev hotplug, evdev -> EV_SYN zero-alloc transform -> uinput, Unix IPC
│   └── polarhid-cal/       # `polarhid-cal`: interactive 2D calibrator, A/B validator, `polarhid` CLI & `doctor`
├── packaging/
│   ├── udev/99-polarhid.rules
│   ├── systemd/polarhidd.service
│   └── arch/PKGBUILD
├── .github/workflows/ci.yml
└── docs/
    ├── SPEC.md
    └── PLAN.md
```

### Production Architecture Invariants
1. **Strict I/O Isolation:** `polarhid-core` performs zero syscalls, zero `evdev` I/O, and zero GUI operations. Every mathematical transform, remainder accumulator, curve fit, statistical test, and report renderer is deterministically unit- and property-tested.
2. **Zero-Allocation Hot Path:** `polarhidd`'s per-event `EV_SYN` processing loop performs zero heap allocations, zero blocking I/O, and zero locks on the fast path.
3. **Hotplug & Sleep/Wake Resilience:** Devices added, removed, or re-enumerated after wireless sleep/resume are tracked via `udev` without restarting the daemon.
4. **Zero-Lockout Safety:** Grabbing `/dev/input/eventX` with `EVIOCGRAB` must always unwind cleanly on exit, signal, panic, or watchdog expiry.

---

## 3. Mathematical Specification (`polarhid-core`)

### 3.1 Coordinate Convention
- Relative mouse deltas follow standard Linux `evdev` / screen coordinates:
  - `+dx`: right, `-dx`: left
  - `+dy`: down, `-dy`: up
- Polar angle in screen space:
  $$\theta = \operatorname{atan2}(dy, dx) \in [-\pi, \pi]$$
  where $0$ is right, $+\pi/2$ is down, $-\pi/2$ is up, $\pm\pi$ is left.

### 3.2 Spatial Transform Pipeline
For each non-zero atomic motion vector $\mathbf{v} = (dx, dy)^T$:

1. **Sensor Rotation (Wrist-Tilt Correction $\phi$):**
   $$\mathbf{v}_{\text{rot}} = \begin{pmatrix} \cos\phi & -\sin\phi \\ \sin\phi & \cos\phi \end{pmatrix} \begin{pmatrix} dx \\ dy \end{pmatrix}$$
   - $\phi \in [-45^\circ, +45^\circ]$ (hard-clamped during validation; typical $\pm 15^\circ$).
   - Magnitude invariance: $\|\mathbf{v}_{\text{rot}}\|_2 = \|\mathbf{v}\|_2$.

2. **Smooth Periodic Polar Gain $g(\theta)$:**
   Let $\theta = \operatorname{atan2}(v_{\text{rot}, y}, v_{\text{rot}, x})$.
   Gain is represented as a truncated Fourier series of order $K$ (default $K = 3$, 7 coefficients):
   $$g_{\text{raw}}(\theta) = a_0 + \sum_{k=1}^{K} \left(a_k \cos(k\theta) + b_k \sin(k\theta)\right)$$
   $$g(\theta) = \operatorname{clamp}(g_{\text{raw}}(\theta),\ g_{\min},\ g_{\max})$$
   Default bounds: $g_{\min} = 0.50$, $g_{\max} = 2.00$.

   - **Guaranteed $C^\infty$ continuity & $2\pi$-periodicity:** zero kinks when crossing $\pm\pi$ or sector boundaries.
   - **Optional mean-sensitivity preservation:** setting $a_0 = 1.0$ ensures $\frac{1}{2\pi}\int_{-\pi}^{\pi} g_{\text{raw}}(\theta)\,d\theta = 1.0$.

   Output vector:
   $$\mathbf{v}_{\text{out}} = g(\theta) \cdot \mathbf{v}_{\text{rot}}$$

### 3.3 Sub-Count Remainder Accumulator
State: `(rem_x: f64, rem_y: f64)`, initialized to `(0.0, 0.0)`.

For each transformed vector `(vx, vy)`:
```text
target_x = vx + rem_x
out_x    = target_x.round() as i32
rem_x    = target_x - (out_x as f64)
```
(Same for `y`.)

**Invariants (verified via property tests):**
- **Remainder Bound:** $|\text{rem}_x| \le 0.5$ and $|\text{rem}_y| \le 0.5$ after every step.
- **Exact Count Conservation:** Over any sequence of $N$ packets:
  $$\sum_{i=1}^{N} \text{out}_{x,i} + \text{rem}_{x,N} = \sum_{i=1}^{N} v_{x,i}$$
- **Idle Reset:** If `idle_reset_ms` (default `250 ms`) elapses without motion, `(rem_x, rem_y)` resets to `(0.0, 0.0)`.

---

## 4. Calibration, Kinematics & A/B Validation Specification

### 4.1 Raw Sample Recording Format
```rust
pub struct RawSample {
    pub dt_us: u32,
    pub dx: i32,
    pub dy: i32,
}
```
Trial recordings serialize cleanly to JSON for offline replay, regression tests, and `--analyze` CLI inspection.

### 4.2 Stage 1 — Wrist-Tilt Sweep Test
- User performs $M = 12$ natural horizontal sweeps (alternating left/right) across an open band without steering vertically.
- Reject sweeps under minimum distance/duration thresholds.
- Fold leftward vectors ($\Delta X < 0 \implies (-\Delta X, -\Delta Y)$), compute $\phi_i = \operatorname{atan2}(\Delta Y_i, \Delta X_i)$.
- Estimate $\hat{\phi} = -\operatorname{median}(\phi_i)$ and report IQR consistency + quality rating.

### 4.3 Stage 2 — Ballistic Flick Segmentation & Polar Gain Fitting
- Targets spawn center-outward across 8 or 16 directions at randomized radii (with automatic fatigue/pause handling and outlier retry).
- **Ballistic segmentation:**
  1. Reconstruct cumulative trajectory $\mathbf{p}(t)$ from movement onset to click.
  2. Resample speed to $1\text{ ms}$ grid and apply Gaussian smoothing ($\sigma = 8\text{ ms}$).
  3. Find peak speed $s_{\text{peak}}$ at $t_{\text{peak}}$ (reject slow drags below $s_{\min}$).
  4. Scan forward from $t_{\text{peak}}$ to first local speed minimum or $s(t) \le \alpha \cdot s_{\text{peak}}$ ($\alpha = 0.15$) -> ballistic end time $t_{\text{ball}}$.
  5. Compute **projected radial ratio**:
     $$\rho_i = \frac{\mathbf{p}(t_{\text{ball}}) \cdot \hat{\mathbf{u}}_{\text{target}}}{R_{\text{target}}}, \qquad y_i = \operatorname{clamp}(1.0 / \rho_i,\ g_{\min},\ g_{\max})$$
- **Robust Ridge Fourier Fit:**
  Solve $(X^T W X + \lambda I)\mathbf{c} = X^T W \mathbf{y}$ using Huber/IRLS outlier weights so misclicks cannot skew the curve, with configurable regularization slider $\lambda$ in the live UI.

### 4.4 Stage 3 — Controlled Blind A/B Validation
- Runs 24–32 randomized center-outward flick trials interleaved in balanced, hidden blocks (`RAW` vs. `CALIBRATED`), applying the candidate `PolarFilter` internally to the cursor feedback during `CALIBRATED` blocks without telling the user which block is active.
- Computes paired metrics:
  - Mean absolute ballistic error ($|1 - \rho|$) delta
  - Time-to-target (ms) delta
  - Overshoot rate delta
  - Paired statistical significance (paired t-test / bootstrap CI) and clear verdict (`Improved`, `Neutral`, `Needs Recalibration`).

### 4.5 Diagnostics Reports (SVG & Interactive HTML)
`polarhid-core` deterministically renders:
- **`polarhid-report.svg`**: dark-mode publication-grade polar radar plot + horizontal sweep before/after trajectories + metrics card (embeddable directly in README/GitHub/HN).
- **`polarhid-report.html`**: self-contained zero-dependency HTML summary with full per-angle breakdown, A/B verdict, and interactive inspection.

---

## 5. Configuration & Profile Schema (`~/.config/polarhid/profiles/*.toml`)

Supports a default profile (`~/.config/polarhid/profile.toml`) plus optional per-device profiles matched by `VID:PID` or device name glob:

```toml
version = 1

[meta]
name = "default"
device_match = ""                # Substring or "VID:PID" (e.g. "046d:c094")
preserve_mean_sensitivity = true

[rotation]
enabled = true
angle_deg = -3.85

[polar_gain]
enabled = true
min_gain = 0.50
max_gain = 2.00
a0 = 1.0000
harmonics = [
  { k = 1, a = 0.0120, b = -0.0240 },
  { k = 2, a = 0.0310, b =  0.0085 },
  { k = 3, a = -0.0040, b = 0.0020 },
]

[daemon]
idle_reset_ms = 250
```

All config saves use **atomic write** (`write tmp` -> `fsync` -> `rename`) so `SIGHUP` / `inotify` reloads never observe partial writes.

---

## 6. Daemon, Hotplug & Control Plane (`polarhidd` + `polarhid`)

### 6.1 `EV_SYN` Frame Batching & Zero-Alloc Loop
- Fixed-size stack buffer (`[InputEvent; 64]`) per frame handles non-motion events (`EV_KEY`, `REL_WHEEL`, `REL_HWHEEL`, `REL_WHEEL_HI_RES`, `MSC_SCAN`) without heap allocation.
- `REL_X` and `REL_Y` are accumulated across the frame and transformed **once** upon `EV_SYN / SYN_REPORT`.
- `SYN_DROPPED` resets frame deltas and remainder accumulators cleanly.

### 6.2 `udev` Hotplug & Multi-Device Manager
- Discovers physical pointer devices (`ID_INPUT_MOUSE=1` or relative X/Y + mouse buttons), explicitly ignoring virtual `"polarhid*"` devices to prevent grab loops.
- Watches `udev` add/remove events so plugging in a mouse, switching wireless modes, or waking from suspend attaches/detaches automatically.
- Matches each physical device against configured per-device profiles (falling back to `profile.toml`).

### 6.3 Unix Socket IPC & `polarhid` CLI
Socket at `$XDG_RUNTIME_DIR/polarhid.sock`:
- `polarhid status` — connected mice, active profile, rotation/gain bounds, polling rate (Hz), throughput, bypass state.
- `polarhid bypass <on|off|toggle>` — instant zero-drop A/B toggle (also triggered via `SIGUSR1`).
- `polarhid reload` — atomic profile reload (also triggered via `SIGHUP`).
- `polarhid devices` — list input devices, `VID:PID`, and measured capabilities.
- `polarhid doctor` — checks kernel version, `/dev/uinput` access, `input` group membership, `udev` rule, display server, and conflicting grabs.

### 6.4 Safety & Anti-Lockout Guarantees
1. **RAII `UngrabGuard`:** releases `EVIOCGRAB` on drop.
2. **Signal & Panic Hooks:** `SIGINT`, `SIGTERM`, and panic hook release all grabbed fds before exit.
3. **Self-Loop Filter:** hard-rejects any device named `"polarhid*"`.
4. **`--test-seconds N`:** bounded test mode that guarantees automatic ungrab and exit after `N` seconds.
5. **No Root Required:** ships `99-polarhid.rules` (`KERNEL=="uinput", GROUP="input", MODE="0660"`) and `systemd --user` unit.
