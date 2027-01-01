//! ConWeave moves a flow whose RTT is long to another path, and hosts see everything in order

mod common;

use common::Both;
use margay::kernel::{Duration, NodeId, Time};
use margay::model::presets::ns3_datacenter_4dd55d8 as preset;
use margay::model::program::conweave::{ConWeave, Config, Counters};
use margay::model::roce::FixedRate;
use margay::model::roce::{self, Roce};
use margay::model::{
    Classes, Device, Flow, Link, LossModel, MarkAt, Marking, Network, OpenLoop, Queue, Rate,
    Record, Speed, Transport, open_loop,
};
use std::fmt::Debug;
use std::num::NonZeroU64;

const LINK: Link = Link::new(Speed::gbps(100), Duration::from_us(1));
/// on a link, of a packet of 1,000 bytes
const SLOT: Duration = Duration::from_ns(80);
/// how much longer the way over spine 0 is than that over spine 1. it is not a whole number
/// of slots, so that no two packets come at once
const LATE: Duration = Duration::from_ns(4_040);
const SLOW: Link = Link::new(Speed::gbps(100), Duration::from_ns(5_040));

const CONFIG: Config = Config {
    classes: Classes::of(&[1]),
    paths: 2,
    reply: Duration::from_us(8),
    inactive: Duration::from_us(300),
    path_busy: Duration::from_us(16),
    resume_extra: Duration::from_us(16),
    resume_default: Duration::from_us(200),
    control_class: 0,
    control_size: 64,
};

/// when a flow starts, which host of the first leaf sends it to which of the second, and its
/// packets
type Start = (Duration, usize, usize, u64);

struct Fabric<T: Transport> {
    run: Both<Device<T, (), ConWeave>>,
    leaves: [NodeId; 2],
    trace: Vec<(Time, T::Record)>,
}

fn open_loop() -> OpenLoop {
    OpenLoop::new(open_loop::Config {
        mss: 900,
        header_size: 100,
        class: 1,
        spray: false,
    })
}

/// go-back-N at line rate, with ACKs in class 0
fn go_back_n() -> Roce<FixedRate> {
    let config = roce::Config {
        ack_class: 0,
        rto: Some(Duration::from_us(500)),
        ..preset::roce(48, 60, false)
    };
    Roce::new(config, FixedRate(Rate::of(LINK.speed)))
}

/// two leaves of four hosts, and two spines. `up`: the link from the first leaf to spine 0.
/// `marking`: of the first leaf's uplinks
fn fabric<T>(
    seed: u64,
    transport: fn() -> T,
    (up, marking): (Link, Option<Marking>),
    flows: &[Start],
) -> Fabric<T>
where
    T: Transport<Record: Clone + PartialEq + Debug>,
    T: Clone + Send,
{
    let mut network = Network::with_program(seed, ConWeave::new(CONFIG));
    let plain = [Queue::new(u64::MAX); 2];
    let marks = plain.map(|queue| Queue { marking, ..queue });
    let [first, last] = [(); 2].map(|()| network.switch(Duration::ZERO));
    for up in [up, LINK] {
        let spine = network.switch(Duration::ZERO);
        network.link(first, spine, [up, LINK], &marks).unwrap();
        network.link(last, spine, LINK, &plain).unwrap();
    }
    let [senders, receivers] = [first, last].map(|leaf| {
        let mut host = |()| {
            let queues = (&plain[..], &plain[..]);
            network.host(leaf, LINK, queues, transport(), ()).unwrap()
        };
        [(); 4].map(&mut host)
    });
    for (id, (start, from, to, packets)) in (0..).zip(flows) {
        let (dst, size) = (receivers[*to], packets * 900);
        let start = Time::ZERO + *start;
        let flow = Flow::new(dst, id, size);
        network.start(start, senders[*from], flow).unwrap();
    }
    let (inputs, nodes) = network.build().unwrap();
    Fabric {
        run: Both::with_checksum(inputs),
        leaves: [0, 1].map(|leaf| nodes.switches[leaf]),
        trace: Vec::new(),
    }
}

impl<T> Fabric<T>
where
    T: Transport<Record: Clone + PartialEq + Debug>,
    T: Clone + Send,
{
    fn run(&mut self, until: Time) {
        let mut trace = Vec::new();
        self.run.run(until, &mut trace).unwrap();
        let records = trace
            .into_iter()
            .filter_map(|(time, _, record)| match record {
                Record::Transport(record) => Some((time, record)),
                _ => None,
            });
        self.trace.extend(records);
    }

    /// packets that the first leaf has sent to each spine
    fn sent(&self) -> [u64; 2] {
        let mut ports = self.run.node(self.leaves[0]).ports();
        [(); 2].map(|()| ports.next().unwrap().counters().packets)
    }

    fn counters(&self) -> [Counters; 2] {
        self.leaves.map(|leaf| self.program(leaf).counters())
    }

    fn program(&self, leaf: NodeId) -> &ConWeave {
        self.run.node(leaf).switch().unwrap().program()
    }

    /// packets held at the second leaf now
    fn held(&self) -> usize {
        let held = self.program(self.leaves[1]).held();
        held.map(|(_, packets, _)| packets).sum()
    }
}

