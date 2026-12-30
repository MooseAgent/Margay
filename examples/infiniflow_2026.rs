//! lossless networks without congestion control: credits or PFC for each virtual lane, and
//! InfiniFlow (Tian et al., SIGCOMM 2026):
//!   cargo run --release --features mimalloc --example infiniflow_2026 -- victim [lanes=1]
//! four hosts send 5 MB each to one host from 1 ms on. one of them shares the link between two
//! switches with the victim, a flow of 45 MB to an idle host that began at time zero. with
//! `lanes=2` the victim has a lane of its own (Figures 2 and 13)
//!   ... --example infiniflow_2026 -- share [us=1000] [delay=5]
//! InfiniFlow with four flows over one link, three of which go on over links of 10 Gb/s. a port has
//! a buffer of twice what a link with `delay` us carries in an RTT. prints the throughput of each
//! from the middle to the end, and its share of the buffer of the first port (Figure 14)
//!   ... --example infiniflow_2026 -- fabric flows=FILE [lanes=8 kb=100000 seed=1 threads=1]
//! 1,024 hosts under 32 leaves and 8 spines (Figures 3 and 15). each line of the file is a flow, as
//! in the authors' ns-3: source, destination, lane, port, bytes, start in seconds. a switch has
//! `kb` of buffer, in equal parts for 64 ports and with `fc=cbfc` or `fc=pfc` for their lanes.
//! with `paths=ns-3` a flow takes the spine that it has there, but not with InfiniFlow. both
//! scenarios print source, destination, port, bytes and FCT in ns of each flow
//!   ... --example infiniflow_2026 -- prototype [us=350]
//! InfiniFlow on the network of the authors' FPGA: two flows cross a link of 98.3 Gb/s and then one
//! of 50. prints the time in ns, and in packets the credits, limit and bytes in flight of the first
//! port and the room left at the second, every 100 ns (Figure 21)
//!   ... --example infiniflow_2026 -- table FILE [fc=cbfc]
//! mean and 99th percentile of the slowdown of those flows, by size
//! `fc=cbfc|pfc|infiniflow`: the flow control, for InfiniFlow with [qmin=3 qmax=6] packets.
//! `byte=79`: the ps that a byte takes

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::presets::infiniflow_2026::{self as preset, cbfc, pfc, queues};
use margay::model::program::infiniflow::{self, InfiniFlow};
use margay::model::roce::control::FixedRate;
use margay::model::roce::{self, Header, Record as Done};
use margay::model::{
    Buffer, Flow, HostId, LeafSpine, Link, MessageHandler, Multipath, Network, Program, Queue,
    Rate, Record, Roce, Speed, SwitchId,
};
use options::Options;
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::error::Error;

type Transport = Roce<FixedRate>;
type Fallible<T> = Result<T, Box<dyn Error>>;

const SPINES: u32 = 8;
const LEAVES: u32 = 32;
const HOSTS_PER_LEAF: u32 = 32;

/// of a link in the fabric. the authors' networks for PFC and for the others differ
fn delay(fc: &str) -> Duration {
    Duration::from_ns(if fc == "pfc" { 500 } else { 1_000 })
}

fn transport(speed: Speed) -> Transport {
    Roce::new(preset::roce(), FixedRate(Rate::of(speed)))
}

/// `each`: bytes for a lane of a port
fn per_lane(fc: &str, lanes: u8, each: u32) -> Buffer {
    match fc {
        "pfc" => pfc(lanes, each),
        _ => cbfc(lanes, each),
    }
}

/// `ended`: gets source, destination, id, bytes and FCT of each flow
fn run<S>(
    network: Network<Transport, (), S>,
    options: &Options,
    ended: impl Fn(u32, HostId, u32, u64, Duration),
) -> Fallible<()>
where
    S: Program<Header<()>, Shim: Send + Sync, Message: Send + Sync, PortState: Send> + Send,
    S: Program<Header<()>, Timer = Infallible, Input = Infallible, Record = Infallible>,
    Transport: MessageHandler<S::Message>,
{
    let (inputs, nodes) = network.build()?;
    let mut trace = Vec::new();
    let threads = options.number("threads", 1)? as usize;
    Parallel::new(inputs, threads).run(Time::MAX, &mut trace)?;
    let hosts: BTreeMap<_, _> = nodes.hosts.iter().copied().zip(0..).collect();
    for (_, node, record) in trace {
        match record {
            Record::Transport(Done::Done {
                dst,
                flow,
                size,
                fct,
                ..
            }) => ended(hosts[&node], dst, flow, size, fct),
            Record::Loss(loss) => return Err(format!("{loss:?}").into()),
            _ => {}
        }
    }
    Ok(())
}

