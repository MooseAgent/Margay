//! MPTCP in a fat tree (Raiciu et al., SIGCOMM 2011):
//!   cargo run --release --features mimalloc --example mptcp_2011 -- permutation 8 matrix.cm [subflows=8] [cc=lia] [from=2000] [until=6000] [each=0]
//!   cargo run --release --features mimalloc --example mptcp_2011 -- short [subflows=8] [cc=lia] [until=20000]
//! both take [mbps=100] [queue=100] [seed=1] [threads=1], with queues in packets. `cc` is lia
//! (RFC 6356), or reno, which leaves the subflows of a flow uncoupled.
//!
//! permutation: every host sends for ever to the host that its line of an htsim connection
//! matrix names. a pair has no more subflows than paths, and takes the paths that the patched
//! htsim takes. prints how the goodput between `from` and `until` ms is spread over the flows,
//! as a share of what a link can take. `each=1` prints it for each flow too, in Mb/s.
//!
//! short: 512 hosts, 4:1 oversubscribed, each sends to one other. a third of them send for
//! ever, and the others start flows of 70 kB with one subflow, five a second on average.
//! prints the FCT of these and the utilization of the links down from the core

mod options;

use margay::kernel::{Duration, NodeId, Parallel, Time};
use margay::model::presets::csg_htsim_841d9e7::TCP;
use margay::model::tcp::Algorithm;
use margay::model::tcp::mptcp::{Config, Record as Told};
use margay::model::workload::{Arrival, connection_matrix, exponential};
use margay::model::{
    Device, FatTree, Flow, Link, Mptcp, Multipath, Network, Queue, Random, Record, Speed,
};
use options::Options;
use std::error::Error;

type Fail = Box<dyn Error>;
type Run = Parallel<Device<Mptcp>>;

/// a size that no flow gets to the end of
const ENDLESS: u64 = 1 << 50;

fn congestion(options: &Options) -> Result<Algorithm, Fail> {
    match options.word("cc") {
        None | Some("lia") => Ok(Algorithm::LIA),
        Some("reno") => Ok(Algorithm::RENO),
        Some(other) => Err(format!("cc={other}: lia or reno").into()),
    }
}

/// 1 us a link, no IFG between packets: htsim's defaults
fn link(options: &Options) -> Result<Link, Fail> {
    let speed = Speed::mbps(options.number("mbps", 100)?);
    Ok(Link::new(speed, Duration::from_us(1)))
}

/// ACKs, and data. at a switch, then at a host
fn queues(options: &Options) -> Result<[[Queue; 2]; 2], Fail> {
    let packets = options.number("queue", 100)? * u64::from(TCP.mss + TCP.header_size);
    let endless = Queue::new(u64::MAX);
    Ok([[endless, Queue::new(packets)], [endless; 2]])
}

/// a path number for a subflow of flow `flow`, the same as in the patched htsim
fn path(flow: u32, subflow: u8) -> u32 {
    let number = (flow << 8 | u32::from(subflow)).wrapping_add(1);
    number.wrapping_mul(2_654_435_761) >> 16
}

fn permutation(k: u32, flows: &[Arrival], options: &Options) -> Result<(), Fail> {
    let (half, subflows) = (k / 2, options.number("subflows", 8)?);
    let config = |host| {
        let to = flows.iter().find(|flow| flow.src == host);
        let paths = to.map_or(1, |flow| match (flow.src, flow.dst) {
            (a, b) if a / half == b / half => 1,
            (a, b) if a / (half * half) == b / (half * half) => half,
            _ => half * half,
        });
        Config {
            entropy: path,
            reinjection: false,
            ..Config::new(TCP, subflows.min(paths.into()) as u8)
        }
    };
    let mut network = Network::new(1);
    network.min_packet(TCP.header_size);
    network.multipath(Multipath::SourceRouting);
    let (link, [switch, host]) = (link(options)?, queues(options)?);
    let congestion = congestion(options)?;
    let tree = FatTree {
        k,
        hosts_per_edge: k / 2,
        latency: Duration::ZERO,
        host_link: link,
        fabric_link: link,
        switch_queues: &switch,
        host_queues: &host,
    };
    let tree = tree.build(&mut network, |host| {
        (Mptcp::new(config(host), congestion), ())
    })?;
    for flow in flows {
        let (src, dst) = (tree.hosts[flow.src as usize], tree.hosts[flow.dst as usize]);
        // a host has one flow
        let (id, size) = (flow.src, ENDLESS);
        network.start(flow.start, src, Flow::new(dst, id, size))?;
    }
    let (inputs, nodes) = network.build()?;
    let mut run = Parallel::new(inputs, options.number("threads", 1)? as usize);
    let acknowledged = |run: &Run| -> Vec<u64> {
        let of = |flow: &Arrival| {
            let host = run.node(nodes.hosts[flow.src as usize]).host();
            host.map_or(0, |host| host.transport().subflow_una(flow.src).sum())
        };
        flows.iter().map(of).collect()
    };
    let (from, until) = (
        options.number("from", 2_000)?,
        options.number("until", 6_000)?,
    );
    run.run(Time::ZERO + Duration::from_ms(from), &mut ())?;
    let before = acknowledged(&run);
    run.run(Time::ZERO + Duration::from_ms(until), &mut ())?;
    let bits = |(after, before): (u64, u64)| (after - before) as f64 * 8.0;
    let ms = until
        .checked_sub(from)
        .filter(|ms| *ms > 0)
        .ok_or("until is before from")?;
    let rates = acknowledged(&run).into_iter().zip(before).map(bits);
    let rates: Vec<f64> = rates.map(|bits| bits / 1e3 / ms as f64).collect();
    if options.number("each", 0)? > 0 {
        for (flow, rate) in flows.iter().zip(&rates) {
            println!("{} {} {rate:.2}", flow.src, flow.dst);
        }
    }
    let payload = f64::from(TCP.mss) / f64::from(TCP.mss + TCP.header_size);
    let most = options.number("mbps", 100)? as f64 * payload;
    let mut shares: Vec<f64> = rates.iter().map(|rate| 100.0 * rate / most).collect();
    shares.sort_by(f64::total_cmp);
    let last = shares.len().checked_sub(1).ok_or("no flows")?;
    let at = |percent: usize| shares[last * percent / 100];
    println!(
        "goodput, % of a link: mean {:.1}, min {:.1}, 10% {:.1}, median {:.1}",
        shares.iter().sum::<f64>() / shares.len() as f64,
        at(0),
        at(10),
        at(50)
    );
    let count = |bound: f64| shares.iter().filter(|share| **share >= bound).count();
    println!(
        "of {} flows {} get 90% or more, and {} less than 50%",
        shares.len(),
        count(90.0),
        shares.len() - count(50.0)
    );
    Ok(())
}

