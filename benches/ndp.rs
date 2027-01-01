//! cost per packet-hop of a transport: NDP on a fat tree of 432 hosts, htsim's network
//! (100 Gb/s, 1 us a link, no switch latency). every host sends 10 MB to the
//! host half the network away. the sequential executor, then in partitions on one
//! thread and on two

// the one place that may read the wall clock
#![allow(clippy::disallowed_methods)]

use margay::kernel::{Duration, Inputs, Parallel, Sequential, Time};
use margay::model::presets::csg_htsim_841d9e7;
use margay::model::{
    Device, FatTree, Flow, Link, Multipath, Ndp, Network, Queue, Random, Speed, Trimming,
};
use std::time::Instant;

const LINK: Link = Link::new(Speed::gbps(100), Duration::from_us(1));
const HOST: [Queue; 2] = [Queue::new(u64::MAX); 2];
/// htsim's queues: 15 packets of data that trim, twice that of headers
const SWITCH: [Queue; 2] = [
    Queue::new(2 * 15 * 9_000),
    Queue {
        trimming: Some(Trimming {
            size: 64,
            class: 0,
            newest: true,
            last_hop: false,
        }),
        ..Queue::new(15 * 9_000)
    },
];
const K: u32 = 12;
const BYTES: u64 = 10_000_000;

fn inputs(bytes: u64) -> Inputs<Device<Ndp>> {
    let mut network = Network::new(1);
    network.multipath(Multipath::SourceRouting);
    let config = csg_htsim_841d9e7::ndp(LINK.speed);
    let host = |number| (Ndp::new(config, Random::new(1, number, 0)), ());
    let tree = FatTree {
        k: K,
        hosts_per_edge: K / 2,
        latency: Duration::ZERO,
        host_link: LINK,
        fabric_link: LINK,
        switch_queues: &SWITCH,
        host_queues: &HOST,
    };
    let tree = tree.build(&mut network, host).unwrap();
    let hosts = tree.hosts.len() as u32;
    for from in 0..hosts {
        let to = (from + hosts / 2) % hosts;
        let flow = Flow::new(tree.hosts[to as usize], from, bytes);
        let from = tree.hosts[from as usize];
        network.start(Time::ZERO, from, flow).unwrap();
    }
    network.build().unwrap().0
}

/// nanoseconds, partitions, packet-hops, last time. `threads` of none: the sequential executor
fn once(bytes: u64, threads: Option<usize>) -> (f64, usize, u64, Time) {
    let inputs = inputs(bytes);
    let took = |start: Instant| start.elapsed().as_nanos() as f64;
    match threads {
        None => {
            let mut run = Sequential::new(inputs);
            let start = Instant::now();
            run.run(Time::MAX, &mut ()).unwrap();
            let took = took(start);
            (took, 1, hops(run.nodes()), run.now())
        }
        Some(threads) => {
            let mut run = Parallel::new(inputs, threads);
            let start = Instant::now();
            run.run(Time::MAX, &mut ()).unwrap();
            let took = took(start);
            (took, run.threads(), hops(run.nodes()), run.now())
        }
    }
}

/// packets that all ports sent. a run whose flows did not all end did less work than it says
fn hops<'a>(nodes: impl Iterator<Item = &'a Device<Ndp>>) -> u64 {
    let mut hops = 0;
    for node in nodes {
        hops += (node.ports().map(|port| port.counters().packets)).sum::<u64>();
        let unfinished = node.host().map_or(0, |host| host.unfinished_flows());
        assert_eq!(unfinished, 0, "flows left unfinished");
    }
    hops
}

fn refuse() -> ! {
    eprintln!("ndp: want no numbers, or BYTES [THREADS]");
    std::process::exit(2)
}

/// the numbers on the command line. cargo adds `--bench`: such words are passed over
fn sizes() -> Vec<u64> {
    let words = std::env::args()
        .skip(1)
        .filter(|word| !word.starts_with("--"));
    words
        .map(|word| word.parse().unwrap_or_else(|_| refuse()))
        .collect()
}

fn main() {
    // one run of that many bytes a host, on that many threads if a second number says so:
    // for a tool that counts instructions, or to time two builds in turn
    let sizes = sizes();
    if let [bytes, ref threads @ ..] = sizes[..]
        && threads.len() < 2
    {
        let threads = threads.first().map(|threads| *threads as usize);
        let (took, _, hops, _) = once(bytes, threads);
        let each = took / hops as f64;
        return println!("{hops} packet-hops, {each:.1} ns per packet-hop");
    }
    if !sizes.is_empty() {
        refuse();
    }
    println!(
        "{:>6} {:>6} {:>7} {:>11} {:>7} {:>7} {:>12}",
        "hosts", "parts", "threads", "packet-hops", "ns/hop", "ms", "us simulated"
    );
    let mut same = None;
    for threads in [None, Some(1), Some(2)] {
        // the fastest of three runs: the machine is shared
        let runs = [(); 3].map(|()| once(BYTES, threads));
        let (took, parts, hops, end) = runs
            .into_iter()
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .expect("three runs");
        assert_eq!(*same.get_or_insert((hops, end)), (hops, end));
        let threads = threads.map_or("-".to_string(), |threads| threads.to_string());
        println!(
            "{:>6} {parts:>6} {threads:>7} {hops:>11} {:>7.1} {:>7.0} {:>12.0}",
            K * K * K / 4,
            took / hops as f64,
            took / 1e6,
            end.as_ps() as f64 / 1e6,
        );
    }
}
