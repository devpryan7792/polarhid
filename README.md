# polarhid

Hardware-agnostic mouse kinematics analyzer that diagnoses your wrist tilt and directional aim bias, generates ready-to-paste compositor/game configs with **zero background daemon**, and ships an optional sub-compositor polar filter.

[![CI](https://github.com/devpryan7792/polarhid/actions/workflows/ci.yml/badge.svg)](https://github.com/devpryan7792/polarhid/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

![polarhid kinematics report](docs/sample-report.svg)

---

## Why `polarhid` exists

Commercial peripherals like Corsair's Sabre V3 Pro (PureVector) lock directional aim diagnostics behind proprietary Windows software and $150+ mice. Most Linux users don't want another privileged background daemon constantly grabbing `/dev/input/event*` either.

`polarhid` works **daemon-free by default**:

1. **60-Second Kinematics Diagnostic (`polarhid-cal`):** Measures natural wrist swipe tilt, separates initial ballistic flicks from post-flick micro-corrections, and fits a smooth $C^\infty$ polar gain curve $g(\theta)$.
2. **Controlled Blind A/B Proof:** Hides `RAW` vs. `CALIBRATED` trial blocks and reports a 95% bootstrap confidence interval on accuracy and time-to-target so you know whether compensation actually helps before changing anything.
3. **Zero-Daemon Config Export:** Generates `polarhid-report.svg`, `polarhid-report.html`, and copy-pasteable configs for **Hyprland** (`rotation`), **Sway** (`rotation_angle`), **X11** (`Coordinate Transformation Matrix`), and **in-game Vertical/Horizontal sensitivity ratios** (`m_pitch` / Y-sens).
4. **Optional Full-360° Daemon (`polarhidd`):** Only if you want continuous angle-dependent scaling $g(\theta)$ below Wayland/Proton, enable the `evdev` → `uinput` daemon.

---

## Quickstart (Zero Daemon, Zero Root)

```bash
git clone https://github.com/devpryan7792/polarhid.git
cd polarhid
cargo build --release -p polarhid-cal
./target/release/polarhid-cal
```

Only `cargo` (Rust $\ge 1.80$) is required—binaries link solely against `glibc`/`libm` with zero external C library dependencies (`libevdev`, `libudev`, or `SDL2` are not needed).

Or test the analyzer headlessly on a synthetic recording in two commands:

```bash
./target/release/polarhid-cal --generate-demo /tmp/demo.json
./target/release/polarhid-cal --analyze /tmp/demo.json --report-dir /tmp/report
# polarhid-cal analysis complete
#   rotation:        -3.95 deg
#   anisotropy:      1.279x
#   mean |1 - rho|:  7.3% (32 flicks, 0 rejected)
#   blind A/B:       IMPROVED (95% CI > 0) | error +10.94% pts | time +0.0 ms
#   no-daemon tips:  Hyprland rotation=356 | Sway rotation_angle=356.05 | V/H ratio=0.79x
#   game advice:     Set Vertical/Horizontal sensitivity ratio (or Source/CS2 `m_pitch` scale) to 0.79x (H=1.12x, V=0.88x).
#   profile saved:   /home/pryan/.config/polarhid/profile.toml
#   svg report:      /tmp/report/polarhid-report.svg
#   html report:     /tmp/report/polarhid-report.html
```

---

## Using the Output Without a Daemon

Open `polarhid-report.html` after calibration and paste the section matching your setup:

- **Hyprland (`~/.config/hypr/hyprland.conf`)** — uses `libinput`'s built-in clockwise integer rotation (`0..359`):
  ```ini
  device {
      name = <your-mouse-from-hyprctl-devices>
      accel_profile = flat
      rotation = 356
  }
  ```
- **Sway (`~/.config/sway/config`)** — uses `libinput`'s floating-point `rotation_angle`:
  ```sway
  input type:pointer {
      accel_profile flat
      rotation_angle 356.05
  }
  ```
- **X11 (`xinput`)** — combines rotation and horizontal/vertical ratio natively via `Coordinate Transformation Matrix`.
- **FPS Games / Aim Trainers** — apply the reported Vertical/Horizontal ratio directly in game settings (e.g., `m_pitch` or separate X/Y sensitivity).

---

## Optional: Full 360° Sub-Compositor Filter (`polarhidd`)

If you want full $2\pi$-periodic directional scaling $g(\theta)$ (not just compositor rotation or X/Y ratio) below Wayland, X11, and Proton:

```text
  Physical Mouse (/dev/input/eventX)
         │  EVIOCGRAB + netlink hotplug
         ▼
  ┌──────────────────────────────────────────────────────────────┐
  │ polarhidd (zero-alloc EV_SYN frame loop)                     │
  │  1. Batch REL_X + REL_Y until SYN_REPORT                     │
  │  2. Rotate R(phi) -> Polar gain g(theta) -> RemainderAccum   │
  │  3. Pass buttons, hi-res scroll wheels, and SYN untouched    │
  └──────────────────────────────────────────────────────────────┘
         │
         ▼
  Virtual Pointer (/dev/uinput) ──▶ libinput ──▶ Wayland / X11 / Proton
```

```bash
./install.sh --udev                # builds release binaries + installs udev rule & systemd user unit
sudo usermod -aG input "$USER"     # re-login once so /dev/input/event* is readable without root
polarhid doctor                    # verify kernel, /dev/uinput, group, and detected mice
polarhidd --test-seconds 10        # bounded 10s live test (auto-releases EVIOCGRAB on exit)
```

---

## Engineering & Benchmarks

- **`EV_SYN` frame batching:** Linux `evdev` emits `REL_X` and `REL_Y` separately before `SYN_REPORT`. `polarhidd` accumulates `(dx, dy)` in a stack buffer until `SYN_REPORT` so $\theta = \operatorname{atan2}(dy, dx)$ is evaluated on the true motion vector.
- **IRLS Huber-weighted Fourier fit:** Fits $g(\theta) = a_0 + \sum_{k=1}^{3} (a_k \cos k\theta + b_k \sin k\theta)$ with Ridge regularization so rough/outlier flicks cannot create wild curves.
- **Exact sub-count conservation:** `RemainderAccumulator` carries fractional counts with $|\text{rem}| \le 0.5$ and exact long-run sum conservation (verified via `proptest`).
- **Anti-lockout safety:** RAII `EVIOCGRAB` release on `Drop`, `SIGINT`/`SIGTERM` handlers, a process-wide panic ungrab hook, self-device rejection, and `--test-seconds N`.

Reproducible zero-allocation `EV_SYN` hot-path benchmark (`10,000,000` simulated 8000 Hz frames):

```bash
cargo run --release -p polarhid-daemon --example bench_frame
```

| Metric | Measured Result (`x86_64` Linux, `rustc 1.100.1`) |
| :--- | :--- |
| Elapsed wall time (`10M` frames) | `818.67 ms` |
| **Latency per `EV_SYN` frame** | **`81.87 ns`** |
| **Sustained throughput** | **`12.21M frames/sec`** |
| **Share of 8000 Hz (`125 µs`) polling budget** | **`0.065%`** |

---

<details>
<summary><b>CLI & IPC Reference (`polarhid-cal`, `polarhid`, `polarhidd`)</b></summary>

```bash
# Calibrator & headless analyzer (no daemon required)
polarhid-cal
polarhid-cal --fullscreen
polarhid-cal --analyze rec.json --report-dir ./out
polarhid-cal --generate-demo demo.json

# Optional daemon control CLI ($XDG_RUNTIME_DIR/polarhid.sock)
polarhid doctor
polarhid status [--json]
polarhid bypass on|off|toggle
polarhid reload
polarhid devices
polarhid profile list|validate|show
polarhid stop
```

</details>

<details>
<summary><b>Profile Schema (`~/.config/polarhid/profile.toml`) & Arch `PKGBUILD`</b></summary>

Per-mouse overrides can be placed in `~/.config/polarhid/profiles/*.toml` with `device_match` set to `"VID:PID"` or a device name substring. An Arch `PKGBUILD` is provided at [packaging/arch/PKGBUILD](packaging/arch/PKGBUILD).

```toml
version = 1

[meta]
name = "default"
device_match = ""
preserve_mean_sensitivity = true

[rotation]
enabled = true
angle_deg = -3.95

[polar_gain]
enabled = true
min_gain = 0.50
max_gain = 2.00
a0 = 1.0000
harmonics = [
  { k = 1, a =  0.0120, b = -0.0240 },
  { k = 2, a =  0.0310, b =  0.0085 },
  { k = 3, a = -0.0040, b =  0.0020 },
]

[daemon]
idle_reset_ms = 250
```

</details>

---

MIT License — see [LICENSE](LICENSE).
