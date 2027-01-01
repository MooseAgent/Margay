//! switches that share the load over the paths between two leaves

mod common;

use common::Both;
use margay::kernel::{Duration, NodeId, Time};
use margay::model::program::conga::{self, Conga};
use margay::model::program::drill::Drill;
use margay::model::program::flowlet::{FlowletTable, LetFlow};
use margay::model::program::{Asic, Program};
use margay::model::{
    Descriptor, Device, Flow, LeafSpine, Link, Network, OpenLoop, Queue, Record, Speed, open_loop,
};
use std::convert::Infallible;

const LINK: Link = Link::new(Speed::gbps(100), Duration::from_us(1));
const PACKET: u32 = 1_000;
const OPEN_LOOP: open_loop::Config = open_loop::Config {
    mss: PACKET - 100,
    header_size: 100,
    class: 0,
    spray: false,
};
/// of a packet on a link
const SLOT: Duration = Duration::from_ns(80);

type Header = open_loop::Header;
type Node<S> = Device<OpenLoop, (), S>;

type Trace<R> = Vec<(Time, NodeId, Record<open_loop::Completion, Infallible, R>)>;

struct Fabric<S: Program<Header, Message = Infallible> + Send> {
    run: Both<Node<S>>,
    leaves: Vec<NodeId>,
    trace: Trace<S::Record>,
}

/// two spines, and two hosts on each of `leaves` leaves. a flow: when, from, to, packets
fn fabric<S>(program: S, leaves: u32, flows: &[(Duration, u32, u32, u64)]) -> Fabric<S>
where
    S: Program<Header, Message = Infallible, Timer = Infallible, Input = Infallible>,
    S::Record: Send + Clone + PartialEq + std::fmt::Debug,
{
    let mut network = Network::with_program(1, program);
    let queues = [Queue::new(u64::MAX)];
    let fabric = LeafSpine {
        leaves,
        spines: 2,
        hosts_per_leaf: 2,
        planes: 1,
        latency: Duration::ZERO,
        host_link: LINK,
        fabric_link: LINK,
        switch_queues: &queues,
        host_queues: &queues,
    };
    let host = |_| (OpenLoop::new(OPEN_LOOP), ());
    let made = fabric.build(&mut network, host).unwrap();
    for (id, (at, from, to, packets)) in (0..).zip(flows) {
        let flow = Flow::new(made.hosts[*to as usize], id, packets * 900);
        let from = made.hosts[*from as usize];
        network.start(Time::ZERO + *at, from, flow).unwrap();
    }
    let (inputs, nodes) = network.build().unwrap();
    // spines come first
    let leaves = nodes.switches[2..].iter().copied();
    Fabric {
        leaves: leaves.collect(),
        run: Both::with_checksum(inputs),
        trace: Vec::new(),
    }
}

impl<S> Fabric<S>
where
    S: Program<Header, Message = Infallible, Timer = Infallible, Input = Infallible>,
    S::Record: Send + Clone + PartialEq + std::fmt::Debug,
{
    /// packets that `leaf` has sent to each spine by `until`
    fn sent(&mut self, leaf: usize, until: Duration) -> [u64; 2] {
        self.run.run(Time::ZERO + until, &mut self.trace).unwrap();
        let ports = self.run.node(self.leaves[leaf]).ports();
        let mut sent = ports.map(|port| port.counters().packets);
        [(); 2].map(|_| sent.next().unwrap())
    }

    /// when each flow had arrived, by its number
    fn arrived(&self) -> Vec<Time> {
        let done = self
            .trace
            .iter()
            .filter_map(|(time, _, record)| match record {
                Record::Transport(done) => Some((done.flow, *time)),
                _ => None,
            });
        let mut done: Vec<_> = done.collect();
        done.sort();
        done.into_iter().map(|(_, time)| time).collect()
    }
}

/// a host of leaf 2 fills one path to leaf 1. short flows from leaf 0 find that path half
/// the time, until leaf 1 has told leaf 0 of it on a packet that goes back. its own links
/// are idle all the while
#[test]
fn a_leaf_hears_of_a_load_it_cannot_see() {
    let us = Duration::from_us;
    let mut flows = vec![(us(0), 4, 2, 20_000)];
    for round in 0..200 {
        // there and back
        flows.push((us(40 + 5 * round), 0, 3, 1));
        flows.push((us(41 + 5 * round), 3, 0, 1));
    }
    let config = conga::Config {
        period: us(20),
        share: 200_000,
        bits: 3,
        aging_time: Duration::from_ms(10),
    };
    let flowlets = FlowletTable::new(us(500), 4_096);
    let mut conga = fabric(Conga::new(config, flowlets.clone()), 3, &flows);
    let first = conga.sent(0, us(240));
    let last = conga.sent(0, us(1_100));
    let full = usize::from(conga.sent(2, us(1_100))[1] > 0);
    assert_eq!(last[full], first[full], "{first:?} {last:?}");
    assert_eq!(first[0] + first[1], 40);
    assert_eq!(last[0] + last[1], 200);
    // a random pick goes on finding it
    let mut letflow = fabric(LetFlow(flowlets), 3, &flows);
    let sent = letflow.sent(0, us(1_100));
    assert!(sent.iter().all(|sent| (70..130).contains(sent)), "{sent:?}");
}

