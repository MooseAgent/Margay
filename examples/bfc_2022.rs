//! BFC (Goyal et al., NSDI 2022), and HPCC beside it:
//!   cargo run --release --features mimalloc --example bfc_2022 -- link [cc=bfc] [load=60] [ms=2000]
//!   cargo run --release --features mimalloc --example bfc_2022 -- flows [load=60] [incast=0] [us=2000]
//!   cargo run --release --features mimalloc --example bfc_2022 -- fabric FLOWS [cc=bfc]
//!   cargo run --release --features mimalloc --example bfc_2022 -- table FILE
//!
//! all links have 100 Gb/s and 1 us. cc is bfc, by the rules of its authors' simulator,
//! bfc-2022, by those of the paper, or hpcc. flows arrive with lognormal gaps, sigma 2, and
//! have the sizes of a Hadoop cluster at Facebook, or of sizes=FILE, a file of the directory
//! `sizeDistributions` of github.com/PlatformLab/HomaSimulation. seed=1.
//! link: a flow without an end shares a link with flows between 16 pairs of hosts (pairs=16),
//! which take `load` percent of it. prints its share, and the 99th percentile of the queueing
//! delay of flows of one packet.
//! flows: writes flows for 128 hosts, which take `load` percent of the links between leaves and
//! spines. incast=1: 100 of the hosts send 200 kB each to one, every 500 us.
//! fabric: runs them, and prints source, destination, bytes, start and FCT in ns of each.
//! table: prints the FCT slowdown by size from that output

mod options;

use margay::kernel::{Duration, NodeId, Parallel, Time};
use margay::model::presets::bfc_2022::{self, BASE_RTT, BUFFER, FABRIC, LINK, queues};
use margay::model::presets::bfc_ns3_nsdi2022_2d3a229::{BFC, ROCE};
use margay::model::presets::hpcc_2019;
use margay::model::presets::ns3_datacenter_4dd55d8::{
    HEADER_SIZE, TELEMETRY_ACK_SIZE, TELEMETRY_SIZE,
};
use margay::model::program::{Program, bfc::Bfc, telemetry::Telemetry};
use margay::model::roce::{self, Config, hpcc};
use margay::model::roce::{CongestionControl, FixedRate};
use margay::model::workload::{exponential, lognormal};
use margay::model::{Buffer, Device, Flow, LeafSpine, Network, Queue, Random, Rate, Record, Roce};
use options::Options;
use std::convert::Infallible;
use std::error::Error;

type Fail = Box<dyn Error>;

/// bytes of a full packet
const PACKET: u32 = ROCE.mss + ROCE.header_size;

/// flow sizes in steps: a size, and the share of flows up to it
struct Sizes(Vec<(u64, f64)>);

impl Sizes {
    fn read(options: &Options) -> Result<Sizes, Fail> {
        let Some(file) = options.word("sizes") else {
            let points = hpcc_2019::HADOOP.points().iter();
            return Ok(Sizes(
                points
                    .map(|(size, share)| (*size, f64::from(*share) / 1e4))
                    .collect(),
            ));
        };
        let text = std::fs::read_to_string(file)?;
        // the first line is the mean
        let step = |line: &str| -> Result<(u64, f64), Fail> {
            let (size, share) = line.trim().split_once(char::is_whitespace).ok_or(line)?;
            Ok((size.trim().parse()?, share.trim().parse()?))
        };
        Ok(Sizes(
            text.lines().skip(1).map(step).collect::<Result<_, _>>()?,
        ))
    }

    fn mean(&self) -> f64 {
        let mut before = 0.0;
        let part = |(size, share): &(u64, f64)| {
            let part = *size as f64 * (share - before);
            before = *share;
            part
        };
        self.0.iter().map(part).sum()
    }

    fn draw(&self, random: &mut Random) -> u64 {
        let share = uniform(random);
        let step = self.0.partition_point(|(_, upto)| *upto < share);
        self.0[step.min(self.0.len() - 1)].0.max(1)
    }
}

