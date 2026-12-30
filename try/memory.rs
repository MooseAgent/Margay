// SPDX-License-Identifier: MIT
//! time to load a line that depends on the load before, by size of the set. and time for a line to
//! go from one thread to another and back
use std::hint::black_box;
use std::sync::atomic::{AtomicU64, Ordering::*};
use std::time::Instant;

#[repr(align(64))]
#[derive(Clone, Copy)]
struct Line([u64; 8]);

fn chase(bytes: usize) -> f64 {
    let lines = bytes / 64;
    let mut order: Vec<usize> = (0..lines).collect();
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    for i in (1..lines).rev() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        order.swap(i, (state % (i as u64 + 1)) as usize);
    }
    let mut set = vec![Line([0; 8]); lines];
    for (i, at) in order.iter().enumerate() {
        set[*at].0[0] = order[(i + 1) % lines] as u64;
    }
    let steps = 4_000_000.max(lines * 2).min(20_000_000);
    let mut at = 0;
    for _ in 0..lines.min(steps) {
        at = set[at].0[0] as usize;
    }
    let start = Instant::now();
    for _ in 0..steps {
        at = set[at].0[0] as usize;
    }
    black_box(at);
    start.elapsed().as_nanos() as f64 / steps as f64
}

fn ping() -> f64 {
    #[repr(align(128))]
    struct Apart(AtomicU64);
    let (a, b) = (Apart(AtomicU64::new(0)), Apart(AtomicU64::new(0)));
    let turns = 2_000_000u64;
    let start = Instant::now();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for turn in 1..=turns {
                while a.0.load(Acquire) != turn {
                    std::hint::spin_loop();
                }
                b.0.store(turn, Release);
            }
        });
        for turn in 1..=turns {
            a.0.store(turn, Release);
            while b.0.load(Acquire) != turn {
                std::hint::spin_loop();
            }
        }
    });
    start.elapsed().as_nanos() as f64 / turns as f64
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("ping") {
        return println!("{:.0} ns there and back", ping());
    }
    let sizes = [16, 32, 48, 128, 256, 512, 1024, 2048, 4096, 8192, 16384, 32768, 65536, 262144];
    let times: Vec<String> = sizes.iter().map(|kib| format!("{kib}K {:.1}", chase(kib * 1024))).collect();
    println!("{}", times.join(", "));
}
