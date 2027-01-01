//! load balancing in a leaf-spine fabric under DCTCP: ECMP, LetFlow (Vanini et al.,
//! NSDI 2017), CONGA (Alizadeh et al., SIGCOMM 2014), DRILL (Ghorbani et al., SIGCOMM 2017)
//! and FlowBender (Kabbani et al., CoNEXT 2014), as ns3-load-balance has them, and Hermes (Zhang
//! et al., SIGCOMM 2017), as its paper does:
//!   cargo run --release --features mimalloc --example conga_2014 -- [FLOWS] [load=50] [ms=100] [workload=web-search] [slow=0] [lb=conga] [acks=first] [fault=drops] [leaves=4] [spines=4] [hosts=8] [gap=500] [rto=5] [until=400] [seed=1] [threads=1]
//! FLOWS has a line `FLOW from to bytes start` per flow, the start in nanoseconds, and
//! `SLOW leaf spine` per link that has a fifth of the speed. each flow is printed again with its
//! flow completion time (FCT) in nanoseconds, from its first byte at the sender to its last at the
//! receiver, or 0. without FLOWS the flows are those of a `workload`, web-search or data-mining,
//! between hosts of different leaves. they arrive for `ms` milliseconds as a Poisson process, at
//! `load` percent of what the links between leaves and spines take, and only a summary is printed.
//! then `slow` percent of those links, drawn at random, have a fifth of the speed.
//! `lb` is ecmp, letflow, conga, drill, flowbender or hermes, and `gap` the pause between flowlets
//! in microseconds. with `acks=first` ACKs have priority over data, as they have under Hermes unless
//! `acks=shared`: then they share its queues.
//! `fault` is one of the first spine that no device notices, as in the paper on Hermes: with drops
//! it loses 2% of all packets, with hole all those from hosts of the first leaf, with half those of
//! half of the pairs of a host there and any other, and with pairs those of half of the pairs of a
//! host there and one of the last leaf. `rto` is the first RTO and the least, in milliseconds. a
//! run ends after `until` milliseconds

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::paths::PathSelection;
use margay::model::paths::hermes::Hermes;
use margay::model::presets::flowbender_2014::FLOWBENDER;
use margay::model::presets::hermes_2017::hermes;
use margay::model::presets::hpcc_2019::WEB_SEARCH;
use margay::model::presets::ns3_load_balance_41a1350::{self as preset, DELAY, SPEED};
use margay::model::presets::pfabric_2013::DATA_MINING;
use margay::model::program::Program;
use margay::model::program::conga::Conga;
use margay::model::program::drill::Drill;
use margay::model::program::flowlet::{FlowletTable, LetFlow};
use margay::model::tcp::{Config, Handshake, Header, Tcp};
use margay::model::workload::{Arrival, poisson};
use margay::model::{
    Application, Flow, Host, Link, LossModel, Match, Multipath, Network, PacketLoss, Random, Rate,
    ReceivedFlow, Record, Speed, SwitchId,
};
use options::Options;
use std::collections::BTreeSet;
use std::convert::Infallible;
use std::error::Error;
use std::ops::RangeInclusive;

type Fail = Box<dyn Error>;

/// 8 links of 10 us, and a segment and its ACK on 4 of them each
const BASE_RTT: Duration = Duration::from_us(85);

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

struct Scenario {
    leaves: u32,
    spines: u32,
    /// of a leaf
    hosts: u32,
    until: Time,
    seed: u64,
    threads: usize,
    slow: BTreeSet<(u32, u32)>,
    /// from, to, bytes and start
    flows: Vec<[u64; 4]>,
    /// each of them, with its FCT
    prints_flows: bool,
    fault: Option<Fault>,
}

/// of the first spine
#[derive(Clone, Copy)]
enum Fault {
    Drops,
    Hole,
    Half,
    Pairs,
}

fn link(speed: Speed) -> Link {
    Link::new(speed, DELAY)
}

