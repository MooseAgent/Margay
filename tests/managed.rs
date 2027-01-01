//! a program with a traffic manager behind it: the program picks ports, and the traffic manager what
//! their queues may hold

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::presets::ieee_802_3dj_2026::ethernet;
use margay::model::presets::ns3_datacenter_4dd55d8 as ns3;
use margay::model::program::conweave::{self, ConWeave};
use margay::model::program::mmu::{self, Mmu, Sharing};
use margay::model::program::telemetry::{Telemetry, TelemetryHeader};
use margay::model::roce::hpcc::{self, Hpcc};
use margay::model::tcp::{self, Algorithm, Tcp};
use margay::model::{
    Admission, Alpha, Asic, Both as Transports, Classes, Descriptor, Events, Flow, Hop, HostId,
    Link, LossReason, Managed, Network, OpenLoop, PortCounters, Program, Queue, Queues, Random,
    Rate, Record, Roce, SwitchId, TrafficManager, Transport, open_loop,
};
use std::convert::Infallible;
use std::fmt::Debug;

/// 800 Gb/s, 2 m
const LINK: Link = ethernet(800, Duration::from_ns(10));
const LATENCY: Duration = Duration::from_ns(250);
const PAYLOAD: u64 = 936;
/// two hosts on each of these many leaves, joined by two spines
const LEAVES: u32 = 3;
const HOSTS: u32 = 2 * LEAVES;

type Header = <OpenLoop as Transport>::Header;

fn hosts(class: u8) -> OpenLoop {
    OpenLoop::new(open_loop::Config {
        mss: PAYLOAD as u32,
        header_size: 64,
        class,
        spray: false,
    })
}

/// flows between random hosts, more than their links carry
fn network<S: Program<Header>>(seed: u64, program: S) -> Network<OpenLoop, (), S> {
    let host = |random: &mut Random| hosts(random.below(2) as u8);
    network_of((seed, 40), program, host)
}

/// `packets`: what a flow has at most
fn network_of<T, S>(
    (seed, packets): (u64, u64),
    program: S,
    host: impl Fn(&mut Random) -> T,
) -> Network<T, (), S>
where
    T: Transport,
    S: Program<T::Header>,
{
    let mut random = Random::new(seed, 0, 0);
    let mut network = Network::with_program(seed, program);
    let queues = [Queue::new(1 << 40); 2];
    let spines = [(); 2].map(|()| network.switch(LATENCY));
    let mut all = Vec::new();
    for _ in 0..LEAVES {
        let leaf = network.switch(LATENCY);
        for spine in spines {
            network.link(leaf, spine, LINK, &queues).unwrap();
        }
        for _ in 0..2 {
            let host = host(&mut random);
            let host = network.host(leaf, LINK, (&queues, &queues), host, ());
            all.push(host.unwrap());
        }
    }
    let mut starts: Vec<u64> = (0..60).map(|_| random.below(4_000)).collect();
    starts.sort_unstable();
    for (id, start) in (0..).zip(starts) {
        let from = random.below(HOSTS.into()) as u32;
        let to = (from + 1 + random.below(u64::from(HOSTS) - 1) as u32) % HOSTS;
        let flow = Flow::new(HostId(to), id, 1 + random.below(packets * PAYLOAD));
        let start = Time::ZERO + Duration::from_ns(start);
        network.start(start, all[from as usize], flow).unwrap();
    }
    network
}

/// all that a packet meets: when flows end, what is lost, and what each port has counted
type Outcome = (Vec<(Time, String)>, Vec<Vec<PortCounters>>);

fn outcome<T, S>(network: Network<T, (), S>) -> Outcome
where
    T: Transport<Record: Clone + PartialEq + Debug + Send> + Clone + Send,
    S: Program<T::Header, Message = Infallible, Record = Infallible>,
{
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    let mut trace = Vec::new();
    run.run(Time::MAX, &mut trace).unwrap();
    let records = trace.into_iter().map(|(time, node, record)| {
        let record = match record {
            Record::Transport(done) => format!("{done:?}"),
            Record::Loss(loss) => format!("{loss:?}"),
            _ => unreachable!("no program or application writes"),
        };
        (time, format!("{node:?} {record}"))
    });
    let ports = nodes.switches.iter().map(|switch| {
        let ports = run.node(*switch).ports();
        ports.map(|port| port.counters()).collect()
    });
    (records.collect(), ports.collect())
}

