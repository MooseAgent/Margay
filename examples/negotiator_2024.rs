//! NegotiaToR (Liang et al., SIGCOMM 2024) between 128 ToRs, with the flow sizes of a Hadoop
//! cluster (Tables 2 to 4):
//!   cargo run --release --features mimalloc --example negotiator_2024 -- [fabric=parallel load=100]
//! prints the 99th percentile and the mean of the FCT of flows below 10 kB, in us and in epochs,
//! the goodput as a share of the 400 Gb/s of a ToR's servers, and the share of grants that are
//! accepted. `fabric=thin-clos`: AWGRs of 16 ports. `pb=0`: no data in the predefined phase.
//! `pq=0`: one queue for all flows. flows arrive for `ms=30`, bring `permille=904` of the load,
//! and have `mb=10` MB at most. `threads=1`, `seed=1`

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::Negotiator;
use margay::model::presets::negotiator_2024::{
    FLOW_SIZES, HOST_RATE, LINK, PARALLEL, THIN_CLOS, without_piggybacking,
};
use margay::model::workload::{FlowSizeCdf, poisson};
use margay::model::{Flow, HostId, Rate, Record};
use options::Options;
use std::error::Error;

fn main() -> Result<(), Box<dyn Error>> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let options = Options::new(&words, "fabric load pb pq ms permille mb threads seed")?;
    let mut config = match options.word("fabric").unwrap_or("parallel") {
        "parallel" => PARALLEL,
        "thin-clos" => THIN_CLOS,
        other => return Err(format!("fabric={other}: not parallel or thin-clos").into()),
    };
    if options.number("pb", 1)? == 0 {
        config = without_piggybacking(config);
    }
    if options.number("pq", 1)? == 0 {
        config.demotion_thresholds = &[];
    }
    let (load, ms) = (options.number("load", 100)?, options.number("ms", 30)?);
    let (seed, permille) = (options.number("seed", 1)?, options.number("permille", 904)?);
    let until = Time::ZERO + Duration::from_ms(ms);
    let offered = Rate(HOST_RATE.0 / 100_000 * load * permille);

    let mut network = Negotiator::network(config, LINK, seed)?;
    let largest = options.number("mb", 10)? * 1_000_000;
    let mut points = FLOW_SIZES.points().to_vec();
    points.retain(|(size, _)| *size < largest);
    points.push((largest, 10_000));
    let sizes = FlowSizeCdf::new(&points)?;
    let flows = poisson(seed, config.tors, sizes, offered, until);
    for (id, flow) in (0..).zip(&flows) {
        network.start(
            flow.start,
            HostId(flow.src),
            Flow::new(HostId(flow.dst), id, flow.size),
        )?;
    }
    let (inputs, nodes) = network.build()?;
    let mut run = Parallel::new(inputs, options.number("threads", 1)? as usize);
    let mut trace = Vec::new();
    run.run(until, &mut trace)?;

    let mut fcts: Vec<f64> = trace
        .iter()
        .filter_map(|(.., record)| match record {
            Record::Transport(done) if done.size < 10_000 => Some(done.fct.as_ps() as f64 / 1e6),
            _ => None,
        })
        .collect();
    fcts.sort_by(f64::total_cmp);
    let last = fcts[(fcts.len() * 99).div_ceil(100) - 1];
    let mean = fcts.iter().sum::<f64>() / fcts.len() as f64;
    let epoch = config.epoch().as_ps() as f64 / 1e6;
    let (mut bytes, mut grants, mut matches) = (0, 0, 0);
    for host in &nodes.hosts {
        let tor = run.node(*host).host().ok_or("a ToR")?.transport();
        bytes += tor.received();
        (grants, matches) = (grants + tor.grants(), matches + tor.matches());
    }
    let most = HOST_RATE.0 as f64 / 8.0 * ms as f64 / 1e3 * f64::from(config.tors);
    println!(
        "FCT {last:.1} us at the 99th percentile, {mean:.1} us on average: {:.1} and {:.1} epochs. goodput {:.1}%, {:.1}% of grants accepted, {} flows",
        last / epoch,
        mean / epoch,
        bytes as f64 / most * 100.0,
        matches as f64 / grants as f64 * 100.0,
        flows.len(),
    );
    Ok(())
}
