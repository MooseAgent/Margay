//! the experiments of the MRC paper (arXiv 2605.04333) on failures, incast and loss:
//!   cargo run --release --features mimalloc --example mrc_2026 -- <experiment> [seed=1]
//! - ports: two hosts under one T0 lose four of eight links one by one, then all at once
//!   (Figures 9a and 9b)
//! - cables: 20 of 256 links between T0s and T1s go down one after another (Figure 9c)
//! - t0, t1: a switch goes down and comes back (Figures 10 and 11)
//! - path: one of the two paths on every plane drops 20% of its packets (Figures 12 and 13)
//! - incast: seven hosts send to one, and an eighth to its neighbour (Figure 18c)
//! - balance: the hosts of two racks each send to one of the other two, which fills the links
//!   between switches (Figure 20)
//!
//! prints the payload throughput of each flow in Gb/s for every 0.1 ms, where the paper has
//! seconds.
//!
//!   cargo run --release --features mimalloc --example mrc_2026 -- ring [megabytes=64] [permille=0] [window=1] [seed=1]
//!
//! an all-reduce over a ring of 64 hosts whose NICs drop `permille` in a thousand of the
//! packets that come in (Figure 16). `window`: of `RingAllReduce`

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::app::Completion;
use margay::model::paths::{EvSet, Spray, Spraying};
use margay::model::presets::mrc_2026::{
    self, EVS, FABRIC_LINK_DELAY, HEADER_SIZE, HOST_LINK_DELAY, LATENCY, MSS, base_rtt, spraying,
};
use margay::model::uet::{self, Nscc};
use margay::model::{
    Application, Device, Flow, HostId, LeafSpine, LeafSpineIds, Link, LossModel, Multipath,
    Network, Queue, Random, Record, RingAllReduce, Speed, Uet,
};
use options::Options;
use std::error::Error;

const PORT: Speed = Speed::gbps(100);
const STEP: Duration = Duration::from_us(100);
/// more than any host sends in a run
const ENDLESS: u64 = 1 << 40;

fn link(speed: Speed, delay: Duration) -> Link {
    Link {
        preamble: 8,
        ifg: 12,
        ..Link::new(speed, delay)
    }
}

/// planes of T0s and T1s with ports of one speed. the queues are filled in below
fn shape(planes: u32, port: Speed, (t0s, t1s, hosts): (u32, u32, u32)) -> LeafSpine<'static> {
    LeafSpine {
        leaves: t0s,
        spines: t1s,
        hosts_per_leaf: hosts,
        planes,
        latency: LATENCY,
        host_link: link(port, HOST_LINK_DELAY),
        fabric_link: link(port, FABRIC_LINK_DELAY),
        switch_queues: &[],
        host_queues: &[],
    }
}

/// the transport of a NIC with `planes` ports of `speed`, its congestion control, how it sprays, and
/// its EVs on each plane
type Mrc = (uet::Config, Nscc, Spraying, u16);

fn mrc(planes: u16, speed: Speed, evs: u16) -> Mrc {
    let rtt = base_rtt(speed);
    let control = Nscc::new(mrc_2026::nscc(planes, speed, rtt));
    (mrc_2026::mrc(rtt), control, spraying(rtt), evs)
}

/// the network of `shape`, with source routing
fn fabric<A: Application>(
    shape: LeafSpine,
    (config, control, spraying, evs): Mrc,
    seed: u64,
    mut app: impl FnMut(u32) -> A,
) -> Result<(Network<Uet, A>, LeafSpineIds), Box<dyn Error>> {
    let mut network = Network::new(seed);
    network.multipath(Multipath::SourceRouting);
    let shape = LeafSpine {
        switch_queues: &mrc_2026::queues(shape.host_link.speed),
        host_queues: &[Queue::new(u64::MAX); 3],
        ..shape
    };
    let made = shape.build(&mut network, |host| {
        let spray = Spray::new(spraying, evs, Random::new(seed, host, 0));
        (Uet::new(config, control.clone(), spray), app(host))
    })?;
    Ok((network, made))
}

