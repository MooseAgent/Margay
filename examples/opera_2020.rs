//! Opera (Mellette et al., NSDI 2020): racks joined by rotor switches. web search flows by NDP on
//! the paths that the circuits of the moment make (figure 9), or bulk flows by RotorLB, which
//! waits for direct circuits (figure 8):
//!   cargo run --release --features mimalloc --example opera_2020 -- TOPOLOGY FLOWS [bulk=0] [until=100] [window=20] [paths=0] [indirect=0] [seed=1] [threads=1]
//! TOPOLOGY and FLOWS are files of the authors' simulator, `topologies/dynexp_*.txt` and
//! `Figure*/opera/traffic_gen/*.htsim`. `paths=1`: every packet of NDP takes the path that the
//! topology file names for its racks. without it the network works out all shortest paths over
//! the circuits of the moment, and packets are sprayed over them. `bulk=1`: all flows go by
//! RotorLB, over one hop, or with `indirect=1` over two where there is room. runs until `until`
//! milliseconds and prints a line for each flow that ended, as that simulator does: source,
//! destination, bytes, FCT and start in milliseconds

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::presets::opera_sim_c098613 as preset;
use margay::model::program::Events;
use margay::model::program::scheduled::RoutingSchedule;
use margay::model::rotor_lb::{self, Direct, RotorLb};
use margay::model::{
    Asic, Descriptor, Flow, HostId, Link, Loss, LossReason, Ndp, Network, Program, Queue, Random,
    Record, RotorSchedule, SwitchId, Transport, ndp,
};
use options::Options;
use std::convert::Infallible;
use std::error::Error;
use std::io::{BufRead, BufReader};
use std::sync::Arc;

type Fail = Box<dyn Error>;

/// of a host, with the least delay there can be
const LINK: Link = Link::new(preset::SPEED, Duration::from_ps(1));
/// a circuit switch is halfway between two racks
const FIBER: Link = Link {
    delay: Duration::from_ps(preset::DELAY.as_ps() / 2),
    ..LINK
};
const HOST: [Queue; 2] = [Queue::new(u64::MAX); 2];

fn numbers<N: std::str::FromStr>(line: &str) -> Result<Vec<N>, Fail>
where
    N::Err: Error + 'static,
{
    Ok(line
        .split_whitespace()
        .map(str::parse)
        .collect::<Result<_, _>>()?)
}

struct Topology {
    hosts: usize,
    racks: usize,
    rotors: usize,
    /// a third of the slices: each ends with the reconfiguration of one rotor, `guard` after
    /// its start
    period: Duration,
    guard: Duration,
    /// per slice, rack and rotor: the rack at the other end, or -1
    circuits: Vec<Vec<i32>>,
    labels: Labels,
}

/// the paths of the topology file
#[derive(Clone)]
struct Labels {
    period: Duration,
    racks: u32,
    /// per period, source rack and destination rack: the ports on the way
    ports: Arc<Vec<Vec<u8>>>,
}

/// the program of every rack switch
#[derive(Clone, Default)]
struct Routing {
    schedule: Arc<RoutingSchedule>,
    /// in place of the schedule
    labels: Option<Labels>,
}

/// written by the first switch, which counts as hop 0
#[derive(Clone, Copy, Hash)]
struct Way {
    /// time slice, or place in `Labels::ports`
    route: u32,
    hop: u8,
}

impl<H> Program<H> for Routing {
    type Shim = Option<Way>;
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = ();

    const EVENTS: Events = Events::NONE.ingress();
    const DUPLICATES_PACKETS: bool = false;

    fn ingress<X: Asic<H, Self>>(
        &mut self,
        _: u32,
        mut packet: Descriptor<Self::Shim>,
        asic: &mut X,
    ) {
        let (here, now, dst) = (asic.switch(), asic.now(), packet.dst().switch());
        if dst == here {
            return asic.send(packet.dst().port(), packet);
        }
        let shim = &mut packet.shim;
        let Some(labels) = &self.labels else {
            let first = || Way {
                route: self.schedule.slice(now),
                hop: 0,
            };
            let slice = shim.get_or_insert_with(first).route;
            match self.schedule.port(slice, here, &mut packet) {
                Some(port) => asic.send(port, packet),
                None => asic.unroutable(packet),
            }
            return;
        };
        let way = shim.get_or_insert_with(|| {
            let periods = labels.ports.len() as u64 / u64::from(labels.racks).pow(2);
            let period = now.as_ps() / labels.period.as_ps() % periods;
            Way {
                route: (period as u32 * labels.racks + here.0) * labels.racks + dst.0,
                hop: 0,
            }
        });
        let port = labels.ports[way.route as usize][usize::from(way.hop)];
        way.hop += 1;
        asic.send(port.into(), packet);
    }
}

