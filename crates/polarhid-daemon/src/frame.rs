//! Zero-allocation `EV_SYN` frame batching state machine.

use polarhid_core::PolarFilter;

/// Linux `EV_SYN` event type.
pub const EV_SYN: u16 = 0x00;
/// Linux `EV_KEY` event type.
pub const EV_KEY: u16 = 0x01;
/// Linux `EV_REL` event type.
pub const EV_REL: u16 = 0x02;
/// Linux `EV_MSC` event type.
pub const EV_MSC: u16 = 0x04;

/// Linux `SYN_REPORT` event code.
pub const SYN_REPORT: u16 = 0;
/// Linux `SYN_DROPPED` event code.
pub const SYN_DROPPED: u16 = 3;

/// Linux `REL_X` axis code.
pub const REL_X: u16 = 0x00;
/// Linux `REL_Y` axis code.
pub const REL_Y: u16 = 0x01;
/// Linux `REL_WHEEL` axis code.
pub const REL_WHEEL: u16 = 0x08;
/// Linux `REL_WHEEL_HI_RES` axis code.
pub const REL_WHEEL_HI_RES: u16 = 0x0b;
/// Linux `BTN_LEFT` mouse button code.
pub const BTN_LEFT: u16 = 0x110;

/// Maximum buffered non-motion events within a single `EV_SYN` hardware frame.
pub const MAX_FRAME_PASSTHROUGH: usize = 64;
/// Output capacity covering `REL_X`, `REL_Y`, buffered events, and `SYN_REPORT`.
pub const FRAME_OUT_CAPACITY: usize = MAX_FRAME_PASSTHROUGH + 3;

/// OS-agnostic representation of a Linux `struct input_event`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RawInputEvent {
    /// Timestamp seconds.
    pub tv_sec: i64,
    /// Timestamp microseconds.
    pub tv_usec: i64,
    /// Event type (`EV_*`).
    pub type_: u16,
    /// Event code (`REL_*`, `BTN_*`, `SYN_*`).
    pub code: u16,
    /// Event value.
    pub value: i32,
}

impl RawInputEvent {
    /// Constructs a new `RawInputEvent`.
    #[must_use]
    pub const fn new(sec: i64, usec: i64, type_: u16, code: u16, value: i32) -> Self {
        Self {
            tv_sec: sec,
            tv_usec: usec,
            type_,
            code,
            value,
        }
    }

    #[must_use]
    const fn timestamp_ns(self) -> u64 {
        let secs = if self.tv_sec < 0 {
            0
        } else {
            self.tv_sec as u64
        };
        let usecs = if self.tv_usec < 0 {
            0
        } else {
            self.tv_usec as u64
        };
        secs.saturating_mul(1_000_000_000)
            .saturating_add(usecs.saturating_mul(1_000))
    }
}

/// Zero-allocation batcher that combines `REL_X`/`REL_Y` across each `EV_SYN` frame
/// before evaluating polar angle $\theta = \operatorname{atan2}(dy, dx)$.
#[derive(Debug, Clone)]
pub struct FrameBatcher {
    frame_dx: i32,
    frame_dy: i32,
    passthrough: [RawInputEvent; MAX_FRAME_PASSTHROUGH],
    passthrough_len: usize,
    bypass: bool,
}

impl Default for FrameBatcher {
    fn default() -> Self {
        Self::new(false)
    }
}

impl FrameBatcher {
    /// Creates a new `FrameBatcher` with initial bypass mode.
    #[must_use]
    pub const fn new(bypass: bool) -> Self {
        Self {
            frame_dx: 0,
            frame_dy: 0,
            passthrough: [RawInputEvent::new(0, 0, 0, 0, 0); MAX_FRAME_PASSTHROUGH],
            passthrough_len: 0,
            bypass,
        }
    }

    /// Returns whether raw bypass mode is enabled.
    #[must_use]
    pub const fn is_bypass(&self) -> bool {
        self.bypass
    }

    /// Sets bypass mode and clears any partial frame/remainder state on transition.
    pub fn set_bypass(&mut self, bypass: bool, filter: &mut PolarFilter) {
        if self.bypass != bypass {
            self.bypass = bypass;
            self.clear_frame();
            filter.reset();
        }
    }

