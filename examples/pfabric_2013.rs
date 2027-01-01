//! flow completion times on 144 hosts under pFabric (Alizadeh et al., SIGCOMM 2013), pHost (Gao
//! et al., CoNEXT 2015), PIAS (Bai et al., NSDI 2015) and dcPIM (Cai et al., SIGCOMM 2022):
//!   cargo run --release --features mimalloc --example pfabric_2013 -- [paper=pfabric-2013] [scheme=pfabric] [workload=web-search] [load=600] [ms=100] [permutation=0] [incast=N,BYTES] [host=NS] [window=23] [probe=5] [queue=BYTES] [seed=1] [threads=1] [until=0] [flows=FILE] [write=FILE] [each=0]
//! flows of the workload, web-search, data-mining or imc10, arrive as a Poisson process at `load`
//! thousandths of the hosts' links for `ms` milliseconds, and all run to their end. with
//! `permutation=1` each host sends to one other. with `incast` N flows of BYTES go to one host
//! at once in their place.
//! `paper` has the network and the parameters: pfabric-2013, phost-2015, pias-2015 or
//! dcpim-2022. `scheme` is pfabric, phost, fastpass, dcpim, dctcp or pias, or las, which is
//! pFabric by the bytes that a flow has sent, or ideal: a central scheduler that gives both
//! ends of a flow to the one with the least left (Algorithm 1 of the pFabric paper).
//! `host` is the delay in a host, in ns each time a packet enters or leaves it, `window` the
//! most packets that pFabric and DCTCP have in flight, 0 for no limit, `probe` the timeouts in
//! a row after which pFabric is in probe mode, 0 for never, and `queue` the bytes that a queue
//! holds, but not under DCTCP and PIAS. prints the packets dropped in the queues of the hosts,
//! in the fabric and at the last hop, as the part of all bytes that they are too, and when the
//! last flow ended. then the flow completion time (FCT) over that of the flow alone: the mean
//! of all flows, the mean and the 99th percentile up to 100 kB, and the mean above 10 MB.
//! `until` ends the run after so many ms, 0 when all flows have ended, and the numbers are of
//! the flows that have. `each=1` first prints the FCT of each flow in ns, or 0. `write` puts
//! the flows into FILE and `flows` takes them from there, a line
//! `id seconds 0 0 packets 0 0 from to` per flow, as YAPS reads them

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::presets::dcpim_2022::{self, DCPIM};
use margay::model::presets::pfabric_2013::{
    DATA_MINING, DCTCP_QUEUE, FABRIC, HOST_DELAY, PFABRIC, QUEUE, RENO, TCP_DCTCP, WEB_SEARCH,
};
use margay::model::presets::phost_2015::{self, IMC10};
use margay::model::presets::pias_2015;
use margay::model::tcp::{self, Config, Rank, Tcp};
use margay::model::workload::{Arrival, poisson};
use margay::model::{
    Dcpim, Fastpass, Flow, HostId, LeafSpine, Link, Loss, LossReason, Multipath, Network, Phost,
    Queue, Random, Rate, Record, Transport,
};
use options::Options;
use std::error::Error;

type Fail = Box<dyn Error>;

const MSS: u64 = 1_460;
const HEADER: u64 = 40;

