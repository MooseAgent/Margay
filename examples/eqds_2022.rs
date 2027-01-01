//! EQDS on a fat tree, with htsim's numbers and htsim's connection matrices:
//!   cargo run --release --features mimalloc --example eqds_2022 -- 4 perm_16n_16c_2MB.cm [seed=1] [gbps=100] [queue=35] [window=50] [threads=1]
//! prints when each flow was acknowledged in full, as htsim's htsim_eqds does. `queue` and `window`
//! are in packets. any number of threads gives the same lines

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::paths::Spray;
use margay::model::presets::csg_htsim_841d9e7::{
    self, EQDS_EVS, EQDS_HEADER_SIZE, EQDS_MSS, EQDS_SPRAYING,
};
use margay::model::workload::{Arrival, connection_matrix};
use margay::model::{
    Device, FatTree, Flow, Link, Network, Queue, Random, Record, Speed, Trimming, Uet, uet,
};
use options::Options;
use std::error::Error;

/// bytes of a full packet
const PACKET: u64 = (EQDS_MSS + EQDS_HEADER_SIZE) as u64;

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
        Queue::new(2 * packets * PACKET),
        Queue {
            trimming,
            ..Queue::new(packets * PACKET)
        },
    ]
}

const HOST: [Queue; 2] = [Queue::new(u64::MAX); 2];

/// packets the switches trimmed, and packets they dropped
fn lost<'a>(nodes: impl Iterator<Item = &'a Device<Uet<()>>>) -> (u64, u64) {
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
            "usage: eqds_2022 <k> <connection matrix> [seed=1] [gbps=100] [queue=35] \
                    [window=50] [threads=1]"
                .into(),
        );
    };
    let options = Options::new(rest, "seed gbps queue window threads")?;
    let (seed, link) = (
        options.number("seed", 1)?,
        link(options.number("gbps", 100)?),
    );
    let mut network = Network::new(seed);
    let queue = options.number("queue", 35)?;
    let window = options.number("window", 50)? as u32 * PACKET as u32;
    let config = csg_htsim_841d9e7::eqds(link.speed, queue * PACKET, window);
    let host = |number| {
        let random = Random::new(seed, number, 0);
        let spray = Spray::new(EQDS_SPRAYING, EQDS_EVS, random);
        (Uet::new(config, (), spray), ())
    };
    let queues = switch(queue);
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
        if let Record::Transport(uet::Completion {
            flow,
            retransmits: again,
            ..
        }) = record
        {
            let Arrival { src, dst, .. } = flows[*flow as usize];
            let micros = time.as_ps() as f64 / 1e6;
            println!("Eqds_{src}_{dst} finished at {micros:.3} retransmissions {again}");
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