/// runs `network` for `steps` steps, and prints at the end of each what every flow of
/// `flows` carried in it and how many EVs its sender has given up
fn watch(
    network: Network<Uet>,
    steps: u64,
    flows: &[(HostId, HostId)],
) -> Result<(), Box<dyn Error>> {
    let (inputs, nodes) = network.build()?;
    let nodes = nodes.hosts;
    let mut run = Parallel::new(inputs, 1);
    let mut before = vec![0; flows.len()];
    for step in 1..=steps {
        run.run(Time::ZERO + STEP * step, &mut ())?;
        let uet = |host: HostId| {
            let device: &Device<Uet> = run.node(nodes[host.0 as usize]);
            device.host().expect("a host").transport()
        };
        print!("{:.1} ms ", step as f64 * STEP.as_ps() as f64 / 1e9);
        for ((from, to), before) in flows.iter().zip(&mut before) {
            let bytes = uet(*to).rcvd_bytes(*from);
            let payload = (bytes - *before) * u64::from(MSS) / u64::from(MSS + HEADER_SIZE);
            *before = bytes;
            print!(" {:6.1}", payload as f64 * 8_000.0 / STEP.as_ps() as f64);
        }
        let senders = flows
            .iter()
            .flat_map(|(from, to)| uet(*from).connections(*to));
        let retired: usize = senders.map(EvSet::retired).sum();
        println!("  EVs retired {retired}");
    }
    Ok(())
}

type Pair = (Network<Uet>, LeafSpineIds, [(HostId, HostId); 2]);

/// an endless flow each way between two hosts of eight planes: under one T0, or each under
/// its own with `t1s` T1s a plane between them
fn pair(t1s: Option<u32>, evs: Option<u16>, seed: u64) -> Result<Pair, Box<dyn Error>> {
    let config = mrc(8, PORT, evs.unwrap_or(EVS / 8));
    let shape = shape(8, PORT, t1s.map_or((1, 0, 2), |t1s| (2, t1s, 1)));
    let (mut network, fabric) = fabric(shape, config, seed, |_| ())?;
    let [a, b] = fabric.hosts[..] else {
        unreachable!("two hosts");
    };
    for (from, to) in [(a, b), (b, a)] {
        let flow = Flow::new(to, 0, ENDLESS);
        network.start(Time::ZERO, from, flow)?;
    }
    Ok((network, fabric, [(a, b), (b, a)]))
}

fn at(step: u64) -> Time {
    Time::ZERO + STEP * step
}

const USAGE: &str =
    "mrc_2026 ports, cables, t0, t1, path, incast [steps=24], balance [steps=24] or ring";

