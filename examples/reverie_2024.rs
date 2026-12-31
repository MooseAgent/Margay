//! RDMA and TCP in one switch buffer (Addanki et al., NSDI 2024): RoCEv2 with DCQCN in a
//! lossless class and CUBIC in a lossy one, on 256 hosts:
//!   cargo run --release --features mimalloc --example reverie_2024 -- [sharing=reverie] [rdma=0] [tcp=80] [rdma-burst=2000000] [tcp-burst=0] [queries=20] [ms=50] [gamma=999] [seed=1] [threads=1] [flows=FILE] [write=FILE] [each=0]
//! `sharing` is reverie, as the paper has it, reverie-ns3, where the first 100 packets of a TCP
//! flow have a threshold 1,024 times as high as in the authors' program, or sonic: dynamic
//! thresholds in the pools of SONiC. each host starts web search flows to random hosts of the
//! next rack for `ms` milliseconds, by RDMA and by TCP at so many percent of the uplinks. and
//! `queries` times a second it asks the 16 hosts of
//! that rack, which send `rdma-burst` or `tcp-burst` bytes together. `gamma` is in thousandths.
//!
//! prints how often switches paused, the 99th percentile of the bytes of each kind in the
//! buffer of a leaf switch, and the FCT slowdown of bursts, of flows up to 100 kB and of flows
//! from 1 MB on. FCT ends with the last ACK for RDMA and with the last byte for TCP, and
//! slowdown is relative to an RTT and the time on a link. `write` puts the flows into FILE and
//! `flows` takes them from there, a line `from to bytes start kind path` for each with the
//! start in ns. kinds 0 and 1 are RDMA, 2 and 3 TCP, and the odd ones bursts. `path` is the
//! spine. `each=1` prints these lines with the FCT in ns

#[path = "abm_2022/cubic.rs"]
mod cubic;
mod options;

use cubic::Ns3Cubic;
use margay::kernel::{Duration, Parallel, Time};
use margay::model::presets::hpcc_2019::WEB_SEARCH;
use margay::model::presets::reverie_2024::{
    BASE_RTT, DCQCN, FABRIC, ROCE, TCP, is_unscheduled, reverie, sonic,
};
use margay::model::program::mmu::{self, Mmu, Sharing};
use margay::model::roce::{self, dcqcn::Dcqcn};
use margay::model::tcp::{self, Tcp};
use margay::model::workload::exponential;
use margay::model::{
    Application, Both, Either, Flow, Host, Managed, Multipath, Network, Random, ReceivedFlow,
    Record, Roce, Transport,
};
use options::Options;
use std::convert::Infallible;
use std::error::Error;

type Fail = Box<dyn Error>;
type Cubic = Tcp<Ns3Cubic>;
type Header = <Both<Roce<Dcqcn>, Both<Cubic, Cubic>> as Transport>::Header;

const LEAVES: u32 = FABRIC.leaves;
const HOSTS: u32 = FABRIC.hosts_per_leaf;

#[derive(Clone, Copy)]
struct Start {
    at: Time,
    from: u32,
    to: u32,
    size: u64,
    /// bit 0: of a burst. bit 1: TCP
    kind: u32,
    path: u32,
}

/// writes down when a flow has arrived in full
#[derive(Clone, Copy)]
struct Receive;

impl Application for Receive {
    type Timer = Infallible;
    type Input = Flow;
    /// `Flow::id`
    type Record = u32;

    fn input<H: Host<Receive>>(&mut self, flow: Flow, host: &mut H) {
        host.start(flow);
    }
    fn timer<H: Host<Receive>>(&mut self, timer: Infallible, _: &mut H) {
        match timer {}
    }
    fn received<H: Host<Receive>>(&mut self, ReceivedFlow { id, .. }: ReceivedFlow, host: &mut H) {
        host.record(|| id);
    }
}

/// a flow's place in the list, its kind and its path in one number. its path comes first, as
/// a source route
fn id(place: usize, flow: &Start) -> u32 {
    place as u32 * 16 + flow.kind * 4 + flow.path
}

fn is_rdma(flow: &Flow) -> bool {
    flow.id & 8 == 0
}

fn is_burst(flow: &Flow) -> bool {
    flow.id & 4 != 0
}

struct Draw {
    /// percent of the uplinks, by RDMA and by TCP
    loads: [u64; 2],
    /// bytes
    bursts: [u64; 2],
    queries: u64,
    until: Time,
    seed: u64,
}

