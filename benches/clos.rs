//! cost per packet-hop, one packet over one link: a two-tier network at 800 Gb/s, as many spines
//! as hosts per leaf. every host sends one flow to a host half the network away, each packet on
//! its own path

// the one place that may read the wall clock
#![allow(clippy::disallowed_methods)]

mod fabric;

use fabric::{network, numbers, report, timed};
use margay::kernel::{Parallel, Sequential, Time};
use margay::model::{Device, OpenLoop};

const USAGE: &str =
    "clos [LEAVES=16] [EACH=16] [PACKETS=20000] [THREADS=1]. 0 threads: `Sequential`";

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

fn main() {
    let [leaves, each, packets, threads] = numbers(USAGE, [16, 16, 20_000, 1]);
    let (leaves, each) = (leaves as u32, each as u32);
    let hosts = leaves * each;
    let (inputs, _) = network(leaves, each, packets).build().unwrap();
    let (took, hops, events) = match threads {
        0 => {
            let mut run = Sequential::new(inputs);
            let took = timed(|| run.run(Time::MAX, &mut ()).unwrap());
            (took, hops(run.nodes(), hosts), run.events())
        }
        _ => {
            let mut run = Parallel::new(inputs, threads as usize);
            let took = timed(|| run.run(Time::MAX, &mut ()).unwrap());
            (took, hops(run.nodes(), hosts), run.events())
        }
    };
    let want = 4 * packets * u64::from(hosts);
    assert_eq!(hops, want, "every packet over four links");
    report(hops, events, took);
}