/// the last of its next hops takes every packet
#[derive(Clone)]
struct Last;

impl<H> Program<H> for Last {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = ();

    const EVENTS: Events = Events::NONE.ingress();

    fn ingress<X: Asic<H, Self>>(&mut self, _: u32, packet: Descriptor, asic: &mut X) {
        match asic.next_hops(packet.dst()).last().copied() {
            Some(port) => asic.send(port, packet),
            None => asic.unroutable(packet),
        }
    }
}

/// a class may have so many bytes in all queues of the switch, and what came in at one port half of
/// that. by class and by port, what there is
#[derive(Clone)]
struct Shares {
    most: u64,
    class: [u64; 2],
    from: Vec<u64>,
    /// by port and class, in order: where each packet came from, and its bytes
    queued: Vec<std::collections::VecDeque<(u32, u32)>>,
}

impl Shares {
    fn new(most: u64) -> Shares {
        Shares {
            most,
            class: [0; 2],
            from: vec![0; 8],
            queued: vec![Default::default(); 16],
        }
    }

    fn admits(&self, from: u32, class: u8, bytes: u32) -> bool {
        let bytes = u64::from(bytes);
        self.class[usize::from(class)] + bytes <= self.most
            && self.from[from as usize] + bytes <= self.most / 2
    }

    fn stored(&mut self, (from, port): (u32, u32), class: u8, bytes: u32) {
        self.class[usize::from(class)] += u64::from(bytes);
        self.from[from as usize] += u64::from(bytes);
        self.queued[2 * port as usize + usize::from(class)].push_back((from, bytes));
    }

    fn left(&mut self, port: u32, class: u8) {
        let queue = &mut self.queued[2 * port as usize + usize::from(class)];
        let (from, bytes) = queue.pop_front().unwrap();
        self.class[usize::from(class)] -= u64::from(bytes);
        self.from[from as usize] -= u64::from(bytes);
    }
}

impl<H> TrafficManager<H> for Shares {
    type Timer = Infallible;
    type Registers = ();

    const EVENTS: Events = Events::NONE.ingress().dequeued();

    fn enqueue<Q: Queues<H, Self>>(
        &mut self,
        port: u32,
        packet: Descriptor<Q::Shim>,
        queues: &mut Q,
    ) -> Admission {
        let from = packet.ingress_port().unwrap();
        let (class, bytes) = (packet.class(), packet.bytes());
        let threshold = match self.admits(from, class, bytes) {
            true => u64::MAX,
            false => 0,
        };
        let admission = queues.enqueue(port, packet, threshold);
        if admission == Admission::Accepted {
            self.stored((from, port), class, bytes);
        }
        admission
    }

    fn dequeued<Q: Queues<H, Self>>(&mut self, port: u32, class: u8, _: &mut Q) {
        self.left(port, class);
    }
}

/// `Last` and `Shares` in one program
#[derive(Clone)]
struct AsOne(Shares);

impl<H> Program<H> for AsOne {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = ();

    const EVENTS: Events = Events::NONE.ingress().dequeued();

    fn ingress<X: Asic<H, Self>>(&mut self, from: u32, packet: Descriptor, asic: &mut X) {
        let Some(port) = asic.next_hops(packet.dst()).last().copied() else {
            return asic.unroutable(packet);
        };
        let (class, bytes) = (packet.class(), packet.bytes());
        let threshold = match self.0.admits(from, class, bytes) {
            true => u64::MAX,
            false => 0,
        };
        if asic.enqueue(port, packet, threshold) == Admission::Accepted {
            self.0.stored((from, port), class, bytes);
        }
    }

    fn dequeued<X: Asic<H, Self>>(&mut self, port: u32, class: u8, _: &mut X) {
        self.0.left(port, class);
    }
}