/// `buffer`: bytes for a port. Qmin and Qmax are in packets
fn marked(options: &Options, channels: u32, buffer: u32) -> Fallible<InfiniFlow<Header<()>>> {
    let roce::Config { mss, header, .. } = preset::roce();
    let packets = |name, or| Ok::<_, Box<dyn Error>>(options.number(name, or)? as u32);
    Ok(InfiniFlow::new(infiniflow::Config {
        qmin: packets("qmin", 3)? * (mss + header),
        qmax: packets("qmax", 6)? * (mss + header),
        ..preset::infiniflow(channels, buffer)
    }))
}

/// InfiniFlow: a host whose NIC has a link to `switch`. the host reacts to nothing that comes
/// back, so the link between the two only adds its delay to each FCT, 4 times
fn behind_nic(
    network: &mut Network<Transport, (), InfiniFlow<Header<()>>>,
    switch: SwitchId,
    link: Link,
    queues: &[Queue],
) -> Fallible<HostId> {
    let inside = Link::new(Speed::per_byte(Duration::from_ps(1)), link.delay);
    let nic = network.switch(Duration::ZERO);
    network.link(switch, nic, link, queues)?;
    Ok(network.host(nic, inside, (queues, queues), transport(link.speed), ())?)
}

fn victim(options: &Options, fc: &str, speed: Speed) -> Fallible<()> {
    let lane = match options.number("lanes", 1)? {
        1 => 3,
        2 => 2,
        other => return Err(format!("lanes={other}: not 1 or 2").into()),
    };
    let flows = [
        (0, 1, 2, lane, 45_000_000),
        (1_000, 0, 3, 3, 5_000_000),
        (1_000, 4, 3, 4, 5_000_000),
        (1_000, 5, 3, 5, 5_000_000),
        (1_000, 6, 3, 6, 5_000_000),
    ];
    // in the authors' topology 4 and 5 are the switches
    let names = [0, 1, 2, 3, 6, 7, 8];
    let ended = |from: u32, to: HostId, port, size, fct: Duration| {
        let [from, to] = [from, to.0].map(|host| names[host as usize]);
        println!("{from} {to} {port} {size} {}", fct.as_ps() / 1_000);
    };
    let (seed, link) = (
        options.number("seed", 1)?,
        Link::new(speed, Duration::from_us(1)),
    );
    if fc == "infiniflow" {
        let mut network = Network::with_program(seed, marked(options, 8, 40_000_000 / 64)?);
        let queues = queues(3);
        let [near, far] = [(); 2].map(|()| network.switch(Duration::ZERO));
        network.link(near, far, link, &queues)?;
        let mut hosts = Vec::new();
        for switch in [near, near, far, far, far, far, far] {
            hosts.push(behind_nic(&mut network, switch, link, &queues)?);
        }
        for (port, (start, from, to, lane, size)) in (10_000..).zip(flows) {
            let start = Time::ZERO + Duration::from_us(start);
            network.start(
                start,
                hosts[from],
                Flow::new(hosts[to], port * 8 + lane, size),
            )?;
        }
        return run(network, options, |from, to, id, size, fct| {
            ended(from, to, id / 8, size, fct - link.delay.times(4));
        });
    }
    // of 40 MB, which the authors divide by other numbers of ports
    let ports = if fc == "pfc" { 41 } else { 64 };
    let mut network = Network::new(seed);
    network.buffer(per_lane(fc, 8, 40_000_000 / ports / 8));
    let queues = queues(8);
    let [near, far] = [(); 2].map(|()| network.switch(Duration::ZERO));
    network.link(near, far, link, &queues)?;
    let mut hosts = Vec::new();
    for switch in [near, near, far, far, far, far, far] {
        let queues = (&queues[..], &queues[..]);
        hosts.push(network.host(switch, link, queues, transport(speed), ())?);
    }
    for (port, (start, from, to, lane, size)) in (10_000..).zip(flows) {
        let start = Time::ZERO + Duration::from_us(start);
        let flow = Flow {
            class: Some(lane as u8),
            ..Flow::new(hosts[to], port, size)
        };
        network.start(start, hosts[from], flow)?;
    }
    run(network, options, ended)
}