    /// Resets any partial frame accumulation without touching filter remainders.
    pub const fn clear_frame(&mut self) {
        self.frame_dx = 0;
        self.frame_dy = 0;
        self.passthrough_len = 0;
    }

    /// Feeds one raw input event and writes any ready output events into `out_buf`.
    ///
    /// Returns the number of events written to `out_buf`. Performs zero heap allocations.
    pub fn push_event(
        &mut self,
        ev: RawInputEvent,
        filter: &mut PolarFilter,
        out_buf: &mut [RawInputEvent; FRAME_OUT_CAPACITY],
    ) -> usize {
        match ev.type_ {
            EV_REL => match ev.code {
                REL_X => {
                    self.frame_dx = self.frame_dx.saturating_add(ev.value);
                    0
                }
                REL_Y => {
                    self.frame_dy = self.frame_dy.saturating_add(ev.value);
                    0
                }
                _ => self.buffer_passthrough(ev, filter, out_buf),
            },
            EV_SYN => {
                if ev.code == SYN_DROPPED {
                    self.clear_frame();
                    filter.reset();
                    return 0;
                }
                if ev.code == SYN_REPORT {
                    return self.flush_frame(ev.tv_sec, ev.tv_usec, filter, out_buf);
                }
                self.buffer_passthrough(ev, filter, out_buf)
            }
            _ => self.buffer_passthrough(ev, filter, out_buf),
        }
    }

    fn buffer_passthrough(
        &mut self,
        ev: RawInputEvent,
        filter: &mut PolarFilter,
        out_buf: &mut [RawInputEvent; FRAME_OUT_CAPACITY],
    ) -> usize {
        if self.passthrough_len < MAX_FRAME_PASSTHROUGH {
            self.passthrough[self.passthrough_len] = ev;
            self.passthrough_len += 1;
            return 0;
        }
        // Extremely rare overflow (>64 non-motion events in one frame): flush immediately.
        let flushed = self.flush_frame(ev.tv_sec, ev.tv_usec, filter, out_buf);
        self.passthrough[0] = ev;
        self.passthrough_len = 1;
        flushed
    }

