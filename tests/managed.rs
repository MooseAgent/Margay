//! a program with a traffic manager behind it: the program picks ports, and the traffic manager what
//! their queues may hold

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::presets::ieee_802_3dj_2026::ethernet;
use margay::model::program::conweave::{self, ConWeave};
use margay::model::program::mmu::{self, Mmu, Sharing};
use margay::model::{
    Admission, Alpha, Asic, Descriptor, Events, Flow, HostId, Link, Loss, Managed, Network,
    OpenLoop, PortCounters, Program, Queue, Queues, Random, Record, SwitchId, TrafficManager,
    Transport, open_loop,
};
use std::convert::Infallible;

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
        header: 64,
        class,
        spray: false,
    })
}

/// flows between random hosts, more than their links carry
fn network<S: Program<Header>>(seed: u64, program: S) -> Network<OpenLoop, (), S> {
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
            let host = hosts(random.below(2) as u8);
            let host = network.host(leaf, LINK, (&queues, &queues), host, ());
            all.push(host.unwrap());
        }
    }
    let mut starts: Vec<u64> = (0..60).map(|_| random.below(4_000)).collect();
    starts.sort_unstable();
    for (id, start) in (0..).zip(starts) {
        let from = random.below(HOSTS.into()) as u32;
        let to = (from + 1 + random.below(u64::from(HOSTS) - 1) as u32) % HOSTS;
        let flow = Flow::new(HostId(to), id, 1 + random.below(40 * PAYLOAD));
        let start = Time::ZERO + Duration::from_ns(start);
        network.start(start, all[from as usize], flow).unwrap();
    }
    network
}

/// all that a packet meets: when flows end, what is lost, and what each port has counted
type Outcome = (Vec<(Time, String)>, Vec<Vec<PortCounters>>);

fn outcome<S: Program<Header, Message = Infallible, Record = Infallible>>(
    network: Network<OpenLoop, (), S>,
) -> Outcome {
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

    const EVENTS: Events = Events::NONE.dequeued();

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
        let lost = |record: &&(Time, String)| record.1.contains("Dropped");
        losses += apart.0.iter().filter(lost).count();
        done += apart.0.len();
    }
    assert!(losses > 1_000 && done > losses + 500, "{losses} of {done}");
}

fn sonic() -> Mmu<Header> {
    Mmu::new(mmu::Config {
        size: 100_000,
        lossless: 1 << 1,
        lossy: 1,
        headroom: 5_000,
        alpha: Alpha(1, 1),
        is_unscheduled: |_| false,
        unscheduled_alpha: Alpha(1, 1),
        sharing: Sharing::Sonic { lossy: Alpha(1, 1) },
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
        classes: 0b11,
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
            assert!(
                !matches!(record, Record::Loss(ref loss) if !matches!(loss, Loss::Dropped { .. }))
            );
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