fn share(options: &Options, speed: Speed) -> Fallible<()> {
    let delay = Duration::from_us(options.number("delay", 5)?);
    let buffer = 2 * Rate::of(speed).bytes(delay.times(2)) as u32;
    let mut network = Network::with_program(1, marked(options, 8, buffer)?);
    let queues = queues(3);
    let [near, far] = [(); 2].map(|()| network.switch(Duration::ZERO));
    network.link(near, far, Link::new(speed, delay), &queues)?;
    let slow = Speed::per_byte(Duration::from_ps(800));
    let mut hosts = Vec::new();
    for _ in 0..4 {
        hosts.push(behind_nic(
            &mut network,
            near,
            Link::new(speed, Duration::from_ns(500)),
            &queues,
        )?);
    }
    for speed in [slow, slow, slow, speed] {
        hosts.push(behind_nic(
            &mut network,
            far,
            Link::new(speed, delay),
            &queues,
        )?);
    }
    for flow in 0..4 {
        let to = hosts[flow + 4];
        network.start(Time::ZERO, hosts[flow], Flow::new(to, flow as u32, 1 << 40))?;
    }
    let (inputs, nodes) = network.build()?;
    let (mut run, end) = (Parallel::new(inputs, 1), options.number("us", 1_000)?);
    let (mut from, mut held, mut limits) = ([0; 4], [0; 4], [0; 4]);
    for us in 1..=end {
        run.run(Time::ZERO + Duration::from_us(us), &mut Vec::new())?;
        let switch = |at: SwitchId| {
            run.node(nodes.switches[at.0 as usize])
                .switch()
                .expect("one")
        };
        let sent = [1, 2, 3, 4].map(|port| switch(far).ports()[port].counters().bytes);
        if us == end / 2 {
            from = sent;
        }
        for flow in 0..4 {
            let (limit, in_flight) = switch(near).program().in_flight(0, flow as u32);
            if us > end / 2 {
                held[flow] += u64::from(in_flight);
                limits[flow] += u64::from(limit);
            }
            if us == end {
                let bits = (sent[flow] - from[flow]) * 8;
                let samples = (end - end / 2) * u64::from(buffer);
                println!(
                    "flow {}: {:.1} Gb/s, {:.3} of the buffer in flight or queued, may have {:.3}",
                    flow + 1,
                    bits as f64 / (end - end / 2) as f64 / 1e3,
                    held[flow] as f64 / samples as f64,
                    limits[flow] as f64 / samples as f64,
                );
            }
        }
    }
    Ok(())
}

/// a packet of the FPGA
const UNIT: u32 = 1_024;

fn prototype(options: &Options) -> Fallible<()> {
    let program = InfiniFlow::new(infiniflow::Config {
        qmin: 3 * UNIT,
        qmax: 6 * UNIT,
        ..preset::infiniflow(8, 64 * UNIT)
    });
    let mut network = Network::with_program(1, program);
    let queues = queues(3);
    let delay = Duration::from_us(1);
    let speeds =
        [98_300, 98_300, 50_000].map(|mbps| Speed::per_byte(Duration::from_ps(8_000_000 / mbps)));
    let switches: Vec<_> = (0..4).map(|_| network.switch(Duration::ZERO)).collect();
    for (ends, speed) in switches.windows(2).zip(speeds) {
        network.link(ends[0], ends[1], Link::new(speed, delay), &queues)?;
    }
    let inside = Link::new(Speed::per_byte(Duration::from_ps(1)), delay);
    let config = roce::Config {
        mss: UNIT - 48,
        ..preset::roce()
    };
    let mut hosts = Vec::new();
    for nic in [switches[0], switches[3]] {
        let transport = Roce::new(config, FixedRate(Rate::of(speeds[0])));
        let queues = (&queues[..], &queues[..]);
        hosts.push(network.host(nic, inside, queues, transport, ())?);
    }
    // in channels 2 and 3
    for id in [2, 3] {
        network.start(Time::ZERO, hosts[0], Flow::new(hosts[1], id, 100_000_000))?;
    }
    let (inputs, nodes) = network.build()?;
    let mut run = Parallel::new(inputs, 1);
    let mut trace = Vec::new();
    println!("Time_ns,Credit,Threshold,Inflight,RemainingBS");
    for step in 1..=10 * options.number("us", 350)? {
        // since the first packet left the NIC
        let end = Time::ZERO + delay + Duration::from_ns(100) * step;
        run.run(end, &mut trace)?;
        let program = |at: usize| {
            run.node(nodes.switches[at])
                .switch()
                .expect("one")
                .program()
        };
        // its port to the switch before has number 0, and that to the next 1
        let (limit, in_flight) = program(1).in_flight(1, 2);
        let room = 64 * UNIT - program(2).queued(0);
        let counts = [program(1).credits(1), limit, in_flight, room].map(|bytes| bytes / UNIT);
        println!(
            "{},{},{},{},{}",
            100 * step,
            counts[0],
            counts[1],
            counts[2],
            counts[3]
        );
    }
    Ok(())
}

