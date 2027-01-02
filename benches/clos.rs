//! cost per packet-hop, one packet over one link: a two-tier network at 800 Gb/s, as many spines
//! as hosts per leaf. every host sends one flow to a host half the network away, each packet on
//! its own path

// the one place that may read the wall clock
#![allow(clippy::disallowed_methods)]

mod fabric;

use fabric::{network, numbers, refuse, report, timed};
use margay::kernel::{Parallel, Sequential, Time};
use margay::model::{Device, OpenLoop};

const USAGE: &str = "clos [LEAVES EACH PACKETS [THREADS]]: without THREADS on `Sequential`";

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
    let numbers = numbers(USAGE, &[16, 16, 20_000, 1]);
    let (leaves, each, packets, threads) = match numbers[..] {
        [leaves, each, packets] => (leaves as u32, each as u32, packets, None),
        [leaves, each, packets, threads] => (leaves as u32, each as u32, packets, Some(threads)),
        _ => refuse(USAGE),
    };
    let hosts = leaves * each;
    let (inputs, _) = network(leaves, each, packets).build().unwrap();
    let (took, hops, events) = match threads {
        None => {
            let mut run = Sequential::new(inputs);
            let took = timed(|| run.run(Time::MAX, &mut ()).unwrap());
            (took, hops(run.nodes(), hosts), run.events())
        }
        Some(threads) => {
            let mut run = Parallel::new(inputs, threads as usize);
            let took = timed(|| run.run(Time::MAX, &mut ()).unwrap());
            (took, hops(run.nodes(), hosts), run.events())
        }
    };
    let want = 4 * packets * u64::from(hosts);
    assert_eq!(hops, want, "every packet over four links");
    report(hops, events, took);
}