/// a network, and what a host adds each time a packet enters or leaves it
type Fabric = (LeafSpine<'static>, Duration);

/// what a paper simulates
struct Paper {
    fabric: Fabric,
    /// bytes, of any scheme but the two that follow
    queue: u64,
    pfabric: (Config, Queue),
    dctcp: (Config, Queue),
}

fn paper(name: &str) -> Option<Paper> {
    let pfabric = Paper {
        fabric: (FABRIC, HOST_DELAY),
        queue: QUEUE.size,
        pfabric: (PFABRIC, QUEUE),
        dctcp: (TCP_DCTCP, DCTCP_QUEUE),
    };
    Some(match name {
        "pfabric-2013" => pfabric,
        "phost-2015" => Paper {
            fabric: (FABRIC, Duration::ZERO),
            pfabric: (phost_2015::PFABRIC, QUEUE),
            ..pfabric
        },
        "pias-2015" => Paper {
            fabric: (FABRIC, pias_2015::HOST_DELAY),
            queue: pias_2015::PFABRIC_QUEUE.size,
            pfabric: (pias_2015::PFABRIC, pias_2015::PFABRIC_QUEUE),
            dctcp: (pias_2015::TCP_DCTCP, pias_2015::QUEUE),
        },
        "dcpim-2022" => Paper {
            fabric: (dcpim_2022::FABRIC, Duration::ZERO),
            queue: dcpim_2022::QUEUE_SIZE,
            ..pfabric
        },
        _ => return None,
    })
}

/// the FCT of a flow alone: its bytes at the host's speed, and then the last packet over the
/// other links and its ACK back
fn alone(flow: &Arrival, (fabric, host): Fabric) -> Duration {
    let (edge, core) = (fabric.host_link, fabric.fabric_link);
    let packets = flow.size.div_ceil(MSS);
    let last = flow.size - (packets - 1) * MSS + HEADER;
    // the last packet waits behind a full one where it is shorter
    let full = if packets > 1 { MSS + HEADER } else { last };
    let wire = flow.size + packets * HEADER + full;
    let mut time = edge.speed.time(wire) + edge.speed.time(2 * HEADER);
    time = time + (edge.delay + host) * 4;
    let rack = |host| host / fabric.hosts_per_leaf;
    if rack(flow.src) != rack(flow.dst) {
        time = time + core.speed.time(2 * full) + core.speed.time(2 * HEADER) + core.delay * 4;
    }
    time
}

/// by flow. none if it has not ended
type Fcts = Vec<Option<Duration>>;

/// FCTs when at every moment the flows with the least left have both their hosts' links
fn ideal(flows: &[Arrival], fabric: Fabric) -> Fcts {
    let edge = fabric.0.host_link.speed;
    let wire = |flow: &Arrival| edge.time(flow.size + flow.size.div_ceil(MSS) * HEADER);
    let mut fct = vec![None; flows.len()];
    // what is left of each flow, as time at full speed, and its number
    let mut active: Vec<(Duration, usize)> = Vec::new();
    let (mut now, mut next) = (Time::ZERO, 0);
    while next < flows.len() || !active.is_empty() {
        active.sort_unstable();
        let (mut sends, mut receives) = ([false; 144], [false; 144]);
        let mut running = Vec::new();
        for (place, (_, id)) in active.iter().enumerate() {
            let Arrival { src, dst, .. } = flows[*id];
            let (out, into) = (&mut sends[src as usize], &mut receives[dst as usize]);
            if !*out && !*into {
                (*out, *into) = (true, true);
                running.push(place);
            }
        }
        let ends = running.iter().map(|place| now + active[*place].0).min();
        let arrives = flows.get(next).map(|flow| flow.start);
        let then = ends
            .into_iter()
            .chain(arrives)
            .min()
            .expect("something is left");
        for place in running {
            active[place].0 = active[place].0 - (then - now);
        }
        now = then;
        active.retain(|(left, id)| {
            if *left == Duration::ZERO {
                let flow = &flows[*id];
                fct[*id] = Some((now - flow.start) + (alone(flow, fabric) - wire(flow)));
            }
            *left > Duration::ZERO
        });
        while let Some(flow) = flows.get(next).filter(|flow| flow.start <= now) {
            active.push((wire(flow), next));
            next += 1;
        }
    }
    fct
}

/// packets, and percent of all bytes: in hosts, in the fabric and at the last hop
type Dropped = [(u64, f64); 3];

/// FCTs in a network with `transport` at each host and `queues` at every port, and what was
/// dropped. `ended` takes the flow and its FCT out of a record
fn simulate<T>(
    flows: &[Arrival],
    (transport, arbiter, queues): (impl Fn(u32) -> T, Option<T>, &[Queue]),
    ended: impl Fn(T::Record) -> Option<(u32, Duration)>,
    (fabric, host): Fabric,
    (seed, threads, until): (u64, usize, Time),
) -> Result<(Fcts, Dropped), Fail>
where
    T: Transport,
{
    let mut network = Network::new(seed);
    network.multipath(Multipath::RoundRobin);
    let host_link = Link {
        delay: fabric.host_link.delay + host,
        ..fabric.host_link
    };
    let fabric = LeafSpine {
        host_link,
        switch_queues: queues,
        host_queues: queues,
        ..fabric
    };
    let fabric = fabric.build(&mut network, |host| (transport(host), ()))?;
    if let Some(arbiter) = arbiter {
        network.host(fabric.leaves[0], host_link, (queues, queues), arbiter, ())?;
    }
    for (id, flow) in (0..).zip(flows) {
        let Arrival {
            start,
            src,
            dst,
            size,
        } = *flow;
        let dst = fabric.hosts[dst as usize];
        network.start(start, fabric.hosts[src as usize], Flow::new(dst, id, size))?;
    }
    let (inputs, nodes) = network.build()?;
    let mut run = Parallel::new(inputs, threads);
    let (mut fcts, mut dropped) = (vec![None; flows.len()], [(0, 0); 3]);
    let mut trace = Vec::new();
    run.run(until, &mut trace)?;
    for (_, node, record) in trace {
        match record {
            Record::Transport(record) => {
                if let Some((flow, fct)) = ended(record) {
                    fcts[flow as usize] = Some(fct);
                }
            }
            Record::Loss(Loss {
                reason: LossReason::QueueFull,
                dst,
                bytes,
                ..
            }) => {
                let last = nodes.switches[dst.switch().0 as usize];
                let place = match run.node(node).host() {
                    Some(_) => 0,
                    None => 1 + usize::from(node == last),
                };
                dropped[place].0 += 1;
                dropped[place].1 += u64::from(bytes);
            }
            _ => {}
        }
    }
    let ports = nodes.hosts.iter().flat_map(|host| run.node(*host).ports());
    let sent: u64 = ports.map(|port| port.counters().bytes).sum();
    let all = (sent + dropped[0].1).max(1);
    eprintln!("{} events", run.events());
    let percent = |(packets, bytes)| (packets, 100.0 * bytes as f64 / all as f64);
    Ok((fcts, dropped.map(percent)))
}

fn read(text: &str) -> Result<Vec<Arrival>, Fail> {
    let flow = |line: &str| -> Result<Arrival, Fail> {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [_, seconds, _, _, packets, _, _, src, dst] = fields[..] else {
            return Err(format!("not a flow: {line}").into());
        };
        Ok(Arrival {
            start: Time::from_ps((seconds.parse::<f64>()? * 1e12) as u64),
            src: src.parse()?,
            dst: dst.parse()?,
            size: packets.parse::<u64>()? * MSS,
        })
    };
    let mut flows: Vec<Arrival> = text.lines().map(flow).collect::<Result<_, _>>()?;
    // the ids of a host go up with time
    flows.sort_by_key(|flow| flow.start);
    Ok(flows)
}

fn main() -> Result<(), Fail> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let options = Options::new(
        &words,
        "paper workload load scheme ms permutation incast host window probe queue seed threads until \
         flows write each",
    )?;
    let name = options.word("paper").unwrap_or("pfabric-2013");
    let paper = paper(name).ok_or_else(|| {
        format!("paper={name}: pfabric-2013, phost-2015, pias-2015 or dcpim-2022")
    })?;
    let mut fabric = paper.fabric;
    if options.word("host").is_some() {
        fabric.1 = Duration::from_ns(options.number("host", 0)?);
    }
    let (edge, hosts) = (
        fabric.0.host_link.speed,
        FABRIC.leaves * FABRIC.hosts_per_leaf,
    );
    let seed = options.number("seed", 1)?;
    let sizes = match options.word("workload").unwrap_or("web-search") {
        "web-search" => WEB_SEARCH,
        "data-mining" => DATA_MINING,
        "imc10" => IMC10,
        other => {
            return Err(format!("workload={other}: web-search, data-mining or imc10").into());
        }
    };
    let flows = match (options.word("flows"), options.word("incast")) {
        (Some(file), _) => read(&std::fs::read_to_string(file)?)?,
        (None, Some(incast)) => {
            let (count, bytes) = incast.split_once(',').ok_or("incast=N,BYTES")?;
            let (start, dst, size) = (Time::ZERO, 0, bytes.parse()?);
            let from = 1..=count.parse()?;
            from.map(|src| Arrival {
                start,
                src,
                dst,
                size,
            })
            .collect()
        }
        (None, None) => {
            let until = Time::ZERO + Duration::from_ms(options.number("ms", 100)?);
            let offered = Rate(Rate::of(edge).0 / 1_000 * options.number("load", 600)?);
            let mut flows = poisson(seed, hosts, sizes, offered, until);
            let permutation = options.number("permutation", 0)? > 0;
            for flow in &mut flows {
                flow.size = flow.size.div_ceil(MSS) * MSS;
                if permutation {
                    // in the next rack but one, or the next
                    flow.dst = (flow.src + FABRIC.hosts_per_leaf + 1) % hosts;
                }
            }
            flows
        }
    };
    if let Some(file) = options.word("write") {
        let lines = flows.iter().enumerate().map(|(id, flow)| {
            let Arrival {
                start,
                src,
                dst,
                size,
            } = flow;
            let seconds = format!(
                "{}.{:012}",
                start.as_ps() / 1_000_000_000_000,
                start.as_ps() % 1_000_000_000_000
            );
            format!("{id} {seconds} 0 0 {} 0 0 {src} {dst}\n", size / MSS)
        });
        std::fs::write(file, lines.collect::<String>())?;
    }
    let window = |config: Config| -> Result<Config, Fail> {
        let least = config.receive_window.unwrap_or(0);
        let window = options.number("window", least.into())? as u32;
        let probe = options.number("probe", config.probe_mode_after.unwrap_or(0).into())? as u32;
        Ok(Config {
            receive_window: Some(window).filter(|window| *window > 0),
            probe_mode_after: Some(probe).filter(|probe| *probe > 0),
            ..config
        })
    };
    let until = match options.number("until", 0)? {
        0 => Time::MAX,
        ms => Time::ZERO + Duration::from_ms(ms),
    };
    let run = (seed, options.number("threads", 1)? as usize, until);
    let size = options.number("queue", paper.queue)?;
    let tcp = |config: Config, queue| {
        let queues = vec![queue; config.demotion_thresholds.len() + 1];
        let ended = |record| match record {
            tcp::Record::Completion { flow, fct, .. } => Some((flow, fct)),
            _ => None,
        };
        let tcp = Tcp::new(config, RENO);
        let tcp = |_| tcp.clone();
        simulate(&flows, (tcp, None, &queues), ended, fabric, run)
    };
    let (fcts, dropped) = match options.word("scheme").unwrap_or("pfabric") {
        "pfabric" => {
            let (config, queue) = paper.pfabric;
            tcp(window(config)?, Queue { size, ..queue })?
        }
        "las" => {
            let config = Config {
                rank: Rank::Las,
                ..paper.pfabric.0
            };
            tcp(
                window(config)?,
                Queue {
                    size,
                    ..paper.pfabric.1
                },
            )?
        }
        "dctcp" => tcp(window(paper.dctcp.0)?, paper.dctcp.1)?,
        "pias" => {
            let thresholds = match options.word("workload") {
                Some("data-mining") => &pias_2015::DATA_MINING_THRESHOLDS,
                _ => &pias_2015::WEB_SEARCH_THRESHOLDS,
            };
            let load = options.number("load", 600)?.clamp(500, 900);
            let config = Config {
                demotion_thresholds: &thresholds[(load as usize - 450) / 100],
                ..pias_2015::TCP_DCTCP
            };
            tcp(window(config)?, pias_2015::QUEUE)?
        }
        "phost" => {
            let phost = |_| Phost::new(phost_2015::phost(edge));
            let queues = [Queue::new(size); 3];
            let ended = |done: margay::model::phost::Completion| Some((done.flow, done.fct));
            simulate(&flows, (phost, None, &queues), ended, fabric, run)?
        }
        "fastpass" => {
            let config = phost_2015::fastpass(edge);
            let endpoint = |_| Fastpass::endpoint(config, HostId(hosts));
            let arbiter = Some(Fastpass::arbiter(config));
            let queues = [Queue::new(size); 2];
            let ended = |done: margay::model::fastpass::Completion| Some((done.flow, done.fct));
            simulate(&flows, (endpoint, arbiter, &queues), ended, fabric, run)?
        }
        "dcpim" => {
            let dcpim = |host| Dcpim::new(DCPIM, Random::new(seed, host, 0));
            let queues = [Queue::new(size); 7];
            let ended = |done: margay::model::dcpim::Completion| Some((done.flow, done.fct));
            simulate(&flows, (dcpim, None, &queues), ended, fabric, run)?
        }
        "ideal" => (ideal(&flows, fabric), Dropped::default()),
        other => {
            return Err(format!(
                "scheme={other}: pfabric, las, phost, fastpass, dcpim, dctcp, pias or ideal"
            )
            .into());
        }
    };
    if options.number("each", 0)? > 0 {
        for (id, fct) in fcts.iter().enumerate() {
            println!("{id} {}", fct.map_or(0, |fct| fct.as_ps() / 1_000));
        }
    }
    let ended: Vec<(&Arrival, Duration)> = (flows.iter().zip(&fcts))
        .filter_map(|(flow, fct)| Some((flow, (*fct)?)))
        .collect();
    let of = format!("{} of {} flows completed", ended.len(), flows.len());
    if until == Time::MAX && ended.len() < flows.len() {
        return Err(of.into());
    }
    let [hosts, switches, last] =
        dropped.map(|(packets, percent)| format!("{packets} packets ({percent:.2}% of all bytes)"));
    println!("dropped {hosts} in hosts, {switches} in the fabric and {last} at the last hop");
    let Some(last) = ended.iter().map(|(flow, fct)| flow.start + *fct).max() else {
        println!("{of}");
        return Ok(());
    };
    let slowdown = |least: u64, most: u64| {
        let mut slowdowns: Vec<f64> = (ended.iter())
            .filter(|(flow, _)| flow.size > least && flow.size <= most)
            .map(|(flow, fct)| fct.as_ps() as f64 / alone(flow, fabric).as_ps() as f64)
            .collect();
        slowdowns.sort_by(f64::total_cmp);
        slowdowns
    };
    // of none it is NaN
    let mean = |values: &[f64]| values.iter().sum::<f64>() / values.len() as f64;
    let (all, small, large) = (
        slowdown(0, u64::MAX),
        slowdown(0, 100_000),
        slowdown(10_000_000, u64::MAX),
    );
    let tail = small
        .get(small.len() * 99 / 100)
        .copied()
        .unwrap_or(f64::NAN);
    println!(
        "{of}, the last at {:.3} ms, normalized FCT: mean {:.3}, up to 100 kB mean {:.3} and 99th {tail:.3}, above 10 MB mean {:.3}",
        last.as_ps() as f64 / 1e9,
        mean(&all),
        mean(&small),
        mean(&large)
    );
    Ok(())
}
