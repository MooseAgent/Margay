//! message slowdown, goodput and queues under SIRD (Prasopoulos et al., NSDI 2025), and under what
//! its paper compares it with, on the paper's 144 hosts:
//!   cargo run --release --features mimalloc --example sird_2025 -- SIZES [scheme=sird] [workload=b] [load=50] [fabric=balanced] [incast=0] [independent=0] [us=10000] [warm=us/2] [seed=1] [threads=1] [unscheduled=100000] [write=FILE] [flows=FILE] [each=0]
//! SIZES is the directory `homa-size-distributions` of github.com/epfl-dcsl/SIRD-Simulator, whose
//! files have the sizes of workloads a, b and c. `scheme` is sird, homa, dcpim or expresspass.
//! messages start for `us` microseconds as a Poisson process at every host, each to another host,
//! and carry `load` Gb/s of payload from every host. the pause before a message and its size come
//! from one random number, as in the runs of the paper, so a long message follows a long pause:
//! `independent=1` draws two. `fabric=core` has 200 Gb/s to each spine in place of 400. `incast`
//! percent of the load are messages of 500 kB from 30 hosts at once to one. a receiver answers each
//! message with 4 bytes. Homa sends `unscheduled` bytes of a message without a grant.
//! prints for the messages that start after `warm` microseconds, without those of incasts and in
//! the paper's 4 groups by size, the median and the 99th percentile of the slowdown: the time over
//! that of propagation and of the payload on the link of a host. then the goodput of a host, and
//! what the leaves hold.
//! `write` puts the messages into FILE as that simulator reads them, a line for each host, and
//! `flows` takes them from such a file, where those of 500 kB are of an incast. `each=1` prints a
//! line `from to bytes start ns` for each that arrives

mod options;

use margay::kernel::{Duration, NodeId, Parallel, Time};
use margay::model::presets::sird_2025::{BDP, FABRIC, SIRD};
use margay::model::presets::{dcpim_2022, homa_2018, ns2_xpass_f4e38bc as ns2_xpass};
use margay::model::workload::exponential;
use margay::model::{
    Application, Dcpim, ExpressPass, Flow, Homa, Host, HostId, LeafSpine, LeafSpineIds, Multipath,
    Network, NetworkError, Queue, Random, ReceivedFlow, Record, Sird, Speed, Transport, dcpim,
    expresspass, homa, sird,
};
use options::Options;
use std::collections::VecDeque;
use std::error::Error;
use std::fmt::Write;
use std::iter::Peekable;
use std::sync::Arc;

type Fail = Box<dyn Error>;

const HOSTS: u32 = FABRIC.leaves * FABRIC.hosts_per_leaf;
/// what the leaves hold is looked at so often
const STEP: Duration = Duration::from_us(10);
/// bytes of an answer, and its tag
const ANSWER: (u64, u64) = (4, u64::MAX);
/// each of an incast, and the bit in their tags
const INCAST: (u64, u64) = (500_000, 1 << 63);
/// by letter: the file, the bytes that one unit of size stands for, and the mean that the scripts
/// of the paper make a load with. what is drawn has a mean 1.3%, 0.1% and 1.5% lower
const WORKLOADS: [(&str, &str, f64, f64); 3] = [
    ("a", "Google_AllRPC", 1.0, 2_927.354),
    ("b", "Facebook_HadoopDist_All", 1.0, 121_848.0),
    ("c", "DCTCP_MsgSizeDist", 1_442.0, 2_515_857.4),
];

/// a CDF of message sizes, and between its points a line over the logarithm of the size
struct Sizes(Vec<(f64, f64)>);

impl Sizes {
    fn read(text: &str, unit: f64) -> Result<Sizes, Fail> {
        // the first line is a mean
        let points = text.lines().skip(1).map(|line| -> Result<_, Fail> {
            let (size, share) = line.trim().split_once(char::is_whitespace).ok_or(line)?;
            let (size, share): (f64, f64) = (size.trim().parse()?, share.trim().parse()?);
            Ok(((size * unit).log10(), share))
        });
        Ok(Sizes(points.collect::<Result<_, Fail>>()?))
    }