fn draw(draw: &Draw) -> Vec<Start> {
    // the uplinks of a rack have as many hosts' speed as there are spines
    let uplinks = 25_000_000_000 * u64::from(FABRIC.spines) / u64::from(HOSTS);
    let mut flows = Vec::new();
    for host in 0..LEAVES * HOSTS {
        let rack = (host / HOSTS + 1) % LEAVES * HOSTS;
        for tcp in 0..2 {
            let stream = |kind: u32| Random::new(draw.seed, host, 1 + tcp * 2 + kind);
            let mut random = stream(0);
            let bits = uplinks * draw.loads[tcp as usize] / 100;
            let mean = (WEB_SEARCH.mean() * 8_000_000_000).checked_div(bits);
            let mut at = Time::ZERO;
            while let Some(ps) = mean {
                at = at + exponential(Duration::from_ps(ps * 1_000), &mut random);
                if at >= draw.until {
                    break;
                }
                flows.push(Start {
                    at,
                    from: host,
                    to: rack + random.below(HOSTS.into()) as u32,
                    size: WEB_SEARCH.sample(&mut random),
                    kind: 2 * tcp,
                    path: random.below(FABRIC.spines.into()) as u32,
                });
            }
            let mut random = stream(1);
            let burst = draw.bursts[tcp as usize];
            let mean = 1_000_000_000_000_u64.checked_div(draw.queries);
            let mut at = Time::ZERO;
            while let Some(ps) = mean.filter(|_| burst > 0) {
                at = at + exponential(Duration::from_ps(ps), &mut random);
                if at >= draw.until {
                    break;
                }
                flows.extend((rack..rack + HOSTS).map(|from| Start {
                    at,
                    from,
                    to: host,
                    size: burst / u64::from(HOSTS),
                    kind: 2 * tcp + 1,
                    path: random.below(FABRIC.spines.into()) as u32,
                }));
            }
        }
    }
    flows.sort_by_key(|flow| (flow.at, flow.from, flow.to));
    flows
}

fn read(text: &str) -> Result<Vec<Start>, Fail> {
    let flow = |line: &str| -> Result<Start, Fail> {
        let words: Result<Vec<u64>, _> = line.split_whitespace().map(str::parse).collect();
        let [from, to, size, start, kind, path] = words?[..] else {
            return Err(format!("not a flow: {line}").into());
        };
        Ok(Start {
            at: Time::ZERO + Duration::from_ns(start),
            from: from as u32,
            to: to as u32,
            size,
            kind: kind as u32,
            path: path as u32,
        })
    };
    let mut flows: Vec<Start> = text.lines().map(flow).collect::<Result<_, _>>()?;
    // the ids of a host go up with time
    flows.sort_by_key(|flow| flow.at);
    Ok(flows)
}

/// the part of `sorted` below which there are 99% of it
fn percentile<N: Copy>(sorted: &[N]) -> Option<N> {
    sorted.get(sorted.len() * 99 / 100).copied()
}

/// the FCT of each flow
fn simulate(
    flows: &[Start],
    mmu: mmu::Config<Header>,
    (seed, threads): (u64, usize),
) -> Result<Vec<Duration>, Fail> {
    let mut network = Network::with_program(seed, Managed::new((), Mmu::new(mmu)));
    network.multipath(Multipath::SourceRouting);
    let largest = flows.iter().filter(|flow| flow.kind == 3);
    let segments = largest.map(|flow| flow.size / u64::from(TCP.mss) + 1).max();
    let burst = tcp::Config {
        initial_window: segments.unwrap_or(1) as u32,
        ..TCP
    };
    let host = |_| {
        let tcp = |config| Tcp::new(config, Ns3Cubic::default());
        let roce = Roce::new(ROCE, Dcqcn::new(DCQCN));
        let transport = Both::new(roce, Both::new(tcp(burst), tcp(TCP), is_burst), is_rdma);
        (transport, Receive)
    };
    let fabric = FABRIC.build(&mut network, host)?;
    for (place, flow) in flows.iter().enumerate() {
        let (from, dst) = (
            fabric.hosts[flow.from as usize],
            fabric.hosts[flow.to as usize],
        );
        let (id, size) = (id(place, flow), flow.size);
        network.start(flow.at, from, Flow::new(dst, id, size))?;
    }
    let (inputs, nodes) = network.build()?;
    let mut run = Parallel::new(inputs, threads);
    let mut fcts = vec![None; flows.len()];
    let (mut dropped, mut timeouts) = (0, 0);
    let mut held = [Vec::new(), Vec::new()];
    let last = flows.last().map_or(Time::ZERO, |flow| flow.at);
    let mut until = Time::ZERO;
    while until < Time::MAX {
        until = match until < last {
            true => until + BASE_RTT,
            false => Time::MAX,
        };
        let mut trace = Vec::new();
        run.run(until, &mut trace)?;
        for (time, _, record) in trace {
            match record {
                Record::App(id) if id & 8 != 0 => {
                    let place = id as usize / 16;
                    fcts[place] = Some(time - flows[place].at);
                }
                Record::Transport(Either::First(roce::Record::Completion {
                    flow, fct, ..
                })) => {
                    fcts[flow as usize / 16] = Some(fct);
                }
                Record::Transport(Either::Second(
                    Either::First(record) | Either::Second(record),
                )) => {
                    let tcp::Record::Completion { timeouts: some, .. } = record else {
                        continue;
                    };
                    timeouts += some;
                }
                Record::Loss(_) => dropped += 1,
                _ => {}
            }
        }
        if until < Time::MAX {
            for leaf in &fabric.leaves {
                let leaf = nodes.switches[leaf.0 as usize];
                let mmu = run.node(leaf).switch().expect("a leaf").program().manager();
                held[0].push(mmu.used().0 - mmu.lossy());
                held[1].push(mmu.lossy());
            }
        }
    }
    let switches = nodes.switches.iter();
    let pauses: u64 = switches
        .map(|switch| {
            run.node(*switch)
                .switch()
                .expect("a switch")
                .program()
                .manager()
                .pauses()
        })
        .sum();
    held.iter_mut().for_each(|held| held.sort_unstable());
    let [rdma, tcp] = held.map(|held| percentile(&held).unwrap_or(0) / 1_000);
    println!("{pauses} pauses, {dropped} packets dropped, {timeouts} timeouts of TCP");
    println!("99th percentile in the buffer of a leaf: {rdma} kB of RDMA, {tcp} kB of TCP");
    let fcts: Option<Vec<Duration>> = fcts.into_iter().collect();
    fcts.ok_or("not every flow has completed".into())
}

