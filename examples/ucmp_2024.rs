//! UCMP (Li et al., SIGCOMM 2024) between 108 ToRs that 6 rotor switches join, beside the schemes
//! that the paper compares with it, under web search flows (Figure 6):
//!   cargo run --release --features mimalloc --example ucmp_2024 -- [scheme=ucmp transport=ndp load=40 ms=10]
//! `scheme`: `ucmp`, `ksp` (a shortest path over the circuits of the slot), `opera` (shortest
//! paths, and rotor switches that turn one after another) or `vlb` (RotorLB). `transport`: `ndp`
//! or `dctcp`, for `ucmp` and `ksp`. prints the FCT in us by flow size, and the bandwidth
//! efficiency: the bytes of all flows over those that ToRs send to each other. flows arrive for
//! `ms`, and `drain=60` ms remain for the last. `sizes=known`: the size of a flow decides its
//! paths, and not what it has sent. `slot=50000` ns, `alpha=500` in thousandths, `window=45` of
//! NDP in packets, `threads=1`, `seed=1`.
//! `scheme=paths`: what the paths and their cost say without a run

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::presets::linux_6_18::RENO;
use margay::model::presets::pfabric_2013::WEB_SEARCH;
use margay::model::presets::ucmp_2024::{
    self as preset, DCTCP_QUEUES, FIBER, HOSTS_PER_TOR, NDP_QUEUES, RECONFIGURATION, ROTORS, SPEED,
    TCP_DCTCP, TORS,
};
use margay::model::program::scheduled::ScheduledRouting;
use margay::model::program::ucmp::{Config, Counters, Paths, Ucmp};
use margay::model::rotor_lb::{self, Direct, RotorLb};
use margay::model::tcp::{self, Tcp};
use margay::model::workload::{Arrival, poisson};
use margay::model::{
    Flow, HostId, Link, Loss, LossReason, Ndp, Network, OpenLoop, Program, Queue, Random, Rate,
    Record, RotorSchedule, SwitchId, Transport, ndp,
};
use options::Options;
use std::convert::Infallible;
use std::error::Error;
use std::sync::Arc;

type Fail = Box<dyn Error>;

/// of a host, with the least delay there can be
const LINK: Link = Link::new(SPEED, Duration::from_ps(1));
const HOST: [Queue; 2] = [Queue::new(u64::MAX); 2];

struct Setup {
    slot: Duration,
    /// one rotor switch turns after another
    staggered: bool,
    seed: u64,
    threads: usize,
    /// the end of the run
    until: Time,
    /// by `Flow::id`
    flows: Vec<Arrival>,
}

impl Setup {
    /// ToRs that the first `count` rotor switches join
    fn rotors<T, S>(
        &self,
        count: u32,
        network: &mut Network<T, (), S>,
        queues: &[Queue],
    ) -> Result<(), Fail>
    where
        T: Transport,
        S: Program<T::Header>,
    {
        let tors: Vec<SwitchId> = (0..TORS).map(|_| network.switch(Duration::ZERO)).collect();
        let mut random = Random::new(self.seed, u32::MAX, 0);
        let matchings = RotorSchedule::disjoint_matchings(TORS, &mut random);
        let own = (TORS / ROTORS) as usize;
        for (rotor, matchings) in (1..=count.into()).zip(matchings.chunks(own)) {
            let ocs = network.ocs(RECONFIGURATION);
            for tor in &tors {
                network.fiber(*tor, ocs, FIBER, queues, Duration::ZERO)?;
            }
            // Opera counts a slot from the turn of one rotor switch to that of the next
            let (first, slot) = match self.staggered {
                true => (self.slot * rotor, self.slot * u64::from(ROTORS)),
                false => (self.slot, self.slot),
            };
            let rotation = RotorSchedule {
                first: Time::ZERO + first,
                slot,
                matchings: matchings.to_vec(),
            };
            network.rotate(ocs, rotation)?;
        }
        Ok(())
    }

