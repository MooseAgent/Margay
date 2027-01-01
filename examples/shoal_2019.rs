//! flows in a rack with Shoal (Shrivastav et al., NSDI 2019):
//!   cargo run --release --features mimalloc --example shoal_2019 -- [nodes=512] [load=50] [count=100000] [seed=1] [threads=1] [write=FILE] [flows=FILE] [each=0]
//!   ... pairs=N [size=10000000] [nodes=512] ...
//!   ... incast=N [size=130000] [nodes=512] ...
//! `count` flows start as a Poisson process, each from a node at random to another one. their
//! sizes are of a Pareto distribution with a shape of 1.05 and a mean of 100 kB, and `load` is in
//! percent of the links of all nodes. with `pairs` so many nodes at random send `size` bytes at
//! once, each to another one of them, and with `incast` so many send to one.
//! `write` puts the flows into FILE as the simulator of Shoal's authors reads them, a line
//! `id,from,to,cells,slot` for each, and `flows` takes them from such a file.
//! prints the FCT of flows up to 100 kB, the goodput of those from 1 MB, when the last one ends and
//! how many cells waited. `each=1` prints a line `from to cells slots` for each flow

mod options;

use margay::kernel::{Duration, NodeId, Parallel, Time};
use margay::model::presets::shoal_2019::{LINK, SHOAL};
use margay::model::workload::exponential;
use margay::model::{Flow, HostId, Random, Record, Shoal, shoal};
use options::Options;
use std::error::Error;
use std::fmt::Write;

type Fail = Box<dyn Error>;

/// Pareto, in bytes
const SHAPE: f64 = 1.05;
const MEAN: f64 = 100_000.0;

/// from, to, cells, and the slot before which it starts
type Row = (u32, u32, u64, u64);

fn poisson(nodes: u32, load: f64, count: u64, seed: u64) -> Vec<Row> {
    let mut random = Random::new(seed, 0, 20);
    let uniform = |random: &mut Random| (random.next() >> 11) as f64 / (1u64 << 53) as f64;
    let payload = u64::from(SHOAL.cell_size - SHOAL.header_size);
    let bytes_a_second = 100e9 / 8.0 * f64::from(nodes) * load / 100.0;
    let gap = Duration::from_ps((MEAN / bytes_a_second * 1e12) as u64);
    let mut now = Time::ZERO;
    let row = |_| {
        now = now + exponential(gap, &mut random);
        let size = MEAN * (SHAPE - 1.0) / SHAPE / (1.0 - uniform(&mut random)).powf(1.0 / SHAPE);
        let from = random.below(nodes.into()) as u32;
        let to = (from + 1 + random.below(u64::from(nodes) - 1) as u32) % nodes;
        let cells = (size as u64).div_ceil(payload).max(1);
        (from, to, cells, now.as_ps().div_ceil(SHOAL.slot.as_ps()))
    };
    (0..count).map(row).collect()
}

/// nodes in random order, each of which sends to the next of the first `count`
fn pairs(nodes: u32, count: u32, cells: u64, seed: u64) -> Vec<Row> {
    let mut random = Random::new(seed, 0, 21);
    let mut order: Vec<u32> = (0..nodes).collect();
    for left in (1..order.len()).rev() {
        order.swap(left, random.below(left as u64 + 1) as usize);
    }
    let to = |from: u32| order[(from + 1) as usize % count.max(2) as usize];
    (0..count)
        .map(|from| (order[from as usize], to(from), cells, 0))
        .collect()
}

fn read(text: &str) -> Result<Vec<Row>, Fail> {
    let row = |line: &str| -> Result<Row, Fail> {
        let fields: Vec<&str> = line.split(',').collect();
        let &[_, from, to, cells, slot] = &fields[..] else {
            return Err(line.into());
        };
        Ok((from.parse()?, to.parse()?, cells.parse()?, slot.parse()?))
    };
    text.lines().map(row).collect()
}