fn topology(path: &str) -> Result<Topology, Fail> {
    let mut lines = BufReader::new(std::fs::File::open(path)?).lines();
    let mut line = || {
        lines
            .next()
            .ok_or("the topology ends too soon")?
            .map_err(Fail::from)
    };
    let [hosts, _, rotors, racks] = numbers::<usize>(&line()?)?[..] else {
        return Err("want hosts, downlinks, uplinks and racks".into());
    };
    let [slices, epsilon, delta, dark] = numbers::<u64>(&line()?)?[..] else {
        return Err("want the number of slices and three times".into());
    };
    let guard = Duration::from_ps(epsilon + delta);
    if Duration::from_ps(dark) != preset::RECONFIGURATION {
        return Err("rotors with another reconfiguration time than the preset's".into());
    }
    let circuits = (0..slices).map(|_| numbers::<i32>(&line()?));
    let circuits = circuits.collect::<Result<_, _>>()?;
    let period = guard + preset::RECONFIGURATION;
    let mut ports = vec![Vec::new(); slices as usize / 3 * racks * racks];
    let mut slice = 0;
    for line in lines {
        match numbers::<usize>(&line?)?[..] {
            [] => {}
            [next] => slice = next,
            // the three slices of a period have the same paths
            [from, to, ref path @ ..] if slice % 3 == 0 => {
                let path = path.iter().map(|port| *port as u8);
                ports[(slice / 3 * racks + from) * racks + to] = path.collect();
            }
            _ => {}
        }
    }
    Ok(Topology {
        hosts,
        racks,
        rotors,
        period,
        guard,
        circuits,
        labels: Labels {
            period,
            racks: racks as u32,
            ports: Arc::new(ports),
        },
    })
}

impl Topology {
    /// the matchings of one rotor. it reconfigures at the end of every period in which the
    /// third slice has no circuit for it
    fn rotation(&self, rotor: usize) -> Result<RotorSchedule, Fail> {
        let periods = self.circuits.len() / 3;
        let row = |slice: usize| (0..self.racks).map(move |rack| (slice, rack));
        let at = |(slice, rack): (usize, usize)| self.circuits[slice][rack * self.rotors + rotor];
        let ends: Vec<usize> = (0..periods)
            .filter(|period| row(3 * period + 2).all(|rack| at(rack) < 0))
            .collect();
        let every = periods / ends.len().max(1);
        let first = *ends.first().ok_or("a rotor that never turns")?;
        if (0..)
            .zip(&ends)
            .any(|(nth, end)| *end != first + nth * every)
        {
            return Err("a rotor that does not turn at even times".into());
        }
        let matching = |nth: usize| {
            // the first holds until the first turn, and each other from the period after one
            let period = (first + 1 + nth * every + periods - every) % periods;
            let peers = row(3 * period).map(|(slice, rack)| {
                let peer = at((slice, rack));
                // a rack that would face itself has no circuit
                (peer >= 0 && peer as usize != rack).then_some(peer as u32)
            });
            peers.collect()
        };
        Ok(RotorSchedule {
            first: Time::ZERO + self.period.times(first as u64) + self.guard,
            slot: self.period.times(every as u64),
            matchings: (0..ends.len()).map(matching).collect(),
        })
    }
}

fn main() -> Result<(), Fail> {
    let args: Vec<String> = std::env::args().collect();
    let [_, circuits, flows, rest @ ..] = &args[..] else {
        return Err(
            "usage: opera_2020 <topology> <flows> [bulk=0] [until=100] [window=20] [paths=0] \
             [indirect=0] [seed=1] [threads=1]"
                .into(),
        );
    };
    let options = Options::new(rest, "bulk until window paths indirect seed threads")?;
    let topology = topology(circuits)?;
    let how = How {
        until: Time::ZERO + Duration::from_ms(options.number("until", 100)?),
        window: options.number("window", 20)? as u32,
        seed: options.number("seed", 1)?,
        threads: options.number("threads", 1)? as usize,
    };
    let indirect = options.number("indirect", 0)? > 0;
    if options.number("bulk", 0)? > 0 {
        let network = direct(&topology, how.seed, indirect)?;
        return run(network, flows, &how, |record: rotor_lb::Completion| {
            record.flow
        });
    }
    if indirect {
        return Err("indirect=1 is for bulk=1".into());
    }
    let labels = (options.number("paths", 0)? != 0).then(|| topology.labels.clone());
    let network = expander(&topology, &how, labels)?;
    run(network, flows, &how, |record: ndp::Completion| record.flow)
}

struct How {
    until: Time,
    window: u32,
    seed: u64,
    threads: usize,
}