    fn quantile(&self, share: f64) -> u64 {
        let above = self.0.partition_point(|(_, upto)| *upto < share).max(1);
        let ((low, from), (high, to)) = (self.0[above - 1], self.0[above.min(self.0.len() - 1)]);
        let log = low + (share - from) / (to - from).max(1e-12) * (high - low);
        10f64.powf(log) as u64
    }
}

/// when it starts, to whom, how many bytes, and whether it is of an incast
type Message = (Time, HostId, u64, bool);

/// messages of one host to others at random
#[derive(Clone)]
struct Poisson {
    host: u32,
    sizes: Arc<Sizes>,
    gap: Duration,
    independent: bool,
    at: Time,
    end: Time,
    random: Random,
}

impl Iterator for Poisson {
    type Item = Message;

    fn next(&mut self) -> Option<Message> {
        let pause = exponential(self.gap, &mut self.random);
        let other = self.random.below(u64::from(HOSTS) - 1) as u32;
        let to = HostId(other + u32::from(other >= self.host));
        let share = (self.random.next() >> 11) as f64 / (1u64 << 53) as f64;
        let of_share = (-(1.0 - share).ln() * self.gap.as_ps() as f64) as u64;
        let pause = match self.independent {
            true => pause,
            false => Duration::from_ps(of_share),
        };
        self.at = self.at + pause.max(Duration::from_ns(1));
        let size = self.sizes.quantile(share).max(4);
        (self.at < self.end).then_some((self.at, to, size, false))
    }
}

/// starts messages that are drawn and messages that are given, and answers each that arrives
struct Source {
    drawn: Option<Peekable<Poisson>>,
    given: VecDeque<Message>,
    started: u32,
}

impl Iterator for Source {
    type Item = Message;

    /// the earlier one of both
    fn next(&mut self) -> Option<Message> {
        let drawn = self.drawn.as_mut();
        match (drawn.and_then(|drawn| drawn.peek()), self.given.front()) {
            (Some(drawn), Some(given)) if given < drawn => self.given.pop_front(),
            (None, _) => self.given.pop_front(),
            _ => self.drawn.as_mut()?.next(),
        }
    }
}

#[derive(Clone, Copy)]
struct Arrived {
    src: HostId,
    size: u64,
    start: Time,
    incast: bool,
}

impl Source {
    fn start<H: Host<Source>>(&mut self, dst: HostId, (size, tag): (u64, u64), host: &mut H) {
        let flow = Flow::new(dst, self.started, size);
        self.started += 1;
        host.start(Flow { tag, ..flow });
    }

    fn wait<H: Host<Source>>(&mut self, host: &mut H) {
        if let Some(message) = self.next() {
            // 2 at one time start 1 ps apart
            let at = message.0.max(host.now() + Duration::from_ps(1));
            host.timer(at - host.now(), message);
        }
    }
}

impl Application for Source {
    type Timer = Message;
    type Input = ();
    type Record = Arrived;

    fn input<H: Host<Source>>(&mut self, (): (), host: &mut H) {
        self.wait(host);
    }

    fn timer<H: Host<Source>>(&mut self, (at, dst, size, incast): Message, host: &mut H) {
        // for the one that it goes to, with 32 bits for the time in ns
        let tag = (size << 32) | (at.as_ps() / 1_000) | if incast { INCAST.1 } else { 0 };
        self.start(dst, (size, tag), host);
        self.wait(host);
    }

    fn received<H: Host<Source>>(&mut self, flow: ReceivedFlow, host: &mut H) {
        if flow.tag == ANSWER.1 {
            return;
        }
        host.record(|| Arrived {
            src: flow.src,
            size: (flow.tag & !INCAST.1) >> 32,
            start: Time::ZERO + Duration::from_ns(flow.tag & u64::from(u32::MAX)),
            incast: flow.tag & INCAST.1 != 0,
        });
        self.start(flow.src, ANSWER, host);
    }
}

/// of each host in order of time
type Messages = Vec<VecDeque<Message>>;

