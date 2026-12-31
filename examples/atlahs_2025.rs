//! a schedule in GOAL's text form, on a network where a message takes `L` and hosts `o` for each, as
//! in LogGOPSim:
//!   cargo run --release --features mimalloc --example atlahs_2025 -- ring.goal [L=2500] [o=1500] [S=65535]
//! prints when each rank has ended, in ns

mod options;

use margay::kernel::{Duration, Sequential, Time};
use margay::model::{
    HostId, Link, Network, OpenLoop, OperationGraph, Queue, Record, Speed, open_loop,
};
use options::Options;
use std::error::Error;

/// a message of one byte takes 1 ps, twice
const LINK: Speed = Speed::per_byte(Duration::from_ps(1));

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [goal, rest @ ..] = &args[..] else {
        return Err("usage: atlahs_2025 <schedule> [L=2500] [o=1500] [S=65535]".into());
    };
    let options = Options::new(rest, "L o S")?;
    // over two links
    let half = Duration::from_ps(options.number("L", 2_500)? * 500);
    let overhead = Duration::from_ns(options.number("o", 1_500)?);
    let eager = options.number("S", 65_535)?;

    let text = std::fs::read_to_string(goal)?;
    let ranks = text
        .split_whitespace()
        .skip_while(|word| *word != "num_ranks");
    let ranks: u32 = ranks.skip(1).next().ok_or("no num_ranks")?.parse()?;
    let hosts: Vec<_> = (0..ranks).map(HostId).collect();
    let graphs = OperationGraph::read_goal(&text, &hosts)?;

    let mut network = Network::new(1);
    let switch = network.switch(Duration::ZERO);
    let queues = [Queue::new(u64::MAX)];
    for graph in graphs {
        let transport = OpenLoop::new(open_loop::Config {
            mss: 1 << 15,
            header: 0,
            class: 0,
            spray: false,
        });
        let graph = graph.overhead(overhead).eager(eager);
        let link = Link::new(LINK, half);
        let host = network.host(switch, link, (&queues, &queues), transport, graph)?;
        network.start(Time::ZERO, host, ())?;
    }
    let (inputs, nodes) = network.build()?;
    let mut trace = Vec::new();
    let mut run = Sequential::new(inputs);
    run.run(Time::MAX, &mut trace)?;
    let mut ends = vec![Time::ZERO; hosts.len()];
    for (time, node, record) in trace {
        if let Record::App(_) = record {
            let host = nodes.hosts.iter().position(|host| *host == node);
            ends[host.ok_or("no host")?] = time;
        }
    }
    for (rank, (end, host)) in ends.iter().zip(&nodes.hosts).enumerate() {
        let left = run
            .node(*host)
            .host()
            .map_or(0, |host| host.app().unfinished());
        println!(
            "Host {rank}: {}{}",
            end.as_ps() / 1_000,
            if left > 0 { " unfinished" } else { "" }
        );
    }
    Ok(())
}