fn uniform(random: &mut Random) -> f64 {
    (random.next() >> 11) as f64 / (1u64 << 53) as f64
}

struct Start {
    at: Time,
    from: u32,
    to: u32,
    size: u64,
}

/// flows between pairs that `pair` draws, which take `gbps` together
fn arrivals(
    sizes: &Sizes,
    gbps: f64,
    until: Time,
    random: &mut Random,
    mut pair: impl FnMut(&mut Random) -> (u32, u32),
) -> Vec<Start> {
    let payload = f64::from(ROCE.mss) / f64::from(PACKET);
    let mean = sizes.mean() * 8_000.0 / (gbps * payload);
    let (mut at, mut flows) = (Time::ZERO, Vec::new());
    loop {
        at = at + Duration::from_ps((mean * lognormal(2.0, random)) as u64);
        if at >= until {
            return flows;
        }
        let (from, to) = pair(random);
        let size = sizes.draw(random);
        flows.push(Start { at, from, to, size });
    }
}

/// flows on a leaf-spine fabric
struct Scenario {
    fabric: LeafSpine<'static>,
    /// in order of time. their places are their ids
    flows: Vec<Start>,
    /// when to look at flow 0, which host 0 sends
    looks: Vec<Time>,
}

struct Seen {
    /// by flow: its FCT, if it ended
    fcts: Vec<Option<Duration>>,
    /// bytes of flow 0 acknowledged at each look
    acknowledged: Vec<u64>,
    lost: usize,
    /// most bytes that a switch had to hold
    peak: u64,
    /// headers of a packet, and bytes of an ACK
    header: u32,
    ack: u32,
}

impl Scenario {
    fn run<C, S>(
        &self,
        (config, control): (Config, C),
        (program, queues, buffer): (S, &[Queue], Buffer),
        options: &Options,
    ) -> Result<Seen, Fail>
    where
        C: CongestionControl<Telemetry: Send> + Send,
        S: Program<roce::Header<C::Telemetry>, Shim = ()>,
        S: Program<roce::Header<C::Telemetry>, Message = Infallible, Timer = Infallible>,
        S: Program<roce::Header<C::Telemetry>, Input = Infallible, Record = Infallible>,
    {
        let mut network = Network::with_program(options.number("seed", 1)?, program);
        network.buffer(Buffer {
            watermark: true,
            ..buffer
        });
        let fabric = LeafSpine {
            switch_queues: queues,
            host_queues: queues,
            ..self.fabric
        };
        let fabric = fabric.build(&mut network, |_| (Roce::new(config, control.clone()), ()))?;
        for (id, flow) in (0..).zip(&self.flows) {
            let (from, dst) = (
                fabric.hosts[flow.from as usize],
                fabric.hosts[flow.to as usize],
            );
            let size = flow.size;
            network.start(flow.at, from, Flow::new(dst, id, size))?;
        }
        let (inputs, nodes) = network.build()?;
        let mut run = Parallel::new(inputs, options.number("threads", 1)? as usize);
        let (mut trace, mut acknowledged) = (Vec::new(), Vec::new());
        for look in &self.looks {
            run.run(*look, &mut trace)?;
            let node: &Device<Roce<C>, (), S> = run.node(nodes.hosts[0]);
            let una = node.host().and_then(|host| host.transport().snd_una(0));
            acknowledged.push(una.unwrap_or(0));
        }
        let (mut fcts, mut lost) = (vec![None; self.flows.len()], 0);
        for (.., record) in &trace {
            match record {
                Record::Transport(roce::Record::Completion { flow, fct, .. }) => {
                    fcts[*flow as usize] = Some(*fct);
                }
                Record::Loss(_) => lost += 1,
                _ => {}
            }
        }
        let peak = |switch: &NodeId| run.node(*switch).switch()?.buffer_watermark();
        Ok(Seen {
            fcts,
            acknowledged,
            lost,
            peak: nodes.switches.iter().filter_map(peak).max().unwrap_or(0),
            header: config.header_size,
            ack: config.ack_size,
        })
    }

