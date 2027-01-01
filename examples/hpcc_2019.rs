//! the input files of the HPCC authors' simulator (Li et al., SIGCOMM 2019), and of those
//! made from it:
//!   cargo run --release --features mimalloc --example hpcc_2019 -- TOPOLOGY FLOWS ALGORITHM [until=20000] [seed=1] [threads=1] [ack=0] [ns=0]
//!   cargo run --release --features mimalloc --example hpcc_2019 -- TOPOLOGY flows [load=50] [us=2000] [seed=1]
//! TOPOLOGY and FLOWS are in the format of its `mix/fat.txt` and `mix/flow.txt`. ALGORITHM
//! is hpcc, dcqcn, timely or dctcp, with the settings of its `run.py`. `ack=1` puts the ACKs
//! of DCQCN and TIMELY in the class of data, as switches there do. `ns=1` has links as fast as
//! there, where time is in whole ns: 1,048 bytes take 83 at 100 Gb/s. runs until `until`
//! microseconds and prints a line for each flow that ended, as its `fct.txt` has them:
//! source, destination, size, start and FCT in nanoseconds, and the least FCT there can be.
//! the second form prints FLOWS: web search sizes arriving as a Poisson process for `us`
//! microseconds from 100 on, at `load` percent of each host's link

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::Rate;
use margay::model::presets::hpcc_2019 as preset;
use margay::model::presets::ns3_datacenter_4dd55d8::{
    ACK_SIZE, HEADER_SIZE, MSS, TELEMETRY_ACK_SIZE, TELEMETRY_SIZE, TIMESTAMP_SIZE,
};
use margay::model::program::telemetry::Telemetry;
use margay::model::roce::CongestionControl;
use margay::model::roce::{self, Config, dcqcn, dctcp, hpcc, timely};
use margay::model::workload::{self, Arrival};
use margay::model::{Cable, Flow, Link, Marking, Network, Queue, Record, Roce, Speed, Topology};
use options::Options;
use std::collections::BTreeMap;
use std::error::Error;

type Fail = Box<dyn Error>;

/// source, destination, bytes, start in nanoseconds
type Asked = (u32, u32, u64, u64);

/// the speed of the slowest cable
fn nic(topology: &Topology) -> Result<u64, Fail> {
    let speeds = topology.cables.iter().map(|cable| cable.gbps);
    Ok(speeds.min().ok_or("no cables")?)
}

fn flows(text: &str) -> Result<Vec<Asked>, Fail> {
    let flow = |line: &str| -> Result<_, Fail> {
        let words: Vec<&str> = line.split_whitespace().collect();
        let [from, to, _, _, size, start] = words[..] else {
            return Err(format!("not a flow: {line}").into());
        };
        let start = (start.parse::<f64>()? * 1e9).round() as u64;
        Ok((from.parse()?, to.parse()?, size.parse()?, start))
    };
    let lines = text.lines().skip(1);
    let flows = lines.filter(|line| !line.trim().is_empty()).map(flow);
    let mut flows: Vec<Asked> = flows.collect::<Result<_, _>>()?;
    // the ids of a host go up with time
    flows.sort_by_key(|(.., start)| *start);
    Ok(flows)
}

/// at which a full packet takes whole ns, to the nearest ps a byte
fn whole_ns(speed: Speed, bytes: u64) -> Speed {
    let ns = speed.time(bytes).as_ps() / 1_000;
    Speed::per_byte(Duration::from_ps((ns * 1_000 + bytes / 2) / bytes))
}

fn run<C: CongestionControl + Send>(
    (topology, flows): (&Topology, &[Asked]),
    (config, control): (Config, C),
    marking: fn(u64) -> Marking,
    (until, seed, threads, in_ns): (Time, u64, usize, bool),
) -> Result<(), Fail>
where
    C::Telemetry: Send,
{
    let mut network = Network::with_program(seed, Telemetry);
    network.buffer(preset::buffer(nic(topology)?));
    let wire = |cable: &Cable| {
        let speed = match in_ns {
            true => whole_ns(
                Speed::gbps(cable.gbps),
                (config.mss + config.header_size).into(),
            ),
            false => Speed::gbps(cable.gbps),
        };
        let link = Link::new(speed, cable.delay);
        let data = Queue {
            marking: Some(marking(cable.gbps)),
            ..Queue::new(u64::MAX)
        };
        let queues = vec![Queue::new(u64::MAX), data];
        (link, queues.clone(), queues)
    };
    let hosts = topology.build(&mut network, wire, |_| {
        (Roce::new(config, control.clone()), ())
    })?;
    let host = |node: &u32| {
        let host = hosts.get(*node as usize).copied().flatten();
        host.ok_or(format!("{node} is no host"))
    };
    let mut started = Vec::new();
    for (id, (from, to, size, start)) in (0..).zip(flows) {
        let flow = Flow::new(host(to)?, id, *size);
        network.start(Time::ZERO + Duration::from_ns(*start), host(from)?, flow)?;
        started.push((*from, *to, *size, *start));
    }
    let (inputs, _) = network.build()?;
    let mut trace = Vec::new();
    Parallel::new(inputs, threads).run(until, &mut trace)?;
    let mut paths: BTreeMap<u32, Vec<_>> = BTreeMap::new();
    let mut ended = 0;
    for (_, _, record) in trace {
        let Record::Transport(roce::Record::Completion {
            flow, size, fct, ..
        }) = record
        else {
            continue;
        };
        let (from, to, _, start) = started[flow as usize];
        let paths = paths.entry(from).or_insert_with(|| topology.paths(from));
        let path = paths[to as usize].ok_or("no path")?;
        // the round trip of one packet, and every byte with its headers on the slowest link
        let bytes = size + size.div_ceil(MSS.into()) * u64::from(HEADER_SIZE);
        let least = path.delay + path.time(MSS.into()) + Speed::gbps(path.gbps).time(bytes);
        println!(
            "{from} {to} {size} {start} {} {}",
            fct.as_ps() / 1_000,
            least.as_ps() / 1_000
        );
        ended += 1;
    }
    eprintln!("{ended} of {} flows completed", started.len());
    Ok(())
}