fn short(options: &Options) -> Result<(), Fail> {
    const K: u32 = 8;
    const RACK: u32 = 16;
    const HOSTS: u32 = K * K / 2 * RACK;
    let (seed, congestion) = (options.number("seed", 1)?, congestion(options)?);
    let mut random = Random::new(seed, HOSTS, 0);
    // in a random order each sends to the next, the first third of them for ever
    let mut order: Vec<u32> = (0..HOSTS).collect();
    for last in (1..order.len()).rev() {
        order.swap(last, random.below(last as u64 + 1) as usize);
    }
    let long = &order[..order.len() / 3];
    let subflows = options.number("subflows", 8)? as u8;
    let config = |host| Config::new(TCP, if long.contains(&host) { subflows } else { 1 });
    let mut network = Network::new(seed);
    network.min_packet(TCP.header_size);
    let (link, [switch, host]) = (link(options)?, queues(options)?);
    let tree = FatTree {
        k: K,
        hosts_per_edge: RACK,
        latency: Duration::ZERO,
        host_link: link,
        fabric_link: link,
        switch_queues: &switch,
        host_queues: &host,
    };
    let tree = tree.build(&mut network, |host| {
        (Mptcp::new(config(host), congestion), ())
    })?;
    let until = Time::ZERO + Duration::from_ms(options.number("until", 20_000)?);
    let mut started = 0;
    for (at, host) in order.iter().enumerate() {
        let (src, to) = (tree.hosts[*host as usize], order[(at + 1) % order.len()]);
        let dst = tree.hosts[to as usize];
        if at < long.len() {
            // not all in the same instant
            let start = Time::ZERO + Duration::from_us(random.below(100_000));
            let (id, size) = (0, ENDLESS);
            network.start(start, src, Flow::new(dst, id, size))?;
            continue;
        }
        let mut start = Time::ZERO;
        for id in 0.. {
            start = start + exponential(Duration::from_ms(200), &mut random);
            if start >= until {
                break;
            }
            let size = 70_000;
            network.start(start, src, Flow::new(dst, id, size))?;
            started += 1;
        }
    }
    let (inputs, nodes) = network.build()?;
    let mut run = Parallel::new(inputs, options.number("threads", 1)? as usize);
    let mut trace = Vec::new();
    run.run(until, &mut trace)?;
    let done = |(_, _, record): &(Time, NodeId, _)| match record {
        Record::Transport(Told::Completion { fct, .. }) => Some(fct.as_ps() as f64 / 1e9),
        _ => None,
    };
    let fcts: Vec<f64> = trace.iter().filter_map(done).collect();
    let mean = fcts.iter().sum::<f64>() / fcts.len() as f64;
    let variance = fcts.iter().map(|fct| (fct - mean).powi(2)).sum::<f64>() / fcts.len() as f64;
    println!(
        "{} of {started} short flows completed, FCT {mean:.0} ms on average, standard deviation {:.0} ms",
        fcts.len(),
        variance.sqrt()
    );
    // every port of a core switch leads down to a pod
    let down =
        (tree.cores.iter()).flat_map(|core| run.node(nodes.switches[core.0 as usize]).ports());
    let bytes = down.map(|port| port.counters().bytes);
    let seconds = (until - Time::ZERO).as_ps() as f64 / 1e12;
    let capacity = options.number("mbps", 100)? as f64 * 1e6 / 8.0 * f64::from(K * K * K / 4);
    let used = bytes.sum::<u64>() as f64 / seconds / capacity;
    println!("core utilization {:.0}%", 100.0 * used);
    Ok(())
}

fn main() -> Result<(), Fail> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    match &words[..] {
        ["permutation", k, matrix, rest @ ..] => {
            let names = "subflows cc mbps queue from until each threads";
            let options = Options::new(rest, names)?;
            let flows = connection_matrix(&std::fs::read_to_string(matrix)?)?;
            permutation(k.parse()?, &flows, &options)
        }
        ["short", rest @ ..] => {
            let names = "subflows cc mbps queue until seed threads";
            short(&Options::new(rest, names)?)
        }
        _ => Err("mptcp_2011 permutation <k> <connection matrix> or short".into()),
    }
}