/// again and again 30 hosts at random send to another one, all at once
fn incast(gbps: f64, end: Time, seed: u64) -> Messages {
    const SENDERS: usize = 30;
    let mut messages = vec![VecDeque::new(); HOSTS as usize];
    let bits = SENDERS as f64 * INCAST.0 as f64 * 8.0;
    let gap = Duration::from_ps((bits * 1_000.0 / (gbps * f64::from(HOSTS))) as u64);
    let (mut random, mut at) = (Random::new(seed, HOSTS, 7), Time::ZERO + gap);
    while at < end {
        let to = random.below(HOSTS.into()) as u32;
        let mut from = Vec::new();
        while from.len() < SENDERS {
            let host = random.below(HOSTS.into()) as u32;
            if host != to && !from.contains(&host) {
                from.push(host);
            }
        }
        for host in from {
            messages[host as usize].push_back((at, HostId(to), INCAST.0, true));
        }
        at = at + gap;
    }
    messages
}

/// a line for each host: its number, and for each message the seconds since the last, to whom and
/// how many bytes, apart by `|`
fn write(sources: Vec<Source>) -> Result<String, std::fmt::Error> {
    let mut text = String::new();
    for (host, source) in sources.into_iter().enumerate() {
        let mut last = Time::ZERO;
        write!(text, "{host}")?;
        for (at, to, size, _) in source {
            let gap = (at - last).as_ps() as f64 / 1e12;
            write!(text, ",{gap:.12}|{}|{size}", to.0)?;
            last = at;
        }
        writeln!(text)?;
    }
    Ok(text)
}

fn read(text: &str) -> Result<Messages, Fail> {
    let mut messages = vec![VecDeque::new(); HOSTS as usize];
    for line in text.lines() {
        let (host, rest) = line.split_once(',').unwrap_or((line, ""));
        let of_host = messages
            .get_mut(host.parse::<usize>()?)
            .ok_or("144 hosts")?;
        let mut at = Time::ZERO;
        for word in rest.split(',').filter(|word| !word.is_empty()) {
            let parts: Vec<&str> = word.split('|').collect();
            let [gap, to, size] = parts[..] else {
                return Err(word.into());
            };
            at = at + Duration::from_ps((gap.parse::<f64>()? * 1e12).round() as u64);
            let size = size.parse()?;
            of_host.push_back((at, HostId(to.parse()?), size, size == INCAST.0));
        }
    }
    Ok(messages)
}

/// ns that a message takes at least: the links, and its payload on that of a host
fn alone(size: u64, same_rack: bool) -> f64 {
    let way = if same_rack { 2_500.0 } else { 3_500.0 };
    way + size as f64 * 0.08
}

struct Window {
    warm: Time,
    end: Time,
    each: bool,
    threads: usize,
    seed: u64,
}