/// NDP over the expander that the circuits of the moment make
fn expander(
    topology: &Topology,
    how: &How,
    labels: Option<Labels>,
) -> Result<Network<Ndp, (), Routing>, Fail> {
    let mut network = Network::with_program(how.seed, Routing::default());
    network.min_packet(preset::ndp(0).header_size);
    let racks: Vec<SwitchId> = (0..topology.racks)
        .map(|_| network.switch(Duration::ZERO))
        .collect();
    for number in 0..topology.hosts {
        let rack = racks[number / (topology.hosts / topology.racks)];
        let random = Random::new(how.seed, number as u32, 0);
        let ndp = Ndp::new(preset::ndp(how.window), random);
        network.host(rack, LINK, (&preset::QUEUES, &HOST), ndp, ())?;
    }
    rotors(&mut network, topology, &racks, &preset::QUEUES)?;
    let schedule = Arc::new(network.routing_schedule(topology.guard)?);
    network.program(Routing { schedule, labels });
    Ok(network)
}

/// RotorLB over direct circuits, or over two of them
fn direct(
    topology: &Topology,
    seed: u64,
    indirect: bool,
) -> Result<Network<RotorLb, (), Direct>, Fail> {
    let mut network = Network::with_program(seed, Direct::default());
    let racks: Vec<SwitchId> = (0..topology.racks)
        .map(|_| network.switch(Duration::ZERO))
        .collect();
    rotors(&mut network, topology, &racks, &HOST)?;
    let circuits = Arc::new(network.circuit_schedule());
    for number in 0..topology.hosts {
        let rack = racks[number / (topology.hosts / topology.racks)];
        let config = rotor_lb::Config {
            indirect,
            ..preset::ROTOR_LB
        };
        let random = Random::new(seed, number as u32, 0);
        let host = RotorLb::new(config, circuits.clone(), random);
        network.host(rack, LINK, (&HOST, &HOST), host, ())?;
    }
    network.program(Direct(circuits));
    Ok(network)
}

/// joins the racks by rotor switches
fn rotors<T, S>(
    network: &mut Network<T, (), S>,
    topology: &Topology,
    racks: &[SwitchId],
    queues: &[Queue],
) -> Result<(), Fail>
where
    T: Transport,
    S: Program<T::Header>,
{
    for rotor in 0..topology.rotors {
        let ocs = network.ocs(preset::RECONFIGURATION);
        for rack in racks {
            network.fiber(*rack, ocs, FIBER, queues, Duration::ZERO)?;
        }
        network.rotate(ocs, topology.rotation(rotor)?)?;
    }
    Ok(())
}

/// has the flows of a file over `network`. `ended`: the flow whose end a record tells
fn run<T, S>(
    mut network: Network<T, (), S>,
    flows: &str,
    how: &How,
    ended: impl Fn(T::Record) -> u32,
) -> Result<(), Fail>
where
    T: Transport,
    S: Program<T::Header, Message = Infallible, Record = Infallible>,
    S: Program<T::Header>,
{
    let text = std::fs::read_to_string(flows)?;
    let flow = |line: &str| -> Result<[u64; 4], Fail> {
        let flow = numbers(line)?;
        flow.try_into()
            .map_err(|_| format!("not a flow: {line}").into())
    };
    let lines = text.lines().filter(|line| !line.trim().is_empty());
    let mut flows: Vec<_> = lines.map(flow).collect::<Result<_, _>>()?;
    // the ids of a host go up with time
    flows.sort_by_key(|[.., start]| *start);
    let mut started = Vec::new();
    for [from, to, size, start] in flows {
        let at = Time::ZERO + Duration::from_ns(start);
        if at > how.until {
            continue;
        }
        let flow = Flow::new(HostId(to as u32), started.len() as u32, size);
        network.start(at, HostId(from as u32), flow)?;
        started.push((from, to, size, at));
    }
    let (inputs, _) = network.build()?;
    let mut run = Parallel::new(inputs, how.threads);
    let mut trace = Vec::new();
    run.run(how.until, &mut trace)?;
    let (mut done, mut lost) = (0, 0);
    for (time, _, record) in trace {
        match record {
            Record::Transport(record) => {
                let (from, to, size, at) = started[ended(record) as usize];
                let ms = |ps: u64| ps as f64 / 1e9;
                let (fct, at) = (ms((time - at).as_ps()), ms(at.as_ps()));
                println!("FCT {from} {to} {size} {fct:.6} {at:.6}");
                done += 1;
            }
            Record::Loss(Loss {
                reason: LossReason::Trimmed,
                ..
            }) => {}
            Record::Loss(_) => lost += 1,
            _ => {}
        }
    }
    let (flows, events) = (started.len(), run.events());
    eprintln!("{done} of {flows} flows completed, {lost} packets lost, {events} events");
    Ok(())
}