/// line of a file of flows
struct Line {
    src: usize,
    dst: usize,
    lane: u32,
    port: u32,
    size: u64,
    start: Duration,
    /// that the leaf of the source picks in the authors' ns-3
    spine: u32,
}

fn lines(options: &Options) -> Fallible<Vec<Line>> {
    let file = std::fs::read_to_string(options.word("flows").ok_or("no flows=")?)?;
    // of the flows from one host to another so far
    let mut before = BTreeMap::new();
    let mut lines = Vec::new();
    for line in file.lines().skip(1).filter(|line| !line.trim().is_empty()) {
        let words: Vec<&str> = line.split_whitespace().collect();
        let [src, dst, lane, port, size, start] = words[..] else {
            return Err(format!("{line}: not a flow").into());
        };
        let (src, dst, port): (u32, u32, u32) = (src.parse()?, dst.parse()?, port.parse()?);
        if src.max(dst) >= LEAVES * HOSTS_PER_LEAF {
            return Err(format!("{line}: no such host").into());
        }
        let before = before.entry((src, dst)).or_insert(10_000);
        let address = |host: u32| 0x0b00_0001 + (host << 8);
        let key = [address(src), address(dst), *before | port << 16];
        *before += 1;
        // the leaves come after the hosts there, and the number of a node is its seed
        let leaf = LEAVES * HOSTS_PER_LEAF + src / HOSTS_PER_LEAF;
        lines.push(Line {
            src: src as usize,
            dst: dst as usize,
            lane: lane.parse()?,
            port,
            size: size.parse()?,
            start: Duration::from_ps((start.parse::<f64>()? * 1e12) as u64),
            spine: murmur3(key, leaf) % SPINES,
        });
    }
    Ok(lines)
}

/// MurmurHash3 for 32 bits, by Austin Appleby
fn murmur3(key: [u32; 3], seed: u32) -> u32 {
    let mut hash = seed;
    for word in key {
        let word = word.wrapping_mul(0xcc9e_2d51).rotate_left(15);
        hash ^= word.wrapping_mul(0x1b87_3593);
        hash = hash
            .rotate_left(13)
            .wrapping_mul(5)
            .wrapping_add(0xe654_6b64);
    }
    hash ^= 4 * key.len() as u32;
    hash = (hash ^ hash >> 16).wrapping_mul(0x85eb_ca6b);
    hash = (hash ^ hash >> 13).wrapping_mul(0xc2b2_ae35);
    hash ^ hash >> 16
}

fn fabric(options: &Options, fc: &str, speed: Speed) -> Fallible<()> {
    let lanes = options.number("lanes", 8)? as u32;
    let port = options.number("kb", 100_000)? * 1_000 / 64;
    let seed = options.number("seed", 1)?;
    let lines = lines(options)?;
    let link = Link::new(speed, delay(fc));
    if fc == "infiniflow" {
        return behind_nics(options, &lines, (lanes, port.try_into()?), link);
    }
    if !(3..=32).contains(&lanes) {
        return Err(format!("lanes={lanes}: not 3 to 32").into());
    }
    let mut network = Network::new(seed);
    match options.word("paths") {
        None => {}
        // the id of a flow modulo the number of spines gives its spine
        Some("ns-3") => network.multipath(Multipath::SourceRouting),
        Some(other) => return Err(format!("paths={other}: not ns-3").into()),
    }
    let each = (port / u64::from(lanes)).try_into()?;
    network.buffer(per_lane(fc, lanes as u8, each));
    let queues = queues(lanes as u8);
    let fabric = LeafSpine {
        leaves: LEAVES,
        spines: SPINES,
        hosts_per_leaf: HOSTS_PER_LEAF,
        planes: 1,
        latency: Duration::ZERO,
        host_link: link,
        fabric_link: link,
        switch_queues: &queues,
        host_queues: &queues,
    }
    .build(&mut network, |_| (transport(speed), ()))?;
    for line in &lines {
        let id = line.port * SPINES + line.spine;
        let flow = Flow {
            class: Some(line.lane.try_into()?),
            ..Flow::new(fabric.hosts[line.dst], id, line.size)
        };
        let start = Time::ZERO + line.start;
        network.start(start, fabric.hosts[line.src], flow)?;
    }
    run(network, options, |src, dst, id, size, fct| {
        let (port, fct) = (id / SPINES, fct.as_ps() / 1_000);
        println!("{src} {} {port} {size} {fct}", dst.0);
    })
}

