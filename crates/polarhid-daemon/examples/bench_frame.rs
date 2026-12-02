//! Reproducible zero-allocation `EV_SYN` hot-path microbenchmark.
//!
//! Run with:
//! `cargo run --release -p polarhid-daemon --example bench_frame`

use polarhid_core::{Harmonic, PolarFilter, PolarGainConfig, Profile, RotationConfig};
use polarhid_daemon::frame::{
    FrameBatcher, RawInputEvent, EV_REL, EV_SYN, FRAME_OUT_CAPACITY, REL_X, REL_Y, SYN_REPORT,
};
use std::hint::black_box;
use std::time::Instant;

fn main() {
    let profile = Profile {
        rotation: RotationConfig {
            enabled: true,
            angle_deg: -4.15,
        },
        polar_gain: PolarGainConfig {
            enabled: true,
            min_gain: 0.50,
            max_gain: 2.00,
            a0: 1.0,
            harmonics: vec![
                Harmonic {
                    k: 1,
                    a: 0.018,
                    b: -0.024,
                },
                Harmonic {
                    k: 2,
                    a: 0.065,
                    b: 0.012,
                },
                Harmonic {
                    k: 3,
                    a: -0.008,
                    b: 0.005,
                },
            ],
        },
        ..Profile::default()
    };

    let mut filter = PolarFilter::from_profile(&profile);
    let mut batcher = FrameBatcher::default();
    let mut out = [RawInputEvent::default(); FRAME_OUT_CAPACITY];

    let frames: i32 = 10_000_000;
    let mut sink: i64 = 0;

    // Warmup
    for i in 0..100_000_i32 {
        let dx = (i % 17) - 8;
        let dy = ((i * 3) % 13) - 6;
        let _ = batcher.push_event(
            RawInputEvent::new(1, i64::from(i), EV_REL, REL_X, dx),
            &mut filter,
            &mut out,
        );
        let _ = batcher.push_event(
            RawInputEvent::new(1, i64::from(i), EV_REL, REL_Y, dy),
            &mut filter,
            &mut out,
        );
        let n = batcher.push_event(
            RawInputEvent::new(1, i64::from(i), EV_SYN, SYN_REPORT, 0),
            &mut filter,
            &mut out,
        );
        sink = sink.wrapping_add(i64::from(n as u32));
    }

    let start = Instant::now();
    for i in 0..frames {
        let dx = (i % 23) - 11;
        let dy = ((i.wrapping_mul(7)) % 19) - 9;
        let ts_us = i64::from(i) * 125; // simulated 8000 Hz polling timestamps
        let _ = batcher.push_event(
            black_box(RawInputEvent::new(1, ts_us, EV_REL, REL_X, dx)),
            &mut filter,
            &mut out,
        );
        let _ = batcher.push_event(
            black_box(RawInputEvent::new(1, ts_us, EV_REL, REL_Y, dy)),
            &mut filter,
            &mut out,
        );
        let n = batcher.push_event(
            black_box(RawInputEvent::new(1, ts_us, EV_SYN, SYN_REPORT, 0)),
            &mut filter,
            &mut out,
        );
        if n > 0 {
            sink = sink.wrapping_add(i64::from(out[0].value));
        }
    }
    let elapsed = start.elapsed();
    black_box(sink);

    let ns_per_frame = elapsed.as_secs_f64() * 1e9 / f64::from(frames);
    let max_hz = 1e9 / ns_per_frame;
    let budget_8k_pct = (ns_per_frame / 125_000.0) * 100.0;

    println!("polarhid EV_SYN frame benchmark (3-harmonic Fourier + rotation + accumulator)");
    println!("  frames:         {frames}");
    println!("  elapsed:        {:.2} ms", elapsed.as_secs_f64() * 1000.0);
    println!("  latency/frame:  {ns_per_frame:.2} ns");
    println!("  throughput:     {:.2}M frames/sec", max_hz / 1e6);
    println!("  8000Hz budget:  {budget_8k_pct:.3}% of 125 us interval");
}