fn ns(ns: u64) -> Time {
    Time::ZERO + Duration::from_ns(ns)
}

/// the last bit of a flow of `packets` alone over spine 1: four links, and a slot for each
fn alone(packets: u64) -> Time {
    Time::ZERO + LINK.delay * 4 + SLOT * (packets + 3)
}

/// a flow of 1,000 packets that begins over spine 0, where a reply takes 8.21 us and is late
fn over_the_slow_path(up: Link) -> Fabric<OpenLoop> {
    let begins = |seed| {
        let mut fabric = fabric(
            seed,
            open_loop,
            (up, None),
            &[(Duration::ZERO, 0, 0, 1_000)],
        );
        fabric.run(ns(1_200));
        (fabric.sent()[0] > 0).then_some(fabric)
    };
    (1..20).find_map(begins).unwrap()
}

/// a reply comes after 4.17 us and is in time. every epoch goes on over the same path
#[test]
fn a_flow_stays_where_its_rtt_is_short() {
    let flows = [(Duration::ZERO, 0, 0, 1_000)];
    let mut fabric = fabric(1, open_loop, (LINK, None), &flows);
    fabric.run(Time::MAX);
    assert_eq!(fabric.trace[0].0, alone(1_000));
    let mut sent = fabric.sent();
    sent.sort_unstable();
    assert_eq!(sent, [0, 1_000]);
    assert_eq!(fabric.counters(), [Counters::default(); 2]);
}

/// the first packet more than 8 us after the first is the TAIL. the 50 of the next 4.04 us come
/// over spine 1 before it and are held
#[test]
fn packets_wait_for_the_tail() {
    let mut fabric = over_the_slow_path(SLOW);
    fabric.run(Time::MAX);
    let [first, last] = fabric.counters();
    assert_eq!(first.rerouted, 1);
    assert_eq!((last.held, last.cleared, last.timeouts), (50, 1, 0));
    assert_eq!(fabric.sent(), [102, 898]);
    // what was held leaves at line rate, and what comes after it waits behind it
    assert_eq!(fabric.trace[0].0, alone(1_000) + LATE);
}

/// the TAIL is packet 102, and gets lost. the packet before it came at 15.28 us and had left
/// one slot before it, so that the TAIL is due at 15.36 us, and held packets go on 16 us later.
/// the first of them came at 11.4 us
#[test]
fn packets_do_not_wait_for_a_lost_tail_forever() {
    let loss = LossModel::Every(NonZeroU64::new(102).unwrap());
    let mut fabric = over_the_slow_path(Link { loss, ..SLOW });
    fabric.run(ns(31_359));
    assert_eq!((fabric.held(), fabric.counters()[1].timeouts), (250, 0));
    fabric.run(ns(31_360));
    assert_eq!((fabric.held(), fabric.counters()[1].timeouts), (0, 1));
    fabric.run(Time::MAX);
    assert_eq!(fabric.counters()[1].held, 250);
}

/// a flow at line rate, and a packet that got in its way: from then on a queue of 1 packet, and
/// a mark on all that wait in it. a new flow takes that path only if both of its picks are
/// that path, 1 in 4 times, where it would take it half the time
#[test]
fn flows_keep_off_a_path_with_marks() {
    let mut flows = vec![(Duration::ZERO, 0, 0, 20_000)];
    flows.extend((0..100).map(|at| (Duration::from_us(20 + 10 * at), 1, 1, 1)));
    let marking = Marking {
        kmin: 0,
        kmax: 0,
        pmax: Marking::ALWAYS,
        at: MarkAt::Enqueue,
        last_hop: true,
    };
    let mut quiet = fabric(1, go_back_n, (LINK, None), &flows);
    let mut marked = fabric(1, go_back_n, (LINK, Some(marking)), &flows);
    let others = |fabric: &mut Fabric<_>| {
        fabric.run(ns(1_100_000));
        assert_eq!(fabric.counters()[0].rerouted, 0);
        fabric.sent().into_iter().min().unwrap()
    };
    let (quiet, marked) = (others(&mut quiet), others(&mut marked));
    assert!((38..=62).contains(&quiet), "{quiet}");
    assert!((63..=87).contains(&marked), "{marked}");
}

/// four senders share two paths of unequal length. flows move and packets overtake each other in
/// the fabric, and no host sends a NACK
#[test]
fn hosts_see_all_in_order() {
    let flow = |id: u64| {
        let (at, from) = (Duration::from_us(25 * id), id as usize % 4);
        (at, from, (from + 1) % 4, 200 + 37 * (id % 11))
    };
    let flows: Vec<_> = (0..200).map(flow).collect();
    let mut fabric = fabric(1, go_back_n, (SLOW, None), &flows);
    fabric.run(Time::MAX);
    let [first, last] = fabric.counters();
    assert!(first.rerouted > 100, "{first:?}");
    assert!(last.held > 1_000 && last.timeouts == 0, "{last:?}");
    let again = fabric.trace.iter().map(|(_, record)| match record {
        roce::Record::Completion { retransmits, .. } => *retransmits,
        other => panic!("{other:?}"),
    });
    assert_eq!((again.clone().count(), again.sum::<u32>()), (200, 0));
}