/// every packet meets the same whether a program does both or each does its part
#[test]
fn a_program_and_a_traffic_manager_do_what_one_program_would() {
    let (mut losses, mut done) = (0, 0);
    for seed in 0..40 {
        let shares = Shares::new(8_000);
        let apart = outcome(network(seed, Managed::new(Last, shares.clone())));
        let as_one = outcome(network(seed, AsOne(shares)));
        assert_eq!(apart, as_one, "seed {seed}");
        let lost = |record: &&(Time, String)| record.1.contains("QueueFull");
        losses += apart.0.iter().filter(lost).count();
        done += apart.0.len();
    }
    assert!(losses > 1_000 && done > losses + 500, "{losses} of {done}");
}

fn sonic() -> Mmu<Header> {
    Mmu::new(mmu::Config {
        size: 100_000,
        lossless: Classes::of(&[1]),
        lossy: Classes::of(&[0]),
        headroom: 5_000,
        alpha: Alpha::new(1, 1),
        is_unscheduled: |_| false,
        unscheduled_alpha: Alpha::new(1, 1),
        sharing: Sharing::Sonic {
            lossy: Alpha::new(1, 1),
        },
        xon_offset: 2_000,
        xon: 1_000,
    })
}

/// ConWeave has a shim, timers, and packets that it holds back. behind it the buffer of SONiC keeps
/// class 1 lossless, and all that it counts has left in the end
#[test]
fn conweave_runs_over_a_managed_buffer() {
    let us = Duration::from_us;
    let conweave = ConWeave::new(conweave::Config {
        classes: Classes::of(&[0, 1]),
        paths: 2,
        reply: us(1),
        inactive: us(30),
        path_busy: us(1),
        resume_extra: us(2),
        resume_default: us(20),
        control_class: 0,
        control_size: 64,
    });
    let mut pauses = 0;
    for seed in 0..20 {
        let (inputs, nodes) = network(seed, Managed::new(conweave.clone(), sonic()))
            .build()
            .unwrap();
        let mut run = Both::with_checksum(inputs);
        let mut trace = Vec::new();
        run.run(Time::MAX, &mut trace).unwrap();
        for (.., record) in trace {
            // class 0 is lossy
            let Record::Loss(loss) = record else {
                continue;
            };
            let is_drop = matches!(loss.reason, LossReason::QueueFull | LossReason::Program);
            assert!(is_drop, "{loss:?}");
        }
        for number in 0..2 + LEAVES {
            let switch = run.node(nodes.switches[number as usize]).switch().unwrap();
            let mmu = switch.program().manager();
            assert_eq!(
                (mmu.used(), mmu.lossy()),
                ((0, 0), 0),
                "{:?}",
                SwitchId(number)
            );
            pauses += mmu.pauses();
        }
    }
    assert!(pauses > 20, "{pauses}");
}

/// `Last` with telemetry in the same program
#[derive(Clone)]
struct Tells;

impl<H: TelemetryHeader> Program<H> for Tells {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = <Telemetry as Program<H>>::Registers;

    const EVENTS: Events = Events::NONE.ingress().egress();

    fn ingress<X: Asic<H, Self>>(&mut self, _: u32, packet: Descriptor, asic: &mut X) {
        match asic.next_hops(packet.dst()).last().copied() {
            Some(port) => asic.send(port, packet),
            None => asic.unroutable(packet),
        }
    }

    fn egress<P: Hop<H, ()>>(registers: &mut Self::Registers, hop: &mut P) {
        <Telemetry as Program<H>>::egress(registers, hop);
    }

    fn registers(&self, switch: SwitchId, port: u32) -> Self::Registers {
        Program::<H>::registers(&Telemetry, switch, port)
    }
}

