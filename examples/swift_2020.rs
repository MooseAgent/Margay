//! Swift (Kumar et al., SIGCOMM 2020) on a fat tree, with htsim's numbers and htsim's
//! connection matrices:
//!   cargo run --release --features mimalloc --example swift_2020 -- 4 incast.cm [gbps=100] [initial=15] [threads=1]
//! prints when each flow was acknowledged in full, as htsim's htsim_swift does. flow n of the
//! matrix takes path n, and no queue is ever full

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::presets::csg_htsim_841d9e7::{SWIFT, swift};
use margay::model::program::telemetry::Telemetry;
use margay::model::roce::Record;
use margay::model::roce::swift::{Config, Swift};
use margay::model::workload::{Arrival, connection_matrix};
use margay::model::{
    FatTree, Flow, Link, Multipath, Network, Queue, Rate, Record as Entry, Roce, Speed,
};
use options::Options;
use std::error::Error;

const QUEUE: [Queue; 1] = [Queue::new(u64::MAX)];

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().collect();
    let [_, k, matrix, rest @ ..] = &args[..] else {
        return Err(
            "usage: swift_2020 <k> <connection matrix> [gbps=100] [initial=15] [threads=1]".into(),
        );
    };
    let options = Options::new(rest, "gbps initial threads")?;
    let gbps = options.number("gbps", 100)?;
    // 1 us a link, no IFG between packets, no switch latency: htsim's defaults
    let link = Link::new(Speed::gbps(gbps), Duration::from_us(1));
    let mut network = Network::with_program(1, Telemetry);
    network.multipath(Multipath::SourceRouting);
    let control = Swift::new(Config {
        initial_window: options.number("initial", 15)? as f64,
        ..swift(Rate::gbps(gbps))
    });
    let host = |_| (Roce::new(SWIFT, control.clone()), ());
    let k = k.parse()?;
    let tree = FatTree {
        k,
        hosts_per_edge: k / 2,
        latency: Duration::ZERO,
        host_link: link,
        fabric_link: link,
        switch_queues: &QUEUE,
        host_queues: &QUEUE,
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
    let mut ended = 0;
    for (time, _, record) in &trace {
        if let Entry::Transport(Record::Completion { flow, .. }) = record {
            let Arrival { src, dst, .. } = flows[*flow as usize];
            let micros = time.as_ps() as f64 / 1e6;
            println!("swift::Flow swift_{src}_{dst} finished at {micros:.3}");
            ended += 1;
        }
    }
    if ended < flows.len() {
        return Err(format!("{ended} of {} flows completed", flows.len()).into());
    }
    println!("flows {} events {}", flows.len(), run.events());
    Ok(())
}
