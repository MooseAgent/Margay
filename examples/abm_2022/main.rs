//! buffer management in a leaf-spine fabric under incast (Addanki et al., SIGCOMM 2022):
//!   cargo run --release --features mimalloc --example abm_2022 -- [buffer=abm] [tcp=ns3] [racks=8] [load=40] [burst=30] [queries=2] [ms=300] [seed=1] [threads=1] [flows=FILE] [write=FILE] [each=0]
//! `buffer` is abm (active buffer management), dt (dynamic thresholds), cs (complete sharing)
//! or fab (flow-aware buffers), and abm-ns3 is abm as the authors' simulator has it. `tcp` is
//! ns3, the CUBIC of that simulator, cubic, that of RFC 9438, or reno. 32 hosts in each of
//! `racks` racks start web search flows to other racks for `ms` milliseconds, at `load` percent
//! of the uplinks. and `queries` times a second each host asks all hosts of another rack, which
//! answer at once with `burst` percent of a switch's buffer in all.
//!
//! prints the FCT slowdown of these answers, of flows up to 100 kB and of flows from 1 MB on.
//! FCT is from the start to the last byte at the receiver, and slowdown is relative to an RTT
//! and the time on a link. `write` puts the flows into FILE and `flows` takes them from there, a
//! line `from to bytes start answer` for each with the start in ns. `each=1` prints these
//! lines with the FCT in ns

mod cubic;

use cubic::Ns3Cubic;
use margay::kernel::{Duration, Parallel, Time};
use margay::model::presets::abm_2022::{self, BASE_RTT, BUFFER_SIZE, FABRIC, LINK};
use margay::model::presets::ns3_datacenter_4dd55d8::{self as ns3_datacenter, TCP};
use margay::model::presets::{hpcc_2019::WEB_SEARCH, rfc_9438};
use margay::model::program::abm::{self, Abm};
use margay::model::program::{Events, Program};
use margay::model::tcp::{self, Algorithm, Cause, CongestionControl, Header, Tcp};
use margay::model::workload::exponential;
use margay::model::{
    Address, Admission, Alpha, Application, Buffer, Descriptor, Flow, Host, LeafSpine, Managed,
    Network, Queues, Random, ReceivedFlow, Record, TrafficManager,
};
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::error::Error;

type Fail = Box<dyn Error>;

const SPINES: u32 = FABRIC.spines;
const HOSTS: u32 = FABRIC.hosts_per_leaf;

/// one web search flow, or one answer to a query
#[derive(Clone, Copy)]
struct Start {
    at: Time,
    from: u32,
    to: u32,
    size: u64,
    answer: bool,
}

/// starts flows, and writes down when one has arrived in full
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

/// flow-aware buffers as the authors have them: dynamic thresholds, with a large alpha for a
/// flow that sent less than 15 segments since it last paused for 5 ms
#[derive(Clone, Default)]
struct Fab {
    /// bytes of each flow, and when its last packet came
    flows: BTreeMap<(Address, u32), (u64, Time)>,
}

impl TrafficManager<Header> for Fab {
    type Timer = Infallible;
    type Registers = ();

    const EVENTS: Events = Events::NONE.ingress();

    fn enqueue<Q>(&mut self, port: u32, packet: Descriptor<Q::Shim>, queues: &mut Q) -> Admission
    where
        Q: Queues<Header, Self>,
    {
        let flow = match queues.header(&packet) {
            Some(Header::Data { flow, .. }) => Some((packet.src(), *flow)),
            _ => None,
        };
        // an ACK is one of a short flow
        let bytes = flow.map_or(0, |flow| {
            let now = queues.now();
            let (bytes, last) = self.flows.entry(flow).or_insert((0, now));
            if now - *last > Duration::from_ms(5) {
                *bytes = 0;
            }
            (*bytes, *last) = (*bytes + u64::from(packet.bytes()), now);
            *bytes
        });
        let free = queues.free_buffer().unwrap_or(0);
        let threshold = if bytes < 21_000 { free << 10 } else { free / 2 };
        queues.enqueue(port, packet, threshold)
    }
}

/// switches that only forward, with ABM
fn abm(config: abm::Config<Header>) -> Managed<(), Abm<Header>> {
    Managed::new((), Abm::new(config))
}