    fn hosts<T, S>(
        &self,
        network: &mut Network<T, (), S>,
        queues: &[Queue],
        transport: impl Fn(Random) -> T,
    ) -> Result<(), Fail>
    where
        T: Transport,
        S: Program<T::Header>,
    {
        for host in 0..TORS * HOSTS_PER_TOR {
            let random = Random::new(self.seed, host, 0);
            let tor = SwitchId(host / HOSTS_PER_TOR);
            network.host(tor, LINK, (queues, &HOST), transport(random), ())?;
        }
        Ok(())
    }
}

fn main() -> Result<(), Fail> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let names = "scheme transport load ms drain sizes slot alpha window threads seed";
    let options = Options::new(&words, names)?;
    let scheme = options.word("scheme").unwrap_or("ucmp");
    let transport = options.word("transport").unwrap_or("ndp");
    let known = match options.word("sizes").unwrap_or("aging") {
        "aging" => false,
        "known" => true,
        other => return Err(format!("sizes={other}: not aging or known").into()),
    };
    let (seed, ms) = (options.number("seed", 1)?, options.number("ms", 10)?);
    let offered = Rate(SPEED_IN_BITS / 100 * options.number("load", 40)?);
    let last = Time::ZERO + Duration::from_ms(ms);
    let mut flows = poisson(seed, TORS * HOSTS_PER_TOR, WEB_SEARCH, offered, last);
    flows.retain(|flow| flow.src / HOSTS_PER_TOR != flow.dst / HOSTS_PER_TOR);
    let setup = Setup {
        slot: Duration::from_ns(options.number("slot", preset::SLOT.as_ps() / 1_000)?),
        staggered: scheme == "opera",
        seed,
        threads: options.number("threads", 1)? as usize,
        until: last + Duration::from_ms(options.number("drain", 60)?),
        flows,
    };
    let sizes: Arc<Vec<u64>> = Arc::new(setup.flows.iter().map(|flow| flow.size).collect());
    let ndp = preset::ndp(options.number("window", 45)? as u32);
    let alpha = options.number("alpha", (preset::ALPHA * 1e3) as u64)? as f64 / 1e3;
    match (scheme, transport) {
        ("paths", _) => paths(&setup, alpha),
        ("ucmp" | "ksp", "ndp") => {
            let bytes = move |header: &ndp::Header| match *header {
                ndp::Header::Data { flow, .. } if known => sizes[flow as usize],
                ndp::Header::Data { seq, .. } => u64::from(seq) * u64::from(ndp.mss),
                _ => 0,
            };
            let host = |random| Ndp::new(ndp, random);
            let how = (scheme, alpha, ndp.header_size);
            circuits(&setup, how, &NDP_QUEUES, host, bytes, |done| {
                Some(done.flow)
            })
        }
        ("ucmp" | "ksp", "dctcp") => {
            let bytes = move |header: &tcp::Header| match *header {
                tcp::Header::Data { flow, .. } if known => sizes[flow as usize],
                tcp::Header::Data { seq, .. } => seq,
                _ => 0,
            };
            let ended = |record: tcp::Record| match record {
                tcp::Record::Completion { flow, .. } => Some(flow),
                _ => None,
            };
            let host = |_| Tcp::new(TCP_DCTCP, RENO);
            let how = (scheme, alpha, TCP_DCTCP.header_size);
            circuits(&setup, how, &DCTCP_QUEUES, host, bytes, ended)
        }
        ("opera", "ndp") => {
            let mut network = Network::with_program(seed, ScheduledRouting::default());
            network.min_packet(ndp.header_size);
            setup.rotors(ROTORS, &mut network, &NDP_QUEUES)?;
            setup.hosts(&mut network, &NDP_QUEUES, |random| Ndp::new(ndp, random))?;
            let schedule = network.routing_schedule(preset::OPERA_GUARD)?;
            network.program(ScheduledRouting(Arc::new(schedule)));
            let ended = |done: ndp::Completion| Some(done.flow);
            run(network, &setup, ndp.header_size, ended, |_| {
                Counters::default()
            })
        }
        ("vlb", "ndp") => {
            let mut network = Network::with_program(seed, Direct::default());
            setup.rotors(ROTORS, &mut network, &HOST)?;
            let circuits = Arc::new(network.circuit_schedule());
            setup.hosts(&mut network, &HOST, |random| {
                RotorLb::new(preset::ROTOR_LB, circuits.clone(), random)
            })?;
            network.program(Direct(circuits));
            let ended = |done: rotor_lb::Completion| Some(done.flow);
            let header = preset::ROTOR_LB.header_size;
            run(network, &setup, header, ended, |_| Counters::default())
        }
        _ => Err(format!("scheme={scheme} transport={transport}: not a pair of these").into()),
    }
}