fn main() -> Result<(), Box<dyn Error>> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let (what, rest) = words.split_first().ok_or(USAGE)?;
    let options = Options::new(rest, "seed steps megabytes permille window")?;
    let seed = options.number("seed", 1)?;
    match what.as_str() {
        "ports" => {
            let (mut network, fabric, flows) = pair(None, None, seed)?;
            let host = fabric.hosts[0];
            for port in 0..4 {
                network.link_down(at(2 + 2 * u64::from(port)), (host, port), at(12))?;
                network.link_down(at(16), (host, port), at(22))?;
            }
            watch(network, 26, &flows)
        }
        "cables" => {
            let (mut network, fabric, flows) = pair(Some(16), None, seed)?;
            for (number, leaf) in (0..20).zip(fabric.leaves.iter().cycle()) {
                network.link_down(at(2 + u64::from(number)), (*leaf, number % 16), Time::MAX)?;
            }
            watch(network, 26, &flows)
        }
        "t0" => {
            let (mut network, fabric, flows) = pair(None, None, seed)?;
            network.switch_down(at(4), fabric.leaves[0], at(12))?;
            watch(network, 16, &flows)
        }
        "t1" => {
            let (mut network, fabric, flows) = pair(Some(16), None, seed)?;
            network.switch_down(at(4), fabric.spines[0], at(12))?;
            watch(network, 16, &flows)
        }
        "path" => {
            let (mut network, fabric, flows) = pair(Some(2), Some(1), seed)?;
            for leaf in &fabric.leaves {
                network.link_from((*leaf, 0))?.loss = LossModel::Bernoulli(u32::MAX / 5);
            }
            watch(network, 16, &flows)
        }
        "incast" | "balance" => {
            let speed = Speed::gbps(400);
            let config = mrc(1, speed, EVS);
            let shape = shape(1, speed, (4, 4, 4));
            let (mut network, fabric) = fabric(shape, config, seed, |_| ())?;
            let hosts = &fabric.hosts;
            let flows = if what == "balance" {
                (0..8).map(|host| (hosts[host], hosts[host + 8])).collect()
            } else {
                // hosts 0 to 3 share a rack: 0 is the target, 1 the victim's
                let mut flows = vec![(hosts[4], hosts[1])];
                flows.extend(hosts[5..12].iter().map(|from| (*from, hosts[0])));
                flows
            };
            for (number, (from, to)) in (0..).zip(&flows) {
                let flow = Flow::new(*to, 0, ENDLESS);
                network.start(at(2 * number), *from, flow)?;
            }
            watch(network, options.number("steps", 24)?, &flows)
        }
        "ring" => {
            let (bytes, permille) = (
                options.number("megabytes", 64)? << 20,
                options.number("permille", 0)?,
            );
            let loss = LossModel::Bernoulli(((permille << 32) / 1_000) as u32);
            let config = mrc(4, PORT, EVS / 4);
            let (leaves, spines, per_leaf) = (4, 64, 16);
            let members = leaves * per_leaf;
            let (steps, window) = (2 * (members - 1), options.number("window", 1)?);
            // the next member is under the next T0, so every chunk crosses a T1
            let next = |host: u32| match host + per_leaf {
                next if next < members => next,
                last => (last - members + 1) % per_leaf,
            };
            let ring = |host| {
                let prev = (0..members).find(|prev| next(*prev) == host);
                let ends = [prev.expect("a ring"), next(host)].map(HostId);
                let chunk = bytes / u64::from(members);
                RingAllReduce::new(ends, chunk, steps, Duration::ZERO).window(window as u32)
            };
            let shape = shape(4, PORT, (leaves, spines, per_leaf));
            let (mut network, fabric) = fabric(shape, config, seed, ring)?;
            for host in &fabric.hosts {
                // what comes in at the NIC, so a packet meets it once, and its ACK once
                for port in 0..4 {
                    let leaf = network.address(*host, port).ok_or("no such port")?;
                    network.link_from(leaf)?.loss = loss;
                }
                network.start(Time::ZERO, *host, ())?;
            }
            let (inputs, _) = network.build()?;
            let mut run = Parallel::new(inputs, 1);
            let mut trace = Vec::new();
            run.run(Time::MAX, &mut trace)?;
            let took = trace.iter().filter_map(|(_, _, record)| match record {
                Record::App(Completion { cct, .. }) => Some(*cct),
                _ => None,
            });
            let took: Vec<_> = took.collect();
            if took.len() != members as usize {
                return Err(format!("{} of {members} members completed", took.len()).into());
            }
            let took = took.into_iter().max().expect("64 members");
            let sent = bytes / u64::from(members) * u64::from(steps);
            println!(
                "{} MB, {permille} in 1,000 lost: {:.1} Gb/s, {:.3} ms, {} events",
                bytes >> 20,
                sent as f64 * 8_000.0 / took.as_ps() as f64,
                took.as_ps() as f64 / 1e9,
                run.events()
            );
            Ok(())
        }
        _ => Err(USAGE.into()),
    }
}