fn main() -> Result<(), Fail> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let options = Options::new(
        &words,
        "sharing rdma tcp rdma-burst tcp-burst queries ms gamma seed threads flows write each",
    )?;
    let seed = options.number("seed", 1)?;
    let flows = match options.word("flows") {
        Some(file) => read(&std::fs::read_to_string(file)?)?,
        None => draw(&Draw {
            loads: [options.number("rdma", 0)?, options.number("tcp", 80)?],
            bursts: [
                options.number("rdma-burst", 2_000_000)?,
                options.number("tcp-burst", 0)?,
            ],
            queries: options.number("queries", 20)?,
            until: Time::ZERO + Duration::from_ms(options.number("ms", 50)?),
            seed,
        }),
    };
    let line = |flow: &Start| {
        let start = (flow.at - Time::ZERO).as_ps() / 1_000;
        let Start {
            from,
            to,
            size,
            kind,
            path,
            ..
        } = flow;
        format!("{from} {to} {size} {start} {kind} {path}")
    };
    if let Some(file) = options.word("write") {
        let lines: String = flows.iter().map(|flow| line(flow) + "\n").collect();
        std::fs::write(file, lines)?;
    }
    let sharing = options.word("sharing").unwrap_or("reverie");
    let mut mmu = match sharing {
        "reverie" | "reverie-ns3" => reverie(),
        "sonic" => sonic(),
        other => return Err(format!("no sharing={other}").into()),
    };
    if sharing == "reverie-ns3" {
        mmu.is_unscheduled = |header| match header {
            Either::First(_) => false,
            Either::Second(Either::First(tcp) | Either::Second(tcp)) => is_unscheduled(tcp),
        };
    }
    if let Sharing::Reverie { gamma, .. } = &mut mmu.sharing {
        *gamma = options.number("gamma", 999)? as f64 / 1_000.0;
    }
    let fcts = simulate(&flows, mmu, (seed, options.number("threads", 1)? as usize))?;
    if options.number("each", 0)? > 0 {
        for (flow, fct) in flows.iter().zip(&fcts) {
            println!("{} {}", line(flow), fct.as_ps() / 1_000);
        }
    }
    println!("FCT slowdown             flows  median    mean     99%");
    for (tcp, name) in [(0, "RDMA"), (2, "TCP")] {
        for of in ["bursts", "up to 100 kB", "from 1 MB"] {
            let of_kind = flows.iter().zip(&fcts).filter(|(flow, _)| {
                let burst = flow.kind & 1 != 0;
                flow.kind & 2 == tcp
                    && match of {
                        "bursts" => burst,
                        "up to 100 kB" => !burst && flow.size <= 100_000,
                        _ => !burst && flow.size >= 1_000_000,
                    }
            });
            let slowdown = |(flow, fct): (&Start, &Duration)| {
                fct.as_ps() as f64
                    / (BASE_RTT + FABRIC.host_link.speed.time(flow.size)).as_ps() as f64
            };
            let mut slowdowns: Vec<f64> = of_kind.map(slowdown).collect();
            slowdowns.sort_by(f64::total_cmp);
            if let Some(tail) = percentile(&slowdowns) {
                println!(
                    "{:22} {:7} {:7.2} {:7.2} {tail:7.2}",
                    format!("{name}, {of}"),
                    slowdowns.len(),
                    slowdowns[slowdowns.len() / 2],
                    slowdowns.iter().sum::<f64>() / slowdowns.len() as f64,
                );
            }
        }
    }
    Ok(())
}
