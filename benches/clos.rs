//! cost per packet-hop: a two-tier network at 800 Gb/s, as many spines as hosts
//! per leaf. every host sends one flow to a host half the network away,
//! each packet on its own path. a packet-hop is one packet over one link.
//! each size on the sequential executor, then in partitions on one thread and on two

// the one place that may read the wall clock
#![allow(clippy::disallowed_methods)]

mod fabric;

use fabric::{network, refuse, sizes, timed};
use margay::kernel::{Parallel, Sequential, Time};
use margay::model::{Device, OpenLoop};

const USAGE: &str = "clos: want no numbers, or LEAVES EACH PACKETS [THREADS]";

/// packets all ports sent. each of `hosts` has the flow to it whole
fn hops<'a>(nodes: impl Iterator<Item = &'a Device<OpenLoop>>, hosts: u32) -> u64 {
    let (mut hops, mut number) = (0, 0);
    for node in nodes {
        hops += (node.ports().map(|port| port.counters().packets)).sum::<u64>();
        if let Some(host) = node.host() {
            assert_eq!(host.transport().completed(), 1);
            number += 1;
        }
    }
    assert_eq!(number, hosts);
    hops
}

/// what one run gave
struct Ran {
    /// nanoseconds
    took: f64,
    parts: usize,
    hops: u64,
    events: u64,
    end: Time,
}

/// `threads` of none: the sequential executor
fn once(leaves: u32, each: u32, packets: u64, threads: Option<usize>) -> Ran {
    let hosts = leaves * each;
    let (inputs, _) = network(leaves, each, packets).build().unwrap();
    let ran = match threads {
        None => {
            let mut run = Sequential::new(inputs);
            let took = timed(|| run.run(Time::MAX, &mut ()).unwrap());
            let (hops, events, end) = (hops(run.nodes(), hosts), run.events(), run.now());
            Ran {
                took,
                parts: 1,
                hops,
                events,
                end,
            }
        }
        Some(threads) => {
            let mut run = Parallel::new(inputs, threads);
            let took = timed(|| run.run(Time::MAX, &mut ()).unwrap());
            let (hops, events, end) = (hops(run.nodes(), hosts), run.events(), run.now());
            Ran {
                took,
                parts: run.threads(),
                hops,
                events,
                end,
            }
        }
    };
    assert_eq!(
        ran.hops,
        4 * packets * u64::from(hosts),
        "every packet over four links"
    );
    ran
}

/// the fastest of three runs: the machine is shared
fn measure(leaves: u32, each: u32, packets: u64, threads: Option<usize>) {
    let runs = [(); 3].map(|()| once(leaves, each, packets, threads));
    let ran = runs
        .iter()
        .min_by(|a, b| a.took.total_cmp(&b.took))
        .expect("three runs");
    let threads = threads.map_or("-".to_string(), |threads| threads.to_string());
    println!(
        "{:>6} {:>8} {:>6} {threads:>7} {:>11} {:>10.2} {:>7.1} {:>8.1} {:>12.0}",
        leaves * each,
        leaves + each,
        ran.parts,
        ran.hops,
        ran.events as f64 / ran.hops as f64,
        ran.took / ran.hops as f64,
        ran.took / ran.events as f64,
        ran.end.as_ps() as f64 / 1e6,
    );
}

fn main() {
    // one run of one size, on that many threads if a fourth number says so: for a tool that
    // counts instructions, or to time two builds in turn
    let sizes = sizes(USAGE);
    if let [leaves, each, packets, ref threads @ ..] = sizes[..]
        && threads.len() < 2
    {
        let threads = threads.first().map(|threads| *threads as usize);
        let ran = once(leaves as u32, each as u32, packets, threads);
        let each = ran.took / ran.hops as f64;
        return println!(
            "{} packet-hops, {} events, {each:.1} ns per packet-hop",
            ran.hops, ran.events
        );
    }
    if !sizes.is_empty() {
        refuse(USAGE);
    }
    println!(
        "{:>6} {:>8} {:>6} {:>7} {:>11} {:>10} {:>7} {:>8} {:>12}",
        "hosts",
        "switches",
        "parts",
        "threads",
        "packet-hops",
        "events/hop",
        "ns/hop",
        "ns/event",
        "us simulated"
    );
    for (leaves, each, packets) in [(16, 16, 20_000), (64, 32, 2_500), (128, 64, 600)] {
        for threads in [None, Some(1), Some(2)] {
            measure(leaves, each, packets, threads);
        }
    }
}