/// two hosts of a leaf send at full speed. DRILL looks at both queues for every packet, so
/// neither path ever has more than its share, and both flows end as if alone, but for one
/// packet
#[test]
fn packets_take_the_shorter_queue() {
    let packets = 10_000;
    let flows = [
        (Duration::ZERO, 0, 2, packets),
        (Duration::ZERO, 1, 3, packets),
    ];
    let mut drill = fabric(Drill::new(2, 1), 2, &flows);
    let sent = drill.sent(0, Duration::from_ms(10));
    assert!(sent[0].abs_diff(sent[1]) <= 2, "{sent:?}");
    let alone = Time::ZERO + SLOT * (packets + 3) + LINK.delay * 4;
    for arrived in drill.arrived() {
        assert!(arrived >= alone && arrived <= alone + SLOT, "{arrived:?}");
    }
}

/// takes the paths in turn, one for each flowlet
#[derive(Clone)]
struct Turns(FlowletTable);

impl<H> Program<H> for Turns {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = ();

    fn ingress<X: Asic<H, Self>>(&mut self, _: u32, packet: Descriptor, asic: &mut X) {
        if asic.next_hops(packet.dst()).len() < 2 {
            return asic.forward(packet);
        }
        let port = self.0.port(&packet, asic, |asic, before| {
            let mut hops = asic.next_hops(packet.dst()).iter().copied();
            hops.find(|port| Some(*port) != before).unwrap()
        });
        asic.send(port, packet);
    }
}

/// one entry, so packets of all flows are as those of one. a pause as long as the gap does
/// not end a flowlet, and a longer one does
#[test]
fn a_flow_moves_only_after_a_pause() {
    let us = Duration::from_us;
    let flows = [0, 60, 160, 260, 361, 400].map(|at| (us(at), 0, 2, 1));
    let mut turns = fabric(Turns(FlowletTable::new(us(100), 1)), 2, &flows);
    assert_eq!(turns.sent(0, us(300)), [4, 0]);
    assert_eq!(turns.sent(0, us(500)), [4, 2]);
}

/// from switch 0, switch 4 is two links away over 1 or 2, and switch 5 over 2 or 3. flows to
/// both share one entry of the table, and a port that leads to one of them alone is never
/// taken for the other. 1 and 3 would send such a packet back, and around it would go
#[test]
fn a_flow_that_shares_an_entry_still_goes_where_it_should() {
    let flowlets = FlowletTable::new(Duration::from_us(100), 1);
    let mut network = Network::with_program(1, LetFlow(flowlets));
    let queues = [Queue::new(u64::MAX)];
    let switches = [(); 6].map(|()| network.switch(Duration::ZERO));
    for (a, b) in [(0, 1), (0, 2), (0, 3), (1, 4), (2, 4), (2, 5), (3, 5)] {
        network
            .link(switches[a], switches[b], LINK, &queues)
            .unwrap();
    }
    let hosts = [0, 4, 5].map(|at| {
        let open = OpenLoop::new(OPEN_LOOP);
        network
            .host(switches[at], LINK, (&queues, &queues), open, ())
            .unwrap()
    });
    for id in 0..100 {
        let flow = Flow::new(hosts[1 + id as usize % 2], id, 900);
        // a pause after every tenth, so there are at least ten picks
        let at = Duration::from_us(u64::from(id) + 200 * u64::from(id / 10));
        network.start(Time::ZERO + at, hosts[0], flow).unwrap();
    }
    let mut run = Both::with_checksum(network.build().unwrap().0);
    let mut trace = Vec::new();
    run.run(Time::ZERO + Duration::from_ms(3), &mut trace)
        .unwrap();
    let took: Vec<_> = (trace.iter())
        .filter_map(|(_, _, record)| match record {
            Record::Transport(done) => Some(done.fct),
            _ => None,
        })
        .collect();
    assert_eq!(took, vec![(SLOT + LINK.delay) * 4; 100]);
}

/// no program is any different where there is one path, and none breaks a flow up
#[test]
fn a_flow_alone_is_not_held_up() {
    let flows = [(Duration::ZERO, 0, 2, 1_000)];
    let alone = Time::ZERO + SLOT * 1_003 + LINK.delay * 4;
    let flowlets = FlowletTable::new(Duration::from_us(1), 16);
    let ran = |sent: [u64; 2], arrived: Vec<Time>| {
        assert_eq!((sent[0] + sent[1], arrived), (1_000, vec![alone]));
        sent[0].max(sent[1])
    };
    let mut letflow = fabric(LetFlow(flowlets.clone()), 2, &flows);
    let sent = letflow.sent(0, Duration::from_ms(1));
    assert_eq!(ran(sent, letflow.arrived()), 1_000);
    let config = conga::Config {
        period: Duration::from_us(20),
        share: 200_000,
        bits: 3,
        aging_time: Duration::from_ms(10),
    };
    let mut conga = fabric(Conga::new(config, flowlets), 2, &flows);
    let sent = conga.sent(0, Duration::from_ms(1));
    assert_eq!(ran(sent, conga.arrived()), 1_000);
    let mut drill = fabric(Drill::new(1, 1), 2, &flows);
    let sent = drill.sent(0, Duration::from_ms(1));
    ran(sent, drill.arrived());
}