/// `wire` gets the network when all is there, and the queues of `fabric` are those of every switch
fn run<T: Transport>(
    (fabric, sources, window): (LeafSpine, Vec<Source>, &Window),
    wire: impl FnOnce(&mut Network<T, Source>, &LeafSpineIds) -> Result<(), NetworkError>,
    transport: impl Fn(u32) -> T,
) -> Result<(), Fail> {
    let mut network = Network::new(window.seed);
    let mut sources = sources.into_iter();
    let built = fabric.build(&mut network, |number| {
        let source = sources.next().expect("one for each host");
        (transport(number), source)
    })?;
    wire(&mut network, &built)?;
    for host in &built.hosts {
        network.start(Time::ZERO, *host, ())?;
    }
    let (inputs, nodes) = network.build()?;
    let first = nodes.hosts[0].0;
    let mut run = Parallel::new(inputs, window.threads);
    let rack = |host| host / FABRIC.hosts_per_leaf;
    // in the paper's groups: below a packet, a BDP and 8 BDP, and above
    let mut groups = vec![Vec::new(); 4];
    let (mut bytes, mut held) = (0, Vec::new());
    let (mut trace, mut now) = (Vec::new(), Time::ZERO);
    while now < window.end {
        now = (now + STEP).min(window.end);
        run.run(now, &mut trace)?;
        for (time, NodeId(node), record) in trace.drain(..) {
            let Record::App(arrived) = record else {
                continue;
            };
            let Arrived {
                src, size, start, ..
            } = arrived;
            let (to, fct) = (node - first, (time - start).as_ps() as f64 / 1e3);
            if window.each {
                let start = start.as_ps() as f64 / 1e3;
                println!("{} {to} {size} {start:.0} {fct:.3}", src.0);
            }
            if time > window.warm {
                bytes += size;
            }
            if start > window.warm && !arrived.incast {
                let group = [1_458, BDP, 8 * BDP].partition_point(|upto| *upto <= size);
                let slowdown = fct / alone(size, rack(src.0) == rack(to));
                groups[group].push(slowdown as f32);
            }
        }
        if now > window.warm {
            let leaves = nodes.switches[FABRIC.spines as usize..].iter();
            let of_leaf = |leaf: &NodeId| -> u64 {
                let ports = run.node(*leaf).ports();
                ports.map(|port| port.queue_length()).sum()
            };
            held.extend(leaves.map(of_leaf));
        }
    }
    let quantile = |of: &mut Vec<f32>, share: f64| {
        of.sort_unstable_by(f32::total_cmp);
        of[((of.len() - 1) as f64 * share) as usize]
    };
    let mut all: Vec<f32> = groups.concat();
    for (name, group) in ["A", "B", "C", "D", "all"]
        .iter()
        .zip(groups.iter_mut().chain([&mut all]))
    {
        if !group.is_empty() {
            let (median, tail) = (quantile(group, 0.5), quantile(group, 0.99));
            println!("{name} {} median {median:.3} p99 {tail:.3}", group.len());
        }
    }
    let seconds = (window.end - window.warm).as_ps() as f64 / 1e12;
    let gbps = bytes as f64 * 8.0 / 1e9 / seconds / f64::from(HOSTS);
    let mean = held.iter().sum::<u64>() as f64 / held.len() as f64 / 1e3;
    let most = held.iter().max().copied().unwrap_or(0) as f64 / 1e3;
    println!("goodput {gbps:.2} Gb/s, a leaf holds {mean:.1} kB, at most {most:.1}");
    Ok(())
}