    fn with(&self, options: &Options) -> Result<Seen, Fail> {
        let line = Rate::of(LINK.speed);
        let rules = match options.word("cc") {
            None | Some("bfc") => BFC,
            Some("bfc-2022") => bfc_2022::BFC,
            Some("hpcc") => {
                let control = hpcc::Hpcc::new(hpcc::Config {
                    max_stage: 5,
                    ..hpcc_2019::hpcc(line, BASE_RTT)
                });
                let config = hpcc_2019::roce(
                    HEADER_SIZE + TELEMETRY_SIZE,
                    TELEMETRY_ACK_SIZE,
                    true,
                    false,
                );
                let pfc = Buffer {
                    size: BUFFER.size,
                    ..hpcc_2019::buffer(100)
                };
                let switch = (Telemetry, &[Queue::new(u64::MAX); 2][..], pfc);
                return self.run((config, control), switch, options);
            }
            Some(other) => return Err(format!("no cc={other}").into()),
        };
        let switch = (Bfc::new(rules), &queues(PACKET)[..], BUFFER);
        self.run((ROCE, FixedRate(line)), switch, options)
    }

    /// the FCT of a flow alone in the network
    fn alone(&self, flow: &Start, seen: &Seen) -> Duration {
        let leaf = |host| host / self.fabric.hosts_per_leaf;
        let links = if leaf(flow.from) == leaf(flow.to) {
            2
        } else {
            4
        };
        let packets = flow.size.div_ceil(ROCE.mss.into());
        let last = flow.size - (packets - 1) * u64::from(ROCE.mss) + u64::from(seen.header);
        let bytes = flow.size + packets * u64::from(seen.header);
        let wire = bytes + (links - 1) * last + links * u64::from(seen.ack);
        LINK.delay * (2 * links) + LINK.speed.time(wire)
    }
}

/// `percent` of the values are no higher
fn percentile(of: &mut [f64], percent: usize) -> f64 {
    of.sort_by(f64::total_cmp);
    of.get(of.len().saturating_sub(1) * percent / 100)
        .copied()
        .unwrap_or(f64::NAN)
}

fn us(span: Duration) -> f64 {
    span.as_ps() as f64 / 1e6
}

fn link(options: &Options) -> Result<(), Fail> {
    let sizes = Sizes::read(options)?;
    let gbps = options.number("load", 60)? as f64;
    let ms = |ms| Time::ZERO + Duration::from_ms(ms);
    let (warm, until) = (
        ms(options.number("warm", 10)?),
        ms(options.number("ms", 2_000)?),
    );
    let mut random = Random::new(options.number("seed", 1)?, 0, 0);
    // under the first leaf: the sender of the long flow, that of the probes, and the others
    let pairs = options.number("pairs", 16)?;
    let per_leaf = pairs as u32 + 2;
    let mut flows = arrivals(&sizes, gbps, until, &mut random, |random| {
        let mut one = || 2 + random.below(pairs) as u32;
        (one(), per_leaf + one())
    });
    let mut at = Time::ZERO;
    while at < until {
        at = at + exponential(Duration::from_us(20), &mut random);
        flows.push(Start {
            at,
            from: 1,
            to: per_leaf + 1,
            size: ROCE.mss.into(),
        });
    }
    flows.push(Start {
        at: Time::ZERO,
        from: 0,
        to: per_leaf,
        size: 1 << 40,
    });
    flows.sort_by_key(|flow| (flow.at, flow.from));
    let scenario = Scenario {
        fabric: LeafSpine {
            leaves: 2,
            spines: 1,
            hosts_per_leaf: per_leaf,
            ..FABRIC
        },
        flows,
        looks: vec![warm, until],
    };
    let seen = scenario.with(options)?;
    let packets = (seen.acknowledged[1] - seen.acknowledged[0]) / u64::from(ROCE.mss);
    let bytes = packets * u64::from(ROCE.mss + seen.header);
    let share = us(LINK.speed.time(bytes)) / us(until - warm);
    let probes = scenario.flows.iter().zip(&seen.fcts);
    let probes = probes.filter(|(flow, _)| flow.from == 1 && flow.at >= warm);
    let late =
        |(flow, fct): (&Start, &Option<Duration>)| Some(us((*fct)? - scenario.alone(flow, &seen)));
    let mut delays: Vec<f64> = probes.filter_map(late).collect();
    // what the other flows ask for, headers included
    let others = scenario
        .flows
        .iter()
        .filter(|flow| flow.from > 0 && flow.at >= warm);
    let bytes = |flow: &Start| {
        let packets = flow.size.div_ceil(ROCE.mss.into());
        flow.size + packets * u64::from(seen.header)
    };
    let left = 1.0 - us(LINK.speed.time(others.map(bytes).sum())) / us(until - warm);
    println!(
        "the long flow has {:.1}% of the link, and the others leave {:.1}%. 99th percentile of the queueing delay {:.1} us",
        100.0 * share,
        100.0 * left,
        percentile(&mut delays, 99)
    );
    Ok(())
}