/// writes flows in the format it reads
fn generate(topology: &Topology, nic: u64, (load, us, seed): (u64, u64, u64)) {
    let hosts: Vec<usize> = (0..topology.switches.len())
        .filter(|node| !topology.switches[*node])
        .collect();
    let until = Time::ZERO + Duration::from_us(us);
    let offered = Rate(Rate::gbps(nic).0 / 100 * load);
    let flows = workload::poisson(seed, hosts.len() as u32, preset::WEB_SEARCH, offered, until);
    println!("{}", flows.len());
    for Arrival {
        start,
        src,
        dst,
        size,
    } in flows
    {
        let (from, to) = (hosts[src as usize], hosts[dst as usize]);
        // a priority group and a port, which margay does not read
        println!(
            "{from} {to} 3 100 {size} {:.9}",
            start.as_ps() as f64 / 1e12 + 1e-4
        );
    }
}

fn main() -> Result<(), Fail> {
    let args: Vec<String> = std::env::args().collect();
    let [_, cables, given, rest @ ..] = &args[..] else {
        return Err("usage: hpcc_2019 <topology> <flows> <algorithm> [until=20000] [seed=1] [threads=1] [ack=0] [ns=0], \
                    or <topology> flows [load=50] [us=2000] [seed=1]".into());
    };
    let topology = Topology::read(&std::fs::read_to_string(cables)?)?;
    let nic = nic(&topology)?;
    if given == "flows" {
        let options = Options::new(rest, "load us seed")?;
        generate(
            &topology,
            nic,
            (
                options.number("load", 50)?,
                options.number("us", 2_000)?,
                options.number("seed", 1)?,
            ),
        );
        return Ok(());
    }
    let (algorithm, rest) = rest.split_first().ok_or("which algorithm?")?;
    let options = Options::new(rest, "until seed threads ack ns")?;
    let acks_first = options.number("ack", 0)? == 0;
    let flows = flows(&std::fs::read_to_string(given)?)?;
    let how = (
        Time::ZERO + Duration::from_us(options.number("until", 20_000)?),
        options.number("seed", 1)?,
        options.number("threads", 1)? as usize,
        options.number("ns", 0)? != 0,
    );
    // the longest round trip between two hosts, as that simulator works it out
    let first = topology.switches.iter().position(|switch| !switch);
    let paths = topology.paths(first.ok_or("no host")? as u32);
    let hosts = paths.iter().zip(&topology.switches);
    let base_rtt = (hosts.filter(|(_, switch)| !**switch))
        .filter_map(|(path, _)| path.map(|path| path.delay + path.time(MSS.into())))
        .max()
        .ok_or("no path")?;
    let (line, with) = (Rate::gbps(nic), (&topology, &flows[..]));
    match algorithm.as_str() {
        "hpcc" => {
            let config = preset::roce(
                HEADER_SIZE + TELEMETRY_SIZE,
                TELEMETRY_ACK_SIZE,
                true,
                false,
            );
            let control = hpcc::Hpcc::new(preset::hpcc(line, base_rtt));
            run(with, (config, control), preset::marking, how)
        }
        "dcqcn" => {
            let config = preset::roce(HEADER_SIZE, ACK_SIZE, false, acks_first);
            run(
                with,
                (config, dcqcn::Dcqcn::new(preset::dcqcn(line))),
                preset::marking,
                how,
            )
        }
        "timely" => {
            let config = preset::roce(HEADER_SIZE + TIMESTAMP_SIZE, ACK_SIZE, false, acks_first);
            run(
                with,
                (config, timely::Timely::new(preset::timely(line))),
                preset::marking,
                how,
            )
        }
        "dctcp" => {
            let config = preset::roce(HEADER_SIZE, ACK_SIZE, false, false);
            let control = dctcp::Dctcp::new(preset::dctcp(line, base_rtt));
            run(with, (config, control), preset::dctcp_marking, how)
        }
        other => Err(format!("no algorithm {other}").into()),
    }
}