impl Scenario {
    /// `paths`: of a host, by its number. with them goes what the switches do with entropy values
    fn run<S, P>(
        &self,
        tcp: Config,
        program: S,
        (multipath, paths): (Multipath, impl Fn(u32) -> P),
    ) -> Result<(), Fail>
    where
        P: PathSelection,
        S: Program<
                Header<P::Message>,
                Message = Infallible,
                Timer = Infallible,
                Input = Infallible,
            >,
    {
        let mut network = Network::with_program(self.seed, program);
        network.multipath(multipath);
        // a queue for each class up to that of data
        let queues = vec![preset::QUEUES[0]; usize::from(tcp.class) + 1];
        let mut switches = |count| -> Vec<SwitchId> {
            (0..count).map(|_| network.switch(Duration::ZERO)).collect()
        };
        let (leaves, spines) = (switches(self.leaves), switches(self.spines));
        let mut hosts = Vec::new();
        for (leaf, at) in (0..).zip(&leaves) {
            for (spine, above) in (0..).zip(&spines) {
                let slow = self.slow.contains(&(leaf, spine));
                let speed = if slow { preset::SLOW_SPEED } else { SPEED };
                network.link(*at, *above, link(speed), &queues)?;
            }
            for _ in 0..self.hosts {
                let paths = paths(hosts.len() as u32);
                let tcp = Tcp::with_paths(tcp, preset::RENO, paths);
                let queues = (&queues[..], &queues[..]);
                hosts.push(network.host(*at, link(SPEED), queues, tcp, Receive)?);
            }
        }
        if let Some(fault) = self.fault {
            let from_first = Match {
                src: Some(leaves[0]),
                ..Match::ALL
            };
            let half = Match {
                pairs: u32::MAX / 2,
                ..from_first
            };
            let packets = match fault {
                Fault::Drops => Match::ALL,
                Fault::Hole => from_first,
                Fault::Half => half,
                Fault::Pairs => Match {
                    dst: leaves.last().copied(),
                    ..half
                },
            };
            let model = match fault {
                Fault::Drops => LossModel::random(0.02),
                _ => LossModel::ALL,
            };
            let loss = PacketLoss { packets, model };
            network.switch_loss(Time::ZERO, spines[0], Time::MAX, loss)?;
        }
        for (id, [from, to, size, start]) in (0..).zip(&self.flows) {
            let (dst, size) = (hosts[*to as usize], *size);
            let start = Time::ZERO + Duration::from_ns(*start);
            network.start(start, hosts[*from as usize], Flow::new(dst, id, size))?;
        }
        let (inputs, _) = network.build()?;
        let mut run = Parallel::new(inputs, self.threads);
        let mut trace = Vec::new();
        run.run(self.until, &mut trace)?;
        let mut fct = vec![0; self.flows.len()];
        let mut losses = 0;
        for (time, _, record) in trace {
            match record {
                Record::App(id) => {
                    let start = Duration::from_ns(self.flows[id as usize][3]);
                    fct[id as usize] = (time - (Time::ZERO + start)).as_ps() / 1_000;
                }
                Record::Loss(_) => losses += 1,
                _ => {}
            }
        }
        let ended = fct.iter().filter(|fct| **fct > 0).count();
        let (flows, events) = (self.flows.len(), run.events());
        let summary = format!("{ended} of {flows} flows completed, {losses} packets dropped");
        if !self.prints_flows {
            let mean = |sizes: RangeInclusive<u64>, fct: &[u64]| {
                let those = self.flows.iter().zip(fct);
                let those =
                    those.filter(|([_, _, size, _], fct)| sizes.contains(size) && **fct > 0);
                let (sum, count) =
                    those.fold((0, 0), |(sum, count), (_, fct)| (sum + fct, count + 1));
                sum as f64 / f64::from(count) / 1e6
            };
            let end = (self.until - Time::ZERO).as_ps() / 1_000;
            let all = self.flows.iter().zip(&fct);
            let all: Vec<u64> = all
                .map(|([.., start], fct)| if *fct > 0 { *fct } else { end - start })
                .collect();
            println!(
                "mean FCT {:.2} ms, up to 100 kB {:.3} ms, above 10 MB {:.1} ms. {summary}. if the others count until the end, mean FCT {:.2} ms",
                mean(0..=u64::MAX, &fct),
                mean(0..=100_000, &fct),
                mean(10_000_001..=u64::MAX, &fct),
                mean(0..=u64::MAX, &all)
            );
            return Ok(());
        }
        for ([from, to, size, start], fct) in self.flows.iter().zip(&fct) {
            println!("FLOW {from} {to} {size} {start} {fct}");
        }
        eprintln!("{summary}, {events} events");
        Ok(())
    }
}

/// the links with a fifth of the speed, by leaf and spine, and the flows
type Input = (BTreeSet<(u32, u32)>, Vec<[u64; 4]>);

fn read(file: &str) -> Result<Input, Fail> {
    let (mut slow, mut flows) = (BTreeSet::new(), Vec::new());
    for line in std::fs::read_to_string(file)?.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words[..] {
            ["SLOW", leaf, spine] => {
                slow.insert((leaf.parse()?, spine.parse()?));
            }
            ["FLOW", from, to, size, start, ..] => {
                flows.push([from.parse()?, to.parse()?, size.parse()?, start.parse()?]);
            }
            _ => return Err(format!("{line}: neither a flow nor a slow link").into()),
        }
    }
    // the ids of a host go up with time
    flows.sort_by_key(|[.., start]| *start);
    Ok((slow, flows))
}

