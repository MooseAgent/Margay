//! what it costs to leave the core of a sprayed fabric out of a run (docs/acceleration.md):
//!   cargo run --release --features mimalloc --example ue_1_1_core [-- threads]
//! 128 hosts at 800 Gb/s, Ultra Ethernet with NSCC as uet-htsim has it. the same flows run on
//! a fat tree and on its edge switches alone. there each is joined to every other by a fast
//! link with the delay of the way through the core, so that packets queue at the first and at
//! the last hop only. prints how flow completion times differ, and the share of the packet-hops

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::paths::Spray;
use margay::model::presets::uet_htsim_65ea315::{self, DELAY, EVS, HEADER_SIZE, MSS, SPRAYING};
use margay::model::presets::{pfabric_2013, ue_1_1};
use margay::model::uet::Nscc;
use margay::model::workload::{Arrival, poisson};
use margay::model::{
    FatTree, Flow, HostId, Link, Network, Queue, Random, Rate, Record, Speed, Trimming, Uet,
};
use options::numbers;
use std::error::Error;

const SPEED: Speed = Speed::gbps(800);
const PACKET: u64 = (MSS + HEADER_SIZE) as u64;
/// ports of a switch of the fat tree
const K: u32 = 8;
const HOSTS: u32 = K * K * K / 4;
/// between edge switches: nothing waits for it
const FAST: Speed = Speed::per_byte(Duration::from_ps(1));

/// ps to complete each flow, and the packet-hops of the run
fn run(flows: &[Arrival], core: bool, threads: usize) -> Result<(Vec<u64>, u64), Box<dyn Error>> {
    let link = |speed, delay| Link::new(speed, delay);
    let hop = DELAY + SPEED.time(PACKET);
    let base_rtt = (hop + DELAY + SPEED.time(HEADER_SIZE.into())) * 6;
    let bdp = ue_1_1::bdp(SPEED, base_rtt).next_multiple_of(PACKET);
    let trimming = Trimming {
        size: HEADER_SIZE,
        class: 0,
        newest: true,
        last_hop: true,
    };
    let data = Queue {
        marking: Some(ue_1_1::marking(bdp)),
        trimming: Some(trimming),
        ..Queue::new(bdp)
    };
    let queues = [Queue::new(2 * bdp), data];
    let own = [Queue::new(u64::MAX); 2];
    let config = uet_htsim_65ea315::uet(SPEED, bdp);
    let control = Nscc::new(uet_htsim_65ea315::nscc(SPEED, base_rtt, true));
    let host = |number| {
        let spray = Spray::new(SPRAYING, EVS, Random::new(1, number, 0));
        (Uet::new(config, control.clone(), spray), ())
    };
    let mut network = Network::new(1);
    let slow = link(SPEED, DELAY);
    if core {
        let tree = FatTree {
            k: K,
            hosts_per_edge: K / 2,
            latency: Duration::ZERO,
            host_link: slow,
            fabric_link: slow,
            switch_queues: &queues,
            host_queues: &own,
        };
        tree.build(&mut network, host)?;
    } else {
        let half = K / 2;
        let edges: Vec<_> = (0..K * half)
            .map(|_| network.switch(Duration::ZERO))
            .collect();
        for (at, edge) in (0..).zip(&edges) {
            for number in at * half..(at + 1) * half {
                let (transport, app) = host(number);
                network.host(*edge, slow, (&queues, &own), transport, app)?;
            }
            for (other, far) in (0..at).zip(&edges) {
                let hops = if other / half == at / half { 2 } else { 4 };
                let delay = hop * hops - FAST.time(PACKET);
                network.link(*edge, *far, link(FAST, delay), &own)?;
            }
        }
    }
    for (id, flow) in (0..).zip(flows) {
        let Arrival {
            start,
            src,
            dst,
            size,
        } = *flow;
        let flow = Flow::new(HostId(dst), id, size);
        network.start(start, HostId(src), flow)?;
    }
    let (inputs, _) = network.build()?;
    let (mut run, mut trace) = (Parallel::new(inputs, threads), Vec::new());
    run.run(Time::MAX, &mut trace)?;
    let mut took = vec![0; flows.len()];
    for (_, _, record) in &trace {
        if let Record::Transport(done) = record {
            took[done.flow as usize] = done.fct.as_ps();
        }
    }
    match took.iter().filter(|took| **took > 0).count() {
        ended if ended < flows.len() => {
            Err(format!("{ended} of {} flows completed", flows.len()).into())
        }
        _ => {
            let ports = run.nodes().flat_map(|node| node.ports());
            Ok((took, ports.map(|port| port.counters().packets).sum()))
        }
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let [threads] = numbers(&words, [1])?.map(|count| count as usize);
    // across the core, `per` senders to a receiver
    let across = |per: u32, size| {
        let senders = if per == 1 { HOSTS } else { HOSTS / 2 };
        let flow = |src| Arrival {
            start: Time::ZERO,
            src,
            dst: (HOSTS / 2 + src / per) % HOSTS,
            size,
        };
        (0..senders).map(flow).collect::<Vec<_>>()
    };
    let web = |offered| {
        let until = Time::ZERO + Duration::from_us(500);
        let sizes = pfabric_2013::WEB_SEARCH;
        poisson(1, HOSTS, sizes, offered, until)
    };
    for (name, flows) in [
        ("permutation of 100 kB", across(1, 100_000)),
        ("permutation of 2 MB", across(1, 2_000_000)),
        ("permutation of 20 MB", across(1, 20_000_000)),
        ("8 to 1 of 1 MB", across(8, 1_000_000)),
        ("web search at 40%", web(Rate::gbps(320))),
        ("web search at 80%", web(Rate::gbps(640))),
    ] {
        let (full, hops) = run(&flows, true, threads)?;
        let (bare, fewer) = run(&flows, false, threads)?;
        let mut errors: Vec<f64> = (full.iter().zip(&bare))
            .map(|(full, bare)| 100.0 * (*bare as f64 / *full as f64 - 1.0))
            .collect();
        let mean = |of: &[u64]| of.iter().sum::<u64>() as f64 / of.len() as f64;
        let tail = |of: &[u64]| {
            let mut of = of.to_vec();
            of.sort_unstable();
            of[(of.len() * 99).div_ceil(100) - 1] as f64
        };
        errors.sort_by(f64::total_cmp);
        println!(
            "{name}: {} flows, mean FCT {:+.2}%, 99th percentile {:+.2}%, 90% of flows {:+.2}% to \
             {:+.2}%, {:.2} of the packet-hops",
            flows.len(),
            100.0 * (mean(&bare) / mean(&full) - 1.0),
            100.0 * (tail(&bare) / tail(&full) - 1.0),
            errors[errors.len() / 20],
            errors[errors.len() - 1 - errors.len() / 20],
            fewer as f64 / hops as f64,
        );
    }
    Ok(())
}