fn main() -> Result<(), Fail> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let (directory, rest) = words
        .split_first()
        .ok_or("the directory of the size files?")?;
    let names = "scheme workload load fabric incast independent us warm seed threads unscheduled \
                 write flows each";
    let options = Options::new(rest, names)?;
    let letter = options.word("workload").unwrap_or("b");
    let (_, name, unit, mean) =
        (WORKLOADS.iter().find(|(known, ..)| *known == letter)).ok_or("workload=a, b or c")?;
    let us = options.number("us", 10_000)?;
    let warm = options.number("warm", us / 2)?;
    // a tag has the start of a message in 32 bits
    if warm >= us || us > 4_000_000 {
        return Err(
            format!("warm={warm} us={us}: warm is less than us, and us 4 s at most").into(),
        );
    }
    let window = Window {
        warm: Time::ZERO + Duration::from_us(warm),
        end: Time::ZERO + Duration::from_us(us),
        each: options.number("each", 0)? > 0,
        threads: options.number("threads", 1)? as usize,
        seed: options.number("seed", 1)?,
    };
    let (load, share) = (
        options.number("load", 50)? as f64,
        options.number("incast", 0)? as f64 / 100.0,
    );
    let mut fabric = FABRIC;
    match options.word("fabric") {
        None | Some("balanced") => {}
        Some("core") => fabric.fabric_link.speed = Speed::gbps(200),
        Some(other) => return Err(format!("fabric={other}: balanced or core").into()),
    }
    let text = std::fs::read_to_string(format!("{directory}/{name}.txt"))?;
    let sizes = Arc::new(Sizes::read(&text, *unit)?);
    let gap = Duration::from_ps((mean * 8_000.0 / (load * (1.0 - share))) as u64);
    let independent = options.number("independent", 0)? > 0;
    let given = match options.word("flows") {
        Some(file) => read(&std::fs::read_to_string(file)?)?,
        None if share > 0.0 => incast(load * share, window.end, window.seed),
        None => vec![VecDeque::new(); HOSTS as usize],
    };
    let sources = || -> Vec<Source> {
        let source = |(host, given): (u32, &VecDeque<Message>)| {
            let drawn = Poisson {
                host,
                sizes: sizes.clone(),
                gap,
                independent,
                at: Time::ZERO,
                end: window.end,
                random: Random::new(window.seed, host, 7),
            };
            Source {
                drawn: (options.word("flows").is_none()).then(|| drawn.peekable()),
                given: given.clone(),
                started: 0,
            }
        };
        (0..).zip(&given).map(source).collect()
    };
    if let Some(file) = options.word("write") {
        std::fs::write(file, write(sources())?)?;
    }
    let none = [Queue::new(u64::MAX); 8];
    // the sizes of their packets have all that these take of a link
    if let Some("dcpim" | "expresspass") = options.word("scheme") {
        for link in [&mut fabric.host_link, &mut fabric.fabric_link] {
            (link.preamble, link.ifg) = (0, 0);
        }
    }
    match options.word("scheme") {
        // no scheme loses packets, and none has to look for losses
        None | Some("sird") => {
            let config = sird::Config {
                resend_timeout: None,
                ..SIRD
            };
            let setup = (fabric, sources(), &window);
            run(setup, |_, _| Ok(()), |_| Sird::new(config))
        }
        Some("homa") => {
            let sample: Vec<u64> = (0..1_000_000)
                .map(|at| sizes.quantile((f64::from(at) + 0.5) / 1e6))
                .collect();
            let scheduled = if letter == "a" { 5 } else { 7 };
            let mut config = homa::Config {
                // that simulator counts the payload of what goes without a grant, and the bytes on
                // the wire of what it grants
                unscheduled_bytes: options.number("unscheduled", BDP)?,
                rtt_bytes: BDP * 1_442 / 1_538,
                resend_timeout: None,
                ..homa_2018::homa(scheduled)
            };
            config.balance(&sample, 8 - scheduled);
            fabric.switch_queues = &none;
            fabric.host_queues = &none;
            let setup = (fabric, sources(), &window);
            run(setup, |_, _| Ok(()), |_| Homa::new(config.clone()))
        }
        Some("dcpim") => {
            // the rules of its paper for an RTT of 7 us and a BDP of 67 packets
            const PACKETS: u32 = 67;
            let slot = FABRIC.host_link.speed.time(1_500);
            let bdp = slot * u64::from(PACKETS);
            let config = dcpim::Config {
                round_time: Duration::from_ns(7_020 * 13 / 10),
                short_flow_packets: PACKETS,
                token_window: PACKETS,
                window_timeout: bdp + slot * 7,
                resend_timeout: bdp,
                token_expiry: Duration::from_ns(3_510) + slot * 4,
                cutoffs: &[PACKETS],
                ..dcpim_2022::DCPIM
            };
            fabric.switch_queues = &none[..3];
            fabric.host_queues = &none[..3];
            let setup = (fabric, sources(), &window);
            let random = |number| Random::new(window.seed, number, 5);
            run(
                setup,
                |_, _| Ok(()),
                |number| Dcpim::new(config, random(number)),
            )
        }
        Some("expresspass") => {
            let (host_speed, fabric_speed) = (fabric.host_link.speed, fabric.fabric_link.speed);
            let config = expresspass::Config {
                alpha: 0.0625,
                ..ns2_xpass::expresspass(host_speed)
            };
            let queues = |speed| {
                let [credits, _] = ns2_xpass::queues(speed);
                [credits, none[0]]
            };
            let (at_hosts, at_fabric) = (queues(host_speed), queues(fabric_speed));
            fabric.switch_queues = &at_hosts;
            fabric.host_queues = &at_hosts;
            let wire = |network: &mut Network<ExpressPass, Source>, built: &LeafSpineIds| {
                network.multipath(Multipath::SourceRouting);
                let up = built.leaves.iter().map(|leaf| (*leaf, FABRIC.spines));
                let down = built.spines.iter().map(|spine| (*spine, FABRIC.leaves));
                for (switch, ports) in up.chain(down) {
                    for port in 0..ports {
                        network
                            .queues_from((switch, port))?
                            .copy_from_slice(&at_fabric);
                    }
                }
                Ok(())
            };
            let random = |number| Random::new(window.seed, number, 5);
            run((fabric, sources(), &window), wire, |number| {
                ExpressPass::new(config, random(number))
            })
        }
        Some(other) => Err(format!("scheme={other}: sird, homa, dcpim or expresspass").into()),
    }
}