fn main() -> Result<(), Fail> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let (file, rest) = match &words[..] {
        [file, rest @ ..] if !file.contains('=') => (Some(file), rest),
        rest => (None, rest),
    };
    let options = Options::new(
        rest,
        "load ms workload slow lb acks fault leaves spines hosts gap rto until seed threads",
    )?;
    let (leaves, spines, hosts) = (
        options.number("leaves", 4)? as u32,
        options.number("spines", 4)? as u32,
        options.number("hosts", 8)? as u32,
    );
    let seed = options.number("seed", 1)?;
    let (slow, flows) = match file {
        Some(file) => read(file)?,
        None => {
            let sizes = match options.word("workload") {
                None | Some("web-search") => WEB_SEARCH,
                Some("data-mining") => DATA_MINING,
                Some(other) => return Err(format!("no workload={other}").into()),
            };
            // of a host, and what goes to its own leaf is left out again
            let fabric = Rate::of(SPEED).0 / 100 * options.number("load", 50)? * u64::from(spines);
            let (all, others) = (leaves * hosts - 1, (leaves - 1) * hosts);
            let offered = Rate(fabric / u64::from(hosts) * u64::from(all) / u64::from(others));
            let until = Time::ZERO + Duration::from_ms(options.number("ms", 100)?);
            let mut flows = poisson(seed, leaves * hosts, sizes, offered, until);
            flows.retain(|flow| flow.src / hosts != flow.dst / hosts);
            let flow = |flow: &Arrival| {
                let (src, dst) = (flow.src.into(), flow.dst.into());
                [src, dst, flow.size, flow.start.as_ps() / 1_000]
            };
            let links = (0..leaves).flat_map(|leaf| (0..spines).map(move |spine| (leaf, spine)));
            let mut links: Vec<_> = links.collect();
            let mut random = Random::new(seed, u32::MAX, 0);
            links.sort_by_cached_key(|_| random.below(u64::MAX));
            links.truncate(links.len() * options.number("slow", 0)? as usize / 100);
            (
                links.into_iter().collect(),
                flows.iter().map(flow).collect(),
            )
        }
    };
    let scenario = Scenario {
        leaves,
        spines,
        hosts,
        until: Time::ZERO + Duration::from_ms(options.number("until", 400)?),
        seed,
        threads: options.number("threads", 1)? as usize,
        slow,
        flows,
        prints_flows: file.is_some(),
        fault: match options.word("fault") {
            None => None,
            Some("drops") => Some(Fault::Drops),
            Some("hole") => Some(Fault::Hole),
            Some("half") => Some(Fault::Half),
            Some("pairs") => Some(Fault::Pairs),
            Some(other) => return Err(format!("no fault={other}").into()),
        },
    };
    let flowlets = FlowletTable::new(
        Duration::from_us(options.number("gap", 500)?),
        preset::FLOWLETS,
    );
    let acks_first = match options.word("acks") {
        // it takes the queues on the way there from the RTT
        None => options.word("lb") == Some("hermes"),
        Some("first") => true,
        Some("shared") => false,
        Some(other) => return Err(format!("no acks={other}").into()),
    };
    let rto = Duration::from_ms(options.number("rto", 5)?);
    let handshake = preset::TCP.handshake.map(|handshake| Handshake {
        timeout: rto,
        ..handshake
    });
    let tcp = Config {
        class: acks_first.into(),
        min_rto: rto,
        handshake,
        ..preset::TCP
    };
    let stays = (Multipath::Ecmp, |_| ());
    match options.word("lb") {
        Some("ecmp") => scenario.run(tcp, (), stays),
        Some("letflow") => scenario.run(tcp, LetFlow(flowlets), stays),
        None | Some("conga") => scenario.run(tcp, Conga::new(preset::CONGA, flowlets), stays),
        Some("drill") => scenario.run(tcp, Drill::new(2, 1), stays),
        Some("flowbender") => scenario.run(tcp, (), (Multipath::Ecmp, |_| Some(FLOWBENDER))),
        Some("hermes") => {
            let random = |host| Random::new(scenario.seed, host, 0);
            let paths = |host| Hermes::new(hermes(BASE_RTT, SPEED), random(host));
            scenario.run(tcp, (), (Multipath::SourceRouting, paths))
        }
        Some(other) => Err(format!("no lb={other}").into()),
    }
}
