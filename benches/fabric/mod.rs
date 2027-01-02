//! what benchmarks share. each uses a part of it.
//! `network`, which `clos` and `floor` run: two tiers at 800 Gb/s, as many spines as hosts
//! per leaf. every host sends one flow to the host half the network away, each packet on
//! its own path
#![allow(dead_code)]

use margay::kernel::{Duration, Time};
use margay::model::presets::ieee_802_3dj_2026::ethernet;
use margay::model::{Flow, Link, Network, OpenLoop, Queue, open_loop};
use std::time::Instant;

pub const HOST: Link = ethernet(800, Duration::from_ns(10));
/// a host acts on a packet 500 ns after its last bit: a NIC and the bus behind it
pub const TO_HOST: Link = Link {
    delay: Duration::from_ns(510),
    ..HOST
};
pub const TRUNK: Link = Link {
    delay: Duration::from_ns(250),
    ..HOST
};
pub const LATENCY: Duration = Duration::from_ns(250);
const QUEUES: [Queue; 2] = [Queue::new(1 << 20), Queue::new(1 << 30)];
/// bytes of a packet
pub const PAYLOAD: u32 = 4_096;
pub const HEADER: u32 = 64;
pub const SEED: u64 = 1;

/// spines are switches 0 to `each`, leaves follow. leaf port `s` goes to spine `s`, port
/// `each + h` to its host `h`. spine port `l` goes to leaf `l`
pub fn network(leaves: u32, each: u32, packets: u64) -> Network<OpenLoop> {
    let mut network = Network::new(SEED);
    let spines: Vec<_> = (0..each).map(|_| network.switch(LATENCY)).collect();
    let mut hosts = Vec::new();
    for _ in 0..leaves {
        let leaf = network.switch(LATENCY);
        for spine in &spines {
            network.link(leaf, *spine, TRUNK, &QUEUES).unwrap();
        }
        for _ in 0..each {
            let burst = OpenLoop::new(open_loop::Config {
                mss: PAYLOAD,
                header_size: HEADER,
                class: 1,
                spray: true,
            });
            let host = network.host(leaf, [TO_HOST, HOST], (&QUEUES, &QUEUES), burst, ());
            hosts.push(host.unwrap());
        }
    }
    for (from, to) in hosts.iter().zip(hosts.iter().cycle().skip(hosts.len() / 2)) {
        let message = Flow::new(*to, 0, packets * u64::from(PAYLOAD));
        network.start(Time::ZERO, *from, message).unwrap();
    }
    network
}

/// nanoseconds
pub fn timed(run: impl FnOnce()) -> f64 {
    let start = Instant::now();
    run();
    start.elapsed().as_nanos() as f64
}

/// as `count.sh` and `speeds.py` read it
pub fn report(hops: u64, events: u64, took: f64) {
    println!(
        "{hops} packet-hops, {events} events, {:.1} ns per packet-hop",
        took / hops as f64
    );
}

/// numbers on the command line, or `defaults` where there are none. skips `--bench`, which cargo
/// adds. exits with status 2 on any other word
pub fn numbers(usage: &str, defaults: &[u64]) -> Vec<u64> {
    let words = std::env::args()
        .skip(1)
        .filter(|word| !word.starts_with("--"));
    let numbers: Vec<_> = words
        .map(|word| word.parse().unwrap_or_else(|_| refuse(usage)))
        .collect();
    match numbers[..] {
        [] => defaults.to_vec(),
        _ => numbers,
    }
}

pub fn refuse(usage: &str) -> ! {
    eprintln!("{usage}");
    std::process::exit(2)
}
