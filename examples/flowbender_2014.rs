//! long flows between two racks (Kabbani et al., CoNEXT 2014, Section 4.2.2):
//!   cargo run --release --features mimalloc --example flowbender_2014 -- [flows=8] [lb=flowbender]
//!
//! flows of 250 MB (mb=250) from the 8 servers of one ToR to those of a ToR in another pod, over
//! 8 routes of 10 Gb/s that have no link in common. lb is flowbender or ecmp. losses are
//! repaired by RACK, or as in recovery=newreno. prints the mean and the longest FCT over runs=10
//! with seeds from seed=1 on

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::paths::Repathing;
use margay::model::presets::flowbender_2014::{
    FABRIC_LINK, FLOWBENDER, HOST_LINK, LATENCY, MARKING, PATHS, TCP,
};
use margay::model::tcp::{Algorithm, Config, Record as Told, Recovery, Tcp};
use margay::model::{Flow, HostId, Network, Queue, Record, SwitchId};
use options::Options;
use std::error::Error;

type Fail = Box<dyn Error>;

/// with FlowBender, or without
type Transport = Tcp<Algorithm, Option<Repathing>>;

const SERVERS: usize = 8;

/// a ToR with its servers, and an aggregation switch on the way to each core switch
fn rack(
    network: &mut Network<Transport>,
    cores: &[SwitchId],
    (config, repathing): (Config, Option<Repathing>),
) -> Result<Vec<HostId>, Fail> {
    let queue = Queue::new(1 << 30);
    let marking = Some(MARKING);
    let (marks, own) = ([Queue { marking, ..queue }], [queue]);
    let tor = network.switch(LATENCY);
    for core in cores {
        let aggregation = network.switch(LATENCY);
        network.link(tor, aggregation, FABRIC_LINK, &marks)?;
        network.link(aggregation, *core, FABRIC_LINK, &marks)?;
    }
    let host = |_| {
        let tcp = Tcp::with_paths(config, Algorithm::RENO, repathing);
        network.host(tor, HOST_LINK, (&marks, &own), tcp, ())
    };
    Ok((0..SERVERS).map(host).collect::<Result<_, _>>()?)
}

fn ms(span: Duration) -> f64 {
    span.as_ps() as f64 / 1e9
}

/// the mean, and in brackets the range
fn range(values: impl Iterator<Item = f64>) -> String {
    let values: Vec<f64> = values.collect();
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    let least = values.iter().copied().fold(f64::MAX, f64::min);
    let most = values.iter().copied().fold(0.0, f64::max);
    format!("{mean:.0} ms ({least:.0} to {most:.0})")
}

fn main() -> Result<(), Fail> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let options = Options::new(&words, "flows lb mb recovery runs seed threads")?;
    let recovery = match options.word("recovery") {
        None | Some("rack") => Recovery::Rack,
        Some("newreno") => Recovery::NewReno,
        Some(other) => return Err(format!("no recovery={other}").into()),
    };
    let (repathing, protective_reroute) = match options.word("lb") {
        None | Some("flowbender") => (Some(FLOWBENDER), true),
        Some("ecmp") => (None, false),
        Some(other) => return Err(format!("no lb={other}").into()),
    };
    let config = Config {
        recovery,
        protective_reroute,
        ..TCP
    };
    let (count, size) = (
        options.number("flows", 8)? as u32,
        options.number("mb", 250)? * 1_000_000,
    );
    let first = options.number("seed", 1)?;
    let mut runs: Vec<Vec<f64>> = Vec::new();
    for seed in first..first + options.number("runs", 10)? {
        let mut network = Network::new(seed);
        let cores: Vec<_> = (0..PATHS).map(|_| network.switch(LATENCY)).collect();
        let senders = rack(&mut network, &cores, (config, repathing))?;
        let receivers = rack(&mut network, &cores, (config, repathing))?;
        for id in 0..count {
            let at = id as usize % SERVERS;
            let dst = receivers[at];
            network.start(Time::ZERO, senders[at], Flow::new(dst, id, size))?;
        }
        let (inputs, _) = network.build()?;
        let mut trace = Vec::new();
        Parallel::new(inputs, options.number("threads", 1)? as usize).run(Time::MAX, &mut trace)?;
        let fct = |(.., record): &(_, _, _)| match record {
            Record::Transport(Told::Completion { fct, .. }) => Some(ms(*fct)),
            _ => None,
        };
        runs.push(trace.iter().filter_map(fct).collect());
    }
    let mean = |run: &Vec<f64>| run.iter().sum::<f64>() / run.len() as f64;
    let longest = |run: &Vec<f64>| run.iter().copied().fold(0.0, f64::max);
    println!(
        "{count} flows: mean FCT {}, longest {}",
        range(runs.iter().map(mean)),
        range(runs.iter().map(longest))
    );
    Ok(())
}
