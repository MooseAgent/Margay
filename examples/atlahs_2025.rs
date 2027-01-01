//! a schedule in GOAL's text form over a network without queues, as LogGOPSim replays it: a message
//! takes `L` ns on its way, and a CPU `o` ns at each end. a send of up to `S` bytes has ended as it
//! leaves:
//!   cargo run --release --features mimalloc --example atlahs_2025 -- ring.goal [L=2500] [o=1500] [S=65535] [threads=1]
//! prints when the last operation of each rank ends, in ns

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::{
    HostId, Link, Network, OpenLoop, OperationGraph, Queue, Record, Speed, open_loop,
};
use options::Options;
use std::collections::BTreeMap;
use std::error::Error;

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [schedule, rest @ ..] = &args[..] else {
        return Err("usage: atlahs_2025 <schedule> [L=2500] [o=1500] [S=65535] [threads=1]".into());
    };
    let options = Options::new(rest, "L o S threads")?;
    let latency = Duration::from_ns(options.number("L", 2_500)?);
    let overhead = Duration::from_ns(options.number("o", 1_500)?);
    let eager = options.number("S", 65_535)?;

    let text = std::fs::read_to_string(schedule)?;
    let mut words = text.split_whitespace();
    let ranks = words.find(|word| *word == "num_ranks").and(words.next());
    let ranks = 0..ranks.ok_or("no num_ranks")?.parse()?;
    let graphs = OperationGraph::read_goal(&text, &ranks.map(HostId).collect::<Vec<_>>())?;

    let mut network = Network::new(1);
    let switch = network.switch(Duration::ZERO);
    // half of the latency on each of the two links, where a byte takes 1 ps
    let half = Duration::from_ps(latency.as_ps() / 2);
    let link = Link::new(Speed::per_byte(Duration::from_ps(1)), half);
    let queues = [Queue::new(u64::MAX)];
    let transport = OpenLoop::new(open_loop::Config {
        mss: 1 << 15,
        header_size: 0,
        class: 0,
        spray: false,
    });
    for graph in graphs {
        let graph = graph.overhead(overhead).eager(eager);
        let host = network.host(switch, link, (&queues, &queues), transport.clone(), graph)?;
        network.start(Time::ZERO, host, ())?;
    }
    let (inputs, nodes) = network.build()?;
    let mut trace = Vec::new();
    let mut run = Parallel::new(inputs, options.number("threads", 1)? as usize);
    run.run(Time::MAX, &mut trace)?;

    let ends = trace
        .iter()
        .filter_map(|(time, node, record)| match record {
            Record::App(_) => Some((*node, *time)),
            _ => None,
        });
    let last: BTreeMap<_, _> = ends.collect();
    for (rank, node) in nodes.hosts.iter().enumerate() {
        let last = last.get(node).copied().unwrap_or(Time::ZERO);
        println!("Host {rank}: {}", last.as_ps() / 1_000);
    }
    let graphs = nodes.hosts.iter().filter_map(|node| run.node(*node).host());
    match graphs.map(|host| u64::from(host.app().unfinished())).sum() {
        0 => Ok(()),
        left => Err(format!("{left} operations wait for something that does not come").into()),
    }
}