/// flows of an incast have this size, and no others
const INCAST: u64 = 200_000;

/// writes flows for the fabric: source, destination, packets, bytes of each, start in ns
fn write_flows(options: &Options) -> Result<(), Fail> {
    let sizes = Sizes::read(options)?;
    let hosts = FABRIC.leaves * FABRIC.hosts_per_leaf;
    // the links between leaves and spines take this if all flows cross them
    let load = options.number("load", 60)? as f64 / 100.0;
    let gbps =
        load * f64::from(FABRIC.leaves * FABRIC.spines) * Rate::of(LINK.speed).0 as f64 / 1e9;
    let until = options.number("us", 2_000)?;
    let end = Time::ZERO + Duration::from_us(until);
    let mut random = Random::new(options.number("seed", 1)?, 0, 0);
    let mut flows = arrivals(&sizes, gbps, end, &mut random, |random| {
        let from = random.below(hosts.into()) as u32;
        let to = random.below(u64::from(hosts) - 1) as u32;
        (from, to + u32::from(to >= from))
    });
    let packet = u64::from(ROCE.mss);
    for flow in &mut flows {
        // whole packets, but for a flow of one, which has 100 bytes at least
        flow.size = match flow.size {
            size if size <= packet => size.max(100),
            size => (size / packet + 1) * packet,
        };
        if flow.size == INCAST {
            flow.size += packet;
        }
    }
    if options.number("incast", 0)? > 0 {
        for us in (0..until).step_by(500) {
            let mut others: Vec<u32> = (0..hosts).collect();
            for place in 0..=100 {
                let left = u64::from(hosts) - place as u64;
                others.swap(place, place + random.below(left) as usize);
            }
            let at = Time::ZERO + Duration::from_us(us);
            let start = |from: &u32| Start {
                at,
                from: *from,
                to: others[0],
                size: INCAST,
            };
            flows.extend(others[1..=100].iter().map(start));
        }
    }
    flows.sort_by_key(|flow| flow.at);
    for Start { at, from, to, size } in flows {
        let packets = size.div_ceil(packet);
        println!(
            "{from} {to} {packets} {} {}",
            size / packets,
            at.as_ps() / 1_000
        );
    }
    Ok(())
}