fn main() -> Result<(), Fail> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let options = Options::new(
        &words,
        "nodes load count seed threads write flows each pairs incast size",
    )?;
    let config = shoal::Config {
        nodes: options.number("nodes", SHOAL.nodes.into())? as u32,
        ..SHOAL
    };
    let (slot, payload) = (
        config.slot,
        u64::from(config.cell_size - config.header_size),
    );
    let seed = options.number("seed", 1)?;
    let cells = |size: u64| Ok::<u64, Fail>(options.number("size", size)?.div_ceil(payload));
    let some = |name| Ok::<u32, Fail>(options.number(name, 0)? as u32);
    let rows = match options.word("flows") {
        Some(path) => read(&std::fs::read_to_string(path)?)?,
        None if some("pairs")? > 0 => pairs(config.nodes, some("pairs")?, cells(10_000_000)?, seed),
        None if some("incast")? > 0 => {
            let cells = cells(130_000)?;
            (1..=some("incast")?)
                .map(|from| (from, 0, cells, 0))
                .collect()
        }
        None => {
            let (load, count) = (
                options.number("load", 50)?,
                options.number("count", 100_000)?,
            );
            poisson(config.nodes, load as f64, count, seed)
        }
    };
    if let Some(path) = options.word("write") {
        let mut text = String::new();
        for (id, (from, to, cells, slot)) in rows.iter().enumerate() {
            writeln!(text, "{id},{from},{to},{cells},{slot}")?;
        }
        std::fs::write(path, text)?;
    }
    let mut network = Shoal::network(config, LINK, 1)?;
    for (id, (from, to, cells, at)) in (0..).zip(&rows) {
        let flow = Flow::new(HostId(*to), id, cells * payload);
        network.start(Time::ZERO + slot * *at, HostId(*from), flow)?;
    }
    let (inputs, nodes) = network.build()?;
    let mut run = Parallel::new(inputs, options.number("threads", 1)? as usize);
    let mut trace = Vec::new();
    run.run(Time::MAX, &mut trace)?;
    let ended: Vec<(HostId, NodeId, u64, Duration)> = (trace.into_iter())
        .filter_map(|(_, to, record)| match record {
            Record::Transport(shoal::Completion { src, size, fct, .. }) => {
                Some((src, to, size, fct))
            }
            _ => None,
        })
        .collect();
    if ended.len() != rows.len() {
        return Err(format!("{} of {} flows ended", ended.len(), rows.len()).into());
    }
    if options.number("each", 0)? == 1 {
        for (src, to, size, fct) in &ended {
            let to = nodes.hosts.iter().position(|node| node == to);
            let (to, slots) = (to.ok_or("no host")?, fct.as_ps() / slot.as_ps());
            println!("{} {to} {} {slots}", src.0, size / payload);
        }
    }
    let mut short: Vec<Duration> = (ended.iter().filter(|flow| flow.2 <= 100_000))
        .map(|flow| flow.3)
        .collect();
    short.sort();
    let long = ended.iter().filter(|flow| flow.2 >= 1_000_000);
    let goodput: Vec<f64> = long
        .map(|(.., size, fct)| *size as f64 * 8e3 / fct.as_ps() as f64)
        .collect();
    let us = |time: Duration| time.as_ps() as f64 / 1e6;
    let mean = |values: &[f64]| values.iter().sum::<f64>() / values.len().max(1) as f64;
    let transports = || {
        run.nodes()
            .filter_map(|node| Some(node.host()?.transport()))
    };
    println!(
        "{} flows, the last ends after {:.2} us",
        ended.len(),
        us(run.now() - Time::ZERO)
    );
    if !short.is_empty() {
        let quantile = |share: usize| us(short[(short.len() - 1) * share / 1_000]);
        println!(
            "FCT up to 100 kB, us: mean {:.2} p99 {:.2} p99.9 {:.2}",
            mean(&short.iter().map(|time| us(*time)).collect::<Vec<_>>()),
            quantile(990),
            quantile(999),
        );
    }
    if !goodput.is_empty() {
        println!("goodput from 1 MB, Gb/s: mean {:.1}", mean(&goodput));
    }
    println!(
        "most cells in a queue {}, at a node {}",
        transports().map(Shoal::max_queue_length).max().unwrap_or(0),
        transports().map(Shoal::max_queued).max().unwrap_or(0),
    );
    Ok(())
}