const SPEED_IN_BITS: u64 = Rate::of(SPEED).0;

/// UCMP, or its program with one shortest path in each slot. `how`: which of them, `alpha`, and
/// the header bytes of a packet
fn circuits<T, F>(
    setup: &Setup,
    (scheme, alpha, header): (&str, f64, u32),
    queues: &[Queue],
    host: impl Fn(Random) -> T,
    bytes: F,
    ended: impl Fn(T::Record) -> Option<u32>,
) -> Result<(), Fail>
where
    T: Transport,
    F: Fn(&T::Header) -> u64 + Clone + Send,
{
    let mut config = Config {
        paths: Arc::new(Paths::default()),
        alpha,
        guard: preset::GUARD,
        bytes,
    };
    let mut network = Network::with_program(setup.seed, Ucmp::new(config.clone()));
    network.min_packet(header);
    setup.rotors(ROTORS, &mut network, queues)?;
    setup.hosts(&mut network, queues, host)?;
    let circuits = network.circuit_schedule();
    let paths = match scheme {
        "ksp" => Paths::shortest(&circuits, &mut Random::new(setup.seed, u32::MAX, 1)),
        _ => Paths::new(&circuits),
    };
    config.paths = Arc::new(paths.ok_or("rotor switches that turn apart")?);
    network.program(Ucmp::new(config));
    run(network, setup, header, ended, |program| program.counters())
}

/// `ended`: the flow whose end a record tells
fn run<T, S>(
    mut network: Network<T, (), S>,
    setup: &Setup,
    header: u32,
    ended: impl Fn(T::Record) -> Option<u32>,
    counters: impl Fn(&S) -> Counters,
) -> Result<(), Fail>
where
    T: Transport,
    S: Program<T::Header, Message = Infallible, Record = Infallible>,
{
    let flows = &setup.flows;
    for (id, flow) in (0..).zip(flows) {
        let to = Flow::new(HostId(flow.dst), id, flow.size);
        network.start(flow.start, HostId(flow.src), to)?;
    }
    let (inputs, nodes) = network.build()?;
    let mut run = Parallel::new(inputs, setup.threads);
    let (mut now, mut trace) = (Time::ZERO, Vec::new());
    let (mut fcts, mut dropped, mut trimmed) = (Vec::new(), 0, 0);
    while now < setup.until {
        now = now + Duration::from_ms(1);
        run.run(now, &mut trace)?;
        for (time, _, record) in trace.drain(..) {
            match record {
                Record::Transport(record) => {
                    if let Some(flow) = ended(record) {
                        let Arrival { start, size, .. } = flows[flow as usize];
                        fcts.push((size, (time - start).as_ps() as f64 / 1e6));
                    }
                }
                Record::Loss(Loss {
                    reason: LossReason::Trimmed,
                    ..
                }) => trimmed += 1,
                Record::Loss(_) => dropped += 1,
                _ => {}
            }
        }
    }
    let ends = [0, 100_000, 1_000_000, 15_000_000, u64::MAX];
    for range in ends.windows(2) {
        let within = |size: &u64| (range[0]..range[1]).contains(size);
        let of = fcts.iter().filter(|(size, _)| within(size));
        let mut own: Vec<f64> = of.map(|(_, fct)| *fct).collect();
        if own.is_empty() {
            continue;
        }
        own.sort_by(f64::total_cmp);
        println!(
            "from {} kB: {} of {} flows, FCT median {:.1} us, mean {:.1}, 99th percentile {:.1}",
            range[0] / 1_000,
            own.len(),
            flows.iter().filter(|flow| within(&flow.size)).count(),
            own[own.len() / 2],
            own.iter().sum::<f64>() / own.len() as f64,
            own[(own.len() * 99).div_ceil(100) - 1],
        );
    }
    let (mut between, mut all) = (0, Counters::default());
    for tor in &nodes.switches {
        let tor = run.node(*tor).switch().ok_or("a ToR")?;
        for port in tor.ports().iter().filter(|port| !port.faces_host()) {
            let sent = port.counters();
            between += sent.bytes - u64::from(header) * sent.packets;
        }
        let own = counters(tor.program());
        all.routed += own.routed;
        all.diverted += own.diverted;
        all.rerouted += own.rerouted;
    }
    let bytes: u64 = flows.iter().map(|flow| flow.size).sum();
    let share = |count: u64| count as f64 / all.routed.max(1) as f64 * 100.0;
    println!(
        "bandwidth efficiency {:.3}, {:.2}% of packets diverted, {:.2}% rerouted, {trimmed} trimmed, {dropped} dropped, {} events",
        bytes as f64 / between as f64,
        share(all.diverted),
        share(all.rerouted),
        run.events(),
    );
    Ok(())
}