    fn flush_frame(
        &mut self,
        sec: i64,
        usec: i64,
        filter: &mut PolarFilter,
        out_buf: &mut [RawInputEvent; FRAME_OUT_CAPACITY],
    ) -> usize {
        let mut count = 0_usize;

        if self.frame_dx != 0 || self.frame_dy != 0 {
            let (out_x, out_y) = if self.bypass {
                (self.frame_dx, self.frame_dy)
            } else {
                let ts_ns = RawInputEvent::new(sec, usec, EV_SYN, SYN_REPORT, 0).timestamp_ns();
                filter.apply(self.frame_dx, self.frame_dy, Some(ts_ns))
            };

            if out_x != 0 {
                out_buf[count] = RawInputEvent::new(sec, usec, EV_REL, REL_X, out_x);
                count += 1;
            }
            if out_y != 0 {
                out_buf[count] = RawInputEvent::new(sec, usec, EV_REL, REL_Y, out_y);
                count += 1;
            }
        }

        for &ev in self.passthrough.iter().take(self.passthrough_len) {
            out_buf[count] = ev;
            count += 1;
        }

        if count > 0 {
            out_buf[count] = RawInputEvent::new(sec, usec, EV_SYN, SYN_REPORT, 0);
            count += 1;
        }

        self.clear_frame();
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use polarhid_core::{Harmonic, PolarGainConfig, Profile, RotationConfig};

    #[test]
    fn batches_rel_x_and_rel_y_before_evaluating_polar_gain() {
        // Horizontal gain = 1.5, vertical gain = 0.5, 45 deg gain = 1.0
        // g(theta) = 1.0 + 0.5 * cos(2*theta) -> at 45 deg cos(90) = 0 -> g = 1.0!
        // If REL_X and REL_Y were transformed separately, X would scale by 1.5 and Y by 0.5!
        let profile = Profile {
            polar_gain: PolarGainConfig {
                enabled: true,
                min_gain: 0.5,
                max_gain: 2.0,
                a0: 1.0,
                harmonics: vec![Harmonic {
                    k: 2,
                    a: 0.5,
                    b: 0.0,
                }],
            },
            ..Profile::default()
        };
        let mut filter = PolarFilter::from_profile(&profile);
        let mut batcher = FrameBatcher::default();
        let mut out = [RawInputEvent::default(); FRAME_OUT_CAPACITY];

        assert_eq!(
            batcher.push_event(
                RawInputEvent::new(1, 0, EV_REL, REL_X, 10),
                &mut filter,
                &mut out
            ),
            0
        );
        assert_eq!(
            batcher.push_event(
                RawInputEvent::new(1, 0, EV_REL, REL_Y, 10),
                &mut filter,
                &mut out
            ),
            0
        );
        let n = batcher.push_event(
            RawInputEvent::new(1, 0, EV_SYN, SYN_REPORT, 0),
            &mut filter,
            &mut out,
        );
        assert_eq!(n, 3);
        assert_eq!(out[0].code, REL_X);
        assert_eq!(out[0].value, 10);
        assert_eq!(out[1].code, REL_Y);
        assert_eq!(out[1].value, 10);
        assert_eq!(out[2].type_, EV_SYN);
        assert_eq!(out[2].code, SYN_REPORT);
    }

    #[test]
    fn preserves_buttons_and_scroll_events_and_recovers_from_syn_dropped() {
        let profile = Profile {
            rotation: RotationConfig {
                enabled: true,
                angle_deg: 5.0,
            },
            ..Profile::default()
        };
        let mut filter = PolarFilter::from_profile(&profile);
        let mut batcher = FrameBatcher::default();
        let mut out = [RawInputEvent::default(); FRAME_OUT_CAPACITY];

        // Button press + wheel + partial motion interrupted by SYN_DROPPED
        batcher.push_event(
            RawInputEvent::new(2, 0, EV_REL, REL_X, 7),
            &mut filter,
            &mut out,
        );
        batcher.push_event(
            RawInputEvent::new(2, 0, EV_KEY, BTN_LEFT, 1),
            &mut filter,
            &mut out,
        );
        let n_drop = batcher.push_event(
            RawInputEvent::new(2, 0, EV_SYN, SYN_DROPPED, 0),
            &mut filter,
            &mut out,
        );
        assert_eq!(n_drop, 0);

        // Next clean frame with wheel scroll + click must emit cleanly
        batcher.push_event(
            RawInputEvent::new(3, 0, EV_REL, REL_WHEEL, -1),
            &mut filter,
            &mut out,
        );
        batcher.push_event(
            RawInputEvent::new(3, 0, EV_KEY, BTN_LEFT, 0),
            &mut filter,
            &mut out,
        );
        let n = batcher.push_event(
            RawInputEvent::new(3, 0, EV_SYN, SYN_REPORT, 0),
            &mut filter,
            &mut out,
        );
        assert_eq!(n, 3);
        assert_eq!(out[0].code, REL_WHEEL);
        assert_eq!(out[0].value, -1);
        assert_eq!(out[1].code, BTN_LEFT);
        assert_eq!(out[1].value, 0);
        assert_eq!(out[2].code, SYN_REPORT);
    }

    #[test]
    fn bypass_mode_passes_raw_deltas_unchanged() {
        let mut profile = Profile::default();
        profile.polar_gain.a0 = 1.8;
        let mut filter = PolarFilter::from_profile(&profile);
        let mut batcher = FrameBatcher::new(true);
        let mut out = [RawInputEvent::default(); FRAME_OUT_CAPACITY];

        batcher.push_event(
            RawInputEvent::new(1, 0, EV_REL, REL_X, 5),
            &mut filter,
            &mut out,
        );
        let n = batcher.push_event(
            RawInputEvent::new(1, 0, EV_SYN, SYN_REPORT, 0),
            &mut filter,
            &mut out,
        );
        assert_eq!(n, 2);
        assert_eq!(out[0].value, 5);
    }
}