/// HPCC beside TCP, whose headers have no room for telemetry. the switches pick a path of their own,
/// and tell each hop
#[test]
fn telemetry_stands_behind_any_program() {
    let transport = |_: &mut Random| {
        let line = Rate::of(LINK.speed);
        let hpcc = hpcc::Config {
            base_rtt: Duration::from_us(3),
            ..ns3::hpcc(line)
        };
        let tcp = tcp::Config {
            class: 0,
            ..tcp::Config::new(Duration::from_ms(1))
        };
        Transports::new(
            Roce::new(ns3::roce(48, 60, false), Hpcc::new(hpcc)),
            Tcp::new(tcp, Algorithm::RENO),
            |flow| flow.id % 3 > 0,
        )
    };
    for seed in 0..5 {
        let drawn = (seed, 400);
        let behind = Managed::new(Last, Telemetry);
        let behind = outcome(network_of(drawn, behind, transport));
        let as_one = outcome(network_of(drawn, Tells, transport));
        assert!(behind == as_one, "seed {seed}");
        // without it HPCC does not slow down
        let without = outcome(network_of(drawn, Last, transport));
        assert!(behind != without, "seed {seed}");
    }
}

/// pauses class 0 at the far end of port 0 for a time that begins so long after the first packet, in
/// ns, and ends so long after it
#[derive(Clone)]
struct Pauses(Option<[u64; 2]>);

impl<H> Program<H> for Pauses {
    type Shim = ();
    type Message = Infallible;
    /// or the end of the pause
    type Timer = bool;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = ();

    const EVENTS: Events = Events::NONE.ingress();

    fn ingress<X: Asic<H, Self>>(&mut self, _: u32, packet: Descriptor, asic: &mut X) {
        for (at, paused) in self.0.take().into_iter().flatten().zip([true, false]) {
            asic.timer(Duration::from_ns(at), paused);
        }
        asic.forward(packet);
    }

    fn timer<X: Asic<H, Self>>(&mut self, paused: bool, asic: &mut X) {
        match paused {
            true => asic.pause_upstream(0, 0),
            false => asic.resume_upstream(0, 0),
        }
    }
}

impl<H> TrafficManager<H> for Pauses {
    type Timer = bool;
    type Registers = ();

    const EVENTS: Events = Events::NONE.ingress();

    fn enqueue<Q: Queues<H, Self>>(
        &mut self,
        port: u32,
        packet: Descriptor<Q::Shim>,
        queues: &mut Q,
    ) -> Admission {
        for (at, paused) in self.0.take().into_iter().flatten().zip([true, false]) {
            queues.timer(Duration::from_ns(at), paused);
        }
        queues.enqueue(port, packet, u64::MAX)
    }

    fn timer<Q: Queues<H, Self>>(&mut self, paused: bool, queues: &mut Q) {
        match paused {
            true => queues.pause_upstream(0, 0),
            false => queues.resume_upstream(0, 0),
        }
    }
}

/// a class that both have paused goes on once neither does
#[test]
fn a_class_is_paused_while_the_program_or_the_traffic_manager_pauses_it() {
    for (first, second) in [
        ([1_000, 3_000], [2_000, 5_000]),
        ([1_000, 5_000], [2_000, 3_000]),
    ] {
        for (program, manager) in [(first, second), (second, first)] {
            let program = Managed::new(Pauses(Some(program)), Pauses(Some(manager)));
            let mut network = Network::with_program(1, program);
            let switch = network.switch(LATENCY);
            let queues = [Queue::new(1 << 40)];
            let [from, to] = [(); 2].map(|()| {
                let host = network.host(switch, LINK, (&queues, &queues), hosts(0), ());
                host.unwrap()
            });
            network
                .start(Time::ZERO, from, Flow::new(to, 0, 1 << 30))
                .unwrap();
            let (inputs, nodes) = network.build().unwrap();
            let mut run = Both::with_checksum(inputs);
            let mut sent = [1_000, 1_500, 3_000, 5_000, 5_500].map(|ns| {
                // the first packet comes after 270 ns: its own length, a cable and the switch
                let until = Time::ZERO + Duration::from_ns(ns + 270);
                run.run(until, &mut Vec::new()).unwrap();
                run.node(nodes.hosts[0]).port(0).counters().packets
            });
            sent[4] -= sent[3];
            sent[3] -= sent[1];
            assert!(sent[0] > 100 && sent[3] == 0 && sent[4] > 20, "{sent:?}");
        }
    }
}