/// runs flows of a file. prints those that end: source, destination, bytes, start and FCT in ns
fn fabric(file: &str, options: &Options) -> Result<(), Fail> {
    let flow = |line: &str| -> Result<Start, Fail> {
        let words = line.split_whitespace().map(str::parse);
        let words = words.collect::<Result<Vec<u64>, _>>()?;
        let [from, to, packets, bytes, ns] = words[..] else {
            return Err(format!("not a flow: {line}").into());
        };
        Ok(Start {
            at: Time::ZERO + Duration::from_ns(ns),
            from: from as u32,
            to: to as u32,
            size: packets * bytes,
        })
    };
    let text = std::fs::read_to_string(file)?;
    let scenario = Scenario {
        fabric: FABRIC,
        flows: text.lines().map(flow).collect::<Result<_, _>>()?,
        looks: vec![Time::MAX],
    };
    let seen = scenario.with(options)?;
    for (Start { at, from, to, size }, fct) in scenario.flows.iter().zip(&seen.fcts) {
        if let Some(fct) = fct {
            println!(
                "{from} {to} {size} {} {}",
                at.as_ps() / 1_000,
                fct.as_ps() / 1_000
            );
        }
    }
    eprintln!(
        "{} packets lost, {:.1} MB at most in a switch",
        seen.lost,
        seen.peak as f64 / 1e6
    );
    Ok(())
}

/// what `fabric` prints, as a table of the slowdown by size
fn table(file: &str, options: &Options) -> Result<(), Fail> {
    let warm = options.number("warm", 500_000)?;
    let mut flows = Vec::new();
    for line in std::fs::read_to_string(file)?.lines() {
        let words = line.split_whitespace().map(str::parse);
        let words = words.collect::<Result<Vec<u64>, _>>()?;
        let [from, to, size, start, fct] = words[..] else {
            return Err(format!("not a flow: {line}").into());
        };
        // alone it takes the round trip, its bytes on one link, and its last packet on the others
        let per_leaf = u64::from(FABRIC.hosts_per_leaf);
        let links = if from / per_leaf == to / per_leaf {
            2
        } else {
            4
        };
        let packet = u64::from(ROCE.mss);
        let last = size - (size - 1) / packet * packet;
        let wire = LINK.speed.time(size + (links - 1) * last);
        let alone = LINK.delay * (2 * links) + wire;
        if start >= warm {
            flows.push((size, fct as f64 * 1e3 / alone.as_ps() as f64));
        }
    }
    let incast = |size| size == INCAST;
    let mut above = 0;
    for (upto, name) in [
        (3_000, "up to 3 kB"),
        (30_000, "to 30 kB"),
        (300_000, "to 300 kB"),
        (3_000_000, "to 3 MB"),
        (u64::MAX, "above"),
        (INCAST, "incast"),
    ] {
        let is = |size| match name {
            "incast" => incast(size),
            _ => size > above && size <= upto && !incast(size),
        };
        let mut of: Vec<f64> = (flows.iter())
            .filter(|flow| is(flow.0))
            .map(|flow| flow.1)
            .collect();
        above = upto;
        if of.is_empty() {
            continue;
        }
        let mean = of.iter().sum::<f64>() / of.len() as f64;
        let [p95, p99] = [95, 99].map(|percent| percentile(&mut of, percent));
        println!(
            "{name:>10} {:7} flows: slowdown {mean:6.2} on average, 95% {p95:6.2}, 99% {p99:6.2}",
            of.len()
        );
    }
    Ok(())
}

fn main() -> Result<(), Fail> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    match &words[..] {
        ["link", rest @ ..] => {
            let names = "cc load ms warm pairs sizes seed threads";
            link(&Options::new(rest, names)?)
        }
        ["flows", rest @ ..] => write_flows(&Options::new(rest, "load incast us sizes seed")?),
        ["fabric", file, rest @ ..] => fabric(file, &Options::new(rest, "cc seed threads")?),
        ["table", file, rest @ ..] => table(file, &Options::new(rest, "warm")?),
        _ => Err("bfc_2022 link, flows, fabric FLOWS or table FILE".into()),
    }
}