/// InfiniFlow. a flow has the channel that is its id modulo their number
fn behind_nics(
    options: &Options,
    lines: &[Line],
    (channels, buffer): (u32, u32),
    link: Link,
) -> Fallible<()> {
    let program = marked(options, channels, buffer)?;
    let mut network = Network::with_program(options.number("seed", 1)?, program);
    // for updates, ACKs and data
    let queues = queues(3);
    let spines: Vec<_> = (0..SPINES)
        .map(|_| network.switch(Duration::ZERO))
        .collect();
    let mut hosts = Vec::new();
    for _ in 0..LEAVES {
        let leaf = network.switch(Duration::ZERO);
        for spine in &spines {
            network.link(leaf, *spine, link, &queues)?;
        }
        for _ in 0..HOSTS_PER_LEAF {
            hosts.push(behind_nic(&mut network, leaf, link, &queues)?);
        }
    }
    for line in lines {
        let id = line.port * channels + line.lane;
        let flow = Flow::new(hosts[line.dst], id, line.size);
        network.start(Time::ZERO + line.start, hosts[line.src], flow)?;
    }
    run(network, options, |src, dst, id, size, fct| {
        let (port, fct) = (id / channels, fct - link.delay.times(4));
        println!("{src} {} {port} {size} {}", dst.0, fct.as_ps() / 1_000);
    })
}

/// the FCT of each flow over that which it has alone, as the authors reckon it
fn table(file: &str, fc: &str) -> Fallible<()> {
    let kinds = [
        ("all", 0),
        ("to 10 kB", 1),
        ("to 100 kB", 10_001),
        ("to 1 MB", 100_001),
        ("over", 1_000_001),
    ];
    let mut slowdowns = [(); 5].map(|()| Vec::new());
    for line in std::fs::read_to_string(file)?.lines() {
        let words: Vec<u64> = line.split(' ').map(str::parse).collect::<Result<_, _>>()?;
        let [src, dst, _, size, fct] = words[..] else {
            return Err(format!("{line}: not a flow that has ended").into());
        };
        let leaf = |host: u64| host / u64::from(HOSTS_PER_LEAF);
        let links = if leaf(src) == leaf(dst) { 2 } else { 4 };
        let bytes = size + 48 * size.div_ceil(1_000);
        let alone = links * (2 * delay(fc).as_ps() / 1_000 + 80) + bytes * 8 / 100;
        let slowdown = (fct as f64 / alone as f64).max(1.0);
        let kind = kinds
            .iter()
            .rposition(|(_, from)| size >= *from)
            .expect("0 is the least");
        slowdowns[0].push(slowdown);
        slowdowns[kind].push(slowdown);
    }
    println!("size flows mean p99");
    for ((name, _), slowdowns) in kinds.iter().zip(&mut slowdowns) {
        slowdowns.sort_by(f64::total_cmp);
        let count = slowdowns.len();
        if count > 0 {
            let mean = slowdowns.iter().sum::<f64>() / count as f64;
            let p99 = slowdowns[count * 99 / 100];
            println!("{name}: {count} {mean:.2} {p99:.1}");
        }
    }
    Ok(())
}

fn main() -> Fallible<()> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let (scenario, given) = match words[..] {
        ["table", _, ..] => ("table", &words[2..]),
        [scenario @ ("victim" | "share" | "prototype" | "fabric"), ..] => (scenario, &words[1..]),
        _ => {
            return Err(
                "infiniflow_2026 victim, share, prototype, fabric flows=FILE or table FILE".into(),
            );
        }
    };
    let options = Options::new(
        given,
        "fc lanes byte seed threads flows kb paths us delay qmin qmax",
    )?;
    let speed = Speed::per_byte(Duration::from_ps(options.number("byte", 80)?));
    match (scenario, options.word("fc").unwrap_or("cbfc")) {
        ("victim", fc @ ("cbfc" | "pfc" | "infiniflow")) => victim(&options, fc, speed),
        ("share", _) => share(&options, speed),
        ("prototype", _) => prototype(&options),
        ("fabric", fc @ ("cbfc" | "pfc" | "infiniflow")) => fabric(&options, fc, speed),
        ("table", fc @ ("cbfc" | "pfc" | "infiniflow")) => table(words[1], fc),
        (_, fc) => Err(format!("fc={fc}: not for {scenario}").into()),
    }
}