/// web search flows and answers to queries, by their starts
fn draw(racks: u32, load: u64, (burst, queries): (u64, u64), until: Time, seed: u64) -> Vec<Start> {
    // the uplinks of a rack have as many hosts' speed as there are spines
    let bits = 10_000_000_000 * load / 100 * u64::from(SPINES) / u64::from(HOSTS);
    let mut flows = Vec::new();
    for host in 0..racks * HOSTS {
        let other = |random: &mut Random| {
            let rack = host / HOSTS + 1 + random.below(u64::from(racks) - 1) as u32;
            rack % racks * HOSTS
        };
        let mut random = Random::new(seed, host, 1);
        let ps = (WEB_SEARCH.mean() * 8_000_000_000).checked_div(bits);
        let mut at = Time::ZERO;
        while let Some(ps) = ps {
            at = at + exponential(Duration::from_ps(ps * 1_000), &mut random);
            if at >= until {
                break;
            }
            flows.push(Start {
                at,
                from: host,
                to: other(&mut random) + random.below(HOSTS.into()) as u32,
                size: WEB_SEARCH.sample(&mut random),
                answer: false,
            });
        }
        let mut random = Random::new(seed, host, 2);
        let ps = 1_000_000_000_000_u64.checked_div(queries);
        let mut at = Time::ZERO;
        while let Some(ps) = ps {
            at = at + exponential(Duration::from_ps(ps), &mut random);
            if at >= until {
                break;
            }
            let rack = other(&mut random);
            flows.extend((rack..rack + HOSTS).map(|from| Start {
                at,
                from,
                to: host,
                size: BUFFER_SIZE * burst / 100 / u64::from(HOSTS),
                answer: true,
            }));
        }
    }
    flows.sort_by_key(|flow| (flow.at, flow.from, flow.to));
    flows
}

fn read(text: &str) -> Result<Vec<Start>, Fail> {
    let flow = |line: &str| -> Result<Start, Fail> {
        let words: Result<Vec<u64>, _> = line.split_whitespace().map(str::parse).collect();
        let [from, to, size, start, answer] = words?[..] else {
            return Err(format!("not a flow: {line}").into());
        };
        Ok(Start {
            at: Time::ZERO + Duration::from_ns(start),
            from: from as u32,
            to: to as u32,
            size,
            answer: answer > 0,
        })
    };
    let mut flows: Vec<Start> = text.lines().map(flow).collect::<Result<_, _>>()?;
    // the ids of a host go up with time
    flows.sort_by_key(|flow| flow.at);
    Ok(flows)
}

/// the FCT of each flow
fn simulate<S, C>(
    (program, alpha): (S, Option<Alpha>),
    control: &C,
    (racks, flows): (u32, &[Start]),
    (seed, threads): (u64, usize),
) -> Result<Vec<Duration>, Fail>
where
    S: Program<Header, Message = Infallible, Input = Infallible, Record = Infallible>,
    C: CongestionControl + Send,
{
    let mut network = Network::with_program(seed, program);
    network.buffer(Buffer {
        alpha,
        ..Buffer::new(BUFFER_SIZE)
    });
    let fabric = LeafSpine {
        leaves: racks,
        ..FABRIC
    };
    let fabric = fabric.build(&mut network, |_| (Tcp::new(TCP, control.clone()), Receive))?;
    for (id, flow) in (0..).zip(flows) {
        let (dst, size) = (fabric.hosts[flow.to as usize], flow.size);
        let from = fabric.hosts[flow.from as usize];
        network.start(flow.at, from, Flow::new(dst, id, size))?;
    }
    let (inputs, _) = network.build()?;
    let mut run = Parallel::new(inputs, threads);
    let mut trace = Vec::new();
    run.run(Time::MAX, &mut trace)?;
    let (mut fcts, mut dropped, mut timeouts) = (vec![None; flows.len()], 0, 0);
    for (time, _, record) in trace {
        match record {
            Record::App(id) => fcts[id as usize] = Some(time - flows[id as usize].at),
            Record::Loss(_) => dropped += 1,
            Record::Transport(tcp::Record::CwndReduced {
                cause: Cause::Timeout,
                ..
            }) => timeouts += 1,
            _ => {}
        }
    }
    println!("{dropped} packets dropped, {timeouts} timeouts");
    let fcts: Option<Vec<Duration>> = fcts.into_iter().collect();
    fcts.ok_or("not every flow has completed".into())
}