/// what the paths are, over all pairs of ToRs and all slots, and how many hops the cost gives the
/// bytes of the flows if they are spread evenly over the slots
fn paths(setup: &Setup, alpha: f64) -> Result<(), Fail> {
    // in Opera one of the rotor switches is always about to turn
    for (name, rotors) in [("opera", ROTORS - 1), ("ksp", ROTORS), ("ucmp", ROTORS)] {
        let mut network: Network<OpenLoop> = Network::new(setup.seed);
        setup.rotors(rotors, &mut network, &HOST)?;
        let circuits = network.circuit_schedule();
        let mut random = Random::new(setup.seed, u32::MAX, 1);
        let paths = match name {
            "ucmp" => Paths::new(&circuits),
            _ => Paths::shortest(&circuits, &mut random),
        };
        let paths = paths.ok_or("no circuits")?;
        // hops, and slots to the last of them
        let group = |slot: u32, from: u32, to: u32| -> Vec<(usize, u32)> {
            let paths = paths.group(slot, SwitchId(from), SwitchId(to));
            paths
                .map(|path| (path.len(), path[path.len() - 1].wait))
                .collect()
        };
        let (mut sizes, mut hops) = (Vec::new(), 0);
        for slot in 0..paths.slots() {
            for (from, to) in (0..TORS * TORS).map(|pair| (pair / TORS, pair % TORS)) {
                if from != to {
                    let group = group(slot, from, to);
                    sizes.push(group.len());
                    hops += group.iter().map(|(hops, _)| hops).sum::<usize>();
                }
            }
        }
        let share = |more: usize| {
            let groups = sizes.iter().filter(|size| **size > more).count();
            groups as f64 / sizes.len() as f64 * 100.0
        };
        let count: usize = sizes.iter().sum();
        let (mut known, mut aging, mut bytes) = (0.0, 0.0, 0.0);
        for flow in &setup.flows {
            for slot in 0..paths.slots() {
                let group = group(slot, flow.src / HOSTS_PER_TOR, flow.dst / HOSTS_PER_TOR);
                let hops = |bytes: u64| {
                    let hop = alpha * SPEED.time(bytes).as_ps() as f64;
                    let cost = |(hops, wait): &(usize, u32)| {
                        f64::from(*wait) * setup.slot.as_ps() as f64 + *hops as f64 * hop
                    };
                    let best = group.iter().min_by(|a, b| cost(a).total_cmp(&cost(b)));
                    best.map_or(0, |(hops, _)| *hops) as f64
                };
                let size = flow.size as f64;
                known += hops(flow.size) * size;
                let parts = (0..32).map(|part| hops(flow.size * (2 * part + 1) / 64));
                aging += parts.sum::<f64>() / 32.0 * size;
                bytes += size;
            }
        }
        println!(
            "{name}: {:.2} paths of {:.2} hops in a group, {:.1}% have more than 1 and {:.1}% more than 5. a byte takes {:.2} hops, and {:.2} with aging",
            count as f64 / sizes.len() as f64,
            hops as f64 / count as f64,
            share(1),
            share(5),
            known / bytes,
            aging / bytes,
        );
    }
    Ok(())
}
