//! NDP on a fat tree, with htsim's numbers and htsim's connection matrices:
//!   cargo run --release --features mimalloc --example ndp_2017 -- 4 perm_16n_16c_2MB.cm [seed=1] [gbps=100] [queue=15] [window=15] [threads=1]
//! prints when each flow was acknowledged in full, as htsim's htsim_ndp does.
//! any number of threads gives the same lines

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::presets::csg_htsim_841d9e7;
use margay::model::workload::{Arrival, connection_matrix};
use margay::model::{
    Device, FatTree, Flow, Link, Multipath, Ndp, Network, Queue, Random, Record, Speed, Trimming,
    ndp,
};
use options::Options;
use std::error::Error;

/// 1 us a link, no IFG between packets, no switch latency: htsim's defaults
fn link(gbps: u64) -> Link {
    Link::new(Speed::gbps(gbps), Duration::from_us(1))
}

/// `packets` of data that may be trimmed, twice that of headers
fn switch(packets: u64) -> [Queue; 2] {
    let trimming = Some(Trimming {
        size: 64,
        class: 0,
        newest: true,
        last_hop: false,
    });
    [
        Queue::new(2 * packets * 9_000),
        Queue {
            trimming,
            ..Queue::new(packets * 9_000)
        },
    ]
}

const HOST: [Queue; 2] = [Queue::new(u64::MAX); 2];

/// packets the switches trimmed, and packets they dropped
fn lost<'a>(nodes: impl Iterator<Item = &'a Device<Ndp>>) -> (u64, u64) {
    let ports = nodes
        .filter(|node| node.host().is_none())
        .flat_map(Device::ports);
    ports.fold((0, 0), |(trimmed, dropped), port| {
        let counters = port.counters();
        (trimmed + counters.trimmed, dropped + counters.dropped)
    })
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().collect();
    let [_, k, matrix, rest @ ..] = &args[..] else {
        return Err(
            "usage: ndp_2017 <k> <connection matrix> [seed=1] [gbps=100] [queue=15] \
                    [window=15] [threads=1]"
                .into(),
        );
    };
    let options = Options::new(rest, "seed gbps queue window threads")?;
    let (seed, link) = (
        options.number("seed", 1)?,
        link(options.number("gbps", 100)?),
    );
    let mut network = Network::new(seed);
    network.multipath(Multipath::SourceRouting);
    let config = ndp::Config {
        initial_window: options.number("window", 15)? as u32,
        ..csg_htsim_841d9e7::ndp(link.speed)
    };
    let host = |number| (Ndp::new(config, Random::new(seed, number, 0)), ());
    let queues = switch(options.number("queue", 15)?);
    let k = k.parse()?;
    let tree = FatTree {
        k,
        hosts_per_edge: k / 2,
        latency: Duration::ZERO,
        host_link: link,
        fabric_link: link,
        switch_queues: &queues,
        host_queues: &HOST,
    };
    let tree = tree.build(&mut network, host)?;

    let flows = connection_matrix(&std::fs::read_to_string(matrix)?)?;
    for (id, flow) in flows.iter().enumerate() {
        let (src, dst) = (tree.hosts[flow.src as usize], tree.hosts[flow.dst as usize]);
        let (id, size) = (id as u32, flow.size);
        network.start(flow.start, src, Flow::new(dst, id, size))?;
    }

    let (inputs, _) = network.build()?;
    let mut trace = Vec::new();
    let mut run = Parallel::new(inputs, options.number("threads", 1)? as usize);
    run.run(Time::MAX, &mut trace)?;
    let (trimmed, dropped) = lost(run.nodes());
    let mut ended = 0;
    for (time, _, record) in &trace {
        if let Record::Transport(ndp::Completion {
            flow,
            retransmits: again,
            ..
        }) = record
        {
            let Arrival { src, dst, .. } = flows[*flow as usize];
            let micros = time.as_ps() as f64 / 1e6;
            println!("ndp::Flow ndp_{src}_{dst} finished at {micros:.3} retransmissions {again}");
            ended += 1;
        }
    }
    if ended < flows.len() {
        return Err(format!("{ended} of {} flows completed", flows.len()).into());
    }
    println!(
        "flows {} trimmed {trimmed} dropped {dropped} events {}",
        flows.len(),
        run.events()
    );
    Ok(())
}