fn with<C: CongestionControl + Send>(
    control: &C,
    buffer: &str,
    flows: (u32, &[Start]),
    how: (u64, usize),
) -> Result<Vec<Duration>, Fail> {
    match buffer {
        "abm" => simulate((abm(abm_2022::abm()), None), control, flows, how),
        "abm-ns3" => simulate((abm(ns3_datacenter::abm()), None), control, flows, how),
        "dt" => simulate(((), Some(Alpha::new(1, 2))), control, flows, how),
        "cs" => simulate(((), None), control, flows, how),
        "fab" => simulate(
            (Managed::new((), Fab::default()), None),
            control,
            flows,
            how,
        ),
        other => Err(format!("buffer={other}: abm, abm-ns3, dt, cs or fab").into()),
    }
}

fn main() -> Result<(), Fail> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let known = [
        "buffer", "tcp", "racks", "load", "burst", "queries", "ms", "seed", "threads", "flows",
        "write", "each",
    ];
    let mut given = BTreeMap::new();
    for argument in &arguments {
        let pair = argument.split_once('=');
        let Some((key, value)) = pair.filter(|(key, _)| known.contains(key)) else {
            return Err(format!("{argument}: not one of {}", known.join("=, ")).into());
        };
        given.insert(key, value);
    }
    let word = |name: &str, default| given.get(name).copied().unwrap_or(default);
    let option =
        |name: &str, default: u64| given.get(name).map_or(Ok(default), |word| word.parse());
    let (racks, seed) = (option("racks", 8)?.max(2) as u32, option("seed", 1)?);
    let bursts = (option("burst", 30)?, option("queries", 2)?);
    let until = Time::ZERO + Duration::from_ms(option("ms", 300)?);
    let flows = match given.get("flows") {
        Some(file) => read(&std::fs::read_to_string(file)?)?,
        None => draw(racks, option("load", 40)?, bursts, until, seed),
    };
    let line = |flow: &Start| {
        let (start, answer) = ((flow.at - Time::ZERO).as_ps() / 1_000, flow.answer as u8);
        format!("{} {} {} {start} {answer}", flow.from, flow.to, flow.size)
    };
    if let Some(file) = given.get("write") {
        let lines: String = flows.iter().map(|flow| line(flow) + "\n").collect();
        std::fs::write(file, lines)?;
    }

    let how = (seed, option("threads", 1)? as usize);
    let (buffer, of) = (word("buffer", "abm"), (racks, &flows[..]));
    let fcts = match word("tcp", "ns3") {
        "ns3" => with(&Ns3Cubic::default(), buffer, of, how),
        "cubic" => with(&rfc_9438::CUBIC, buffer, of, how),
        "reno" => with(&Algorithm::RENO, buffer, of, how),
        other => Err(format!("tcp={other}: ns3, cubic or reno").into()),
    }?;
    if option("each", 0)? > 0 {
        for (flow, fct) in flows.iter().zip(&fcts) {
            println!("{} {}", line(flow), fct.as_ps() / 1_000);
        }
    }
    println!("FCT slowdown       flows  median    mean     99%");
    for name in ["answers", "up to 100 kB", "from 1 MB"] {
        let of_kind = flows.iter().zip(&fcts).filter(|(flow, _)| match name {
            "answers" => flow.answer,
            "up to 100 kB" => !flow.answer && flow.size <= 100_000,
            _ => flow.size >= 1_000_000,
        });
        let slowdown = |(flow, fct): (&Start, &Duration)| {
            fct.as_ps() as f64 / (BASE_RTT + LINK.speed.time(flow.size)).as_ps() as f64
        };
        let mut slowdowns: Vec<f64> = of_kind.map(slowdown).collect();
        slowdowns.sort_by(f64::total_cmp);
        if let Some(last) = slowdowns.len().checked_sub(1) {
            println!(
                "{name:16} {:7} {:7.2} {:7.2} {:7.2}",
                slowdowns.len(),
                slowdowns[last / 2],
                slowdowns.iter().sum::<f64>() / slowdowns.len() as f64,
                slowdowns[(slowdowns.len() * 99 / 100).min(last)],
            );
        }
    }
    Ok(())
}
