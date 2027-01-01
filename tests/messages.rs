//! messages between any two devices, and commands to circuit switches. all are packets, and take
//! the time of one

mod common;

use common::Both;
use margay::kernel::{Duration, NodeId, Time};
use margay::model::presets::ieee_802_3dj_2026::ethernet;
use margay::model::{
    Application, Asic, Connections, Destination, Device, DeviceId, Host, HostId, Link, Loss,
    LossReason, MessageHandler, Network, OcsId, OpenLoop, Program, Queue, Record, Source, SwitchId,
    WhileDown, open_loop,
};
use std::convert::Infallible;
use std::sync::Arc;

/// 800 Gb/s, 2 m
const LINK: Link = ethernet(800, Duration::from_ns(10));
const LATENCY: Duration = Duration::from_ns(250);
const OPEN_LOOP: open_loop::Config = open_loop::Config {
    mss: 936,
    header_size: 64,
    class: 0,
    spray: true,
};
const QUEUES: &[Queue] = &[Queue::new(1 << 20)];
const RECONFIGURATION: Duration = Duration::from_us(20);

/// serialization delay of `bytes`, and a cable
fn link(bytes: u64) -> Duration {
    Duration::from_ps(10 * (8 + bytes)) + LINK.delay
}

/// a link and the switch at its end
fn hop(bytes: u64) -> Duration {
    link(bytes) + LATENCY
}

fn at(ns: u64) -> Time {
    Time::ZERO + Duration::from_ns(ns)
}

/// numbered, to tell one from another
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct Note(u32);

/// what an application or a program is asked to do
#[derive(Clone, Hash)]
enum Order {
    /// so many bytes
    Tell(Destination, u32, u32),
    Connect(OcsId, Connections),
}

/// what it has heard: at which port, from whom, what
type Heard = (u32, DeviceId, Note);

/// does as it is asked, and writes down what it hears
#[derive(Clone)]
struct Desk;

impl Application<Note> for Desk {
    type Timer = Infallible;
    type Input = Order;
    type Record = Heard;

    fn input<H: Host<Desk, Note>>(&mut self, order: Order, host: &mut H) {
        match order {
            Order::Tell(to, bytes, note) => host.send_message(to, 0, bytes, Note(note)),
            Order::Connect(ocs, connections) => host.connect(ocs, connections),
        }
    }

    fn timer<H: Host<Desk, Note>>(&mut self, timer: Infallible, _: &mut H) {
        match timer {}
    }

    fn message<H: Host<Desk, Note>>(&mut self, from: Source, note: Note, host: &mut H) {
        host.record(|| (from.port, from.device, note.clone()));
    }
}

impl MessageHandler<Note> for OpenLoop {}

#[derive(Clone)]
struct Agent;

impl<H> Program<H> for Agent {
    type Shim = ();
    type Message = Note;
    type Timer = Infallible;
    type Input = Order;
    type Record = Heard;
    type Registers = ();

    fn input<X: Asic<H, Agent>>(&mut self, order: Order, asic: &mut X) {
        match order {
            Order::Tell(to, bytes, note) => asic.send_message(to, 0, bytes, Note(note)),
            Order::Connect(ocs, connections) => asic.connect(ocs, connections),
        }
    }

    fn message<X: Asic<H, Agent>>(&mut self, from: Source, note: Note, asic: &mut X) {
        asic.record(|| (from.port, from.device, note.clone()));
    }
}

type Net = Network<OpenLoop, Desk, Agent>;
type Run = Both<Device<OpenLoop, Desk, Agent>>;
type Trace = Vec<(Time, NodeId, Heard)>;

const SWITCHES: [SwitchId; 3] = [SwitchId(0), SwitchId(1), SwitchId(2)];

/// host 0, switches 0 to 2 in a row, host 1. each switch has the port to its left first
fn row() -> Net {
    let mut network = Network::with_program(1, Agent);
    let desk = || (OpenLoop::new(OPEN_LOOP), Desk);
    let host = |network: &mut Net, switch| {
        let (transport, app) = desk();
        (network.host(switch, LINK, (QUEUES, QUEUES), transport, app)).unwrap()
    };
    for switch in SWITCHES {
        assert_eq!(network.switch(LATENCY), switch);
    }
    assert_eq!(host(&mut network, SWITCHES[0]), HostId(0));
    for pair in SWITCHES.windows(2) {
        network.link(pair[0], pair[1], LINK, QUEUES).unwrap();
    }
    assert_eq!(host(&mut network, SWITCHES[2]), HostId(1));
    network
}

fn run(network: Net) -> (Trace, Vec<(Time, NodeId, Loss)>) {
    let (inputs, _) = network.build().unwrap();
    let (mut run, mut records): (Run, _) = (Both::with_checksum(inputs), Vec::new());
    run.run(Time::MAX, &mut records).unwrap();
    let (mut trace, mut lost) = (Vec::new(), Vec::new());
    for (time, node, record) in records {
        match record {
            Record::App(heard) | Record::Program(heard) => trace.push((time, node, heard)),
            Record::Loss(loss) => lost.push((time, node, loss)),
            _ => unreachable!("nothing else happens"),
        }
    }
    (trace, lost)
}

/// 100 bytes to the switch at the far end, to each switch, and to the other host
#[test]
fn a_host_reaches_every_device() {
    let mut network = row();
    let to: [(Destination, u64, NodeId, u32); 5] = [
        (0.into(), 1, NodeId(0), 0),
        (SWITCHES[0].into(), 1, NodeId(0), 0),
        (SWITCHES[1].into(), 2, NodeId(1), 0),
        (SWITCHES[2].into(), 3, NodeId(2), 0),
        (HostId(1).into(), 4, NodeId(4), 0),
    ];
    for (note, (to, ..)) in (0..).zip(to) {
        let order = Order::Tell(to, 100, note);
        network
            .start(at(10_000 * u64::from(note)), HostId(0), order)
            .unwrap();
    }
    let (trace, lost) = run(network);
    let heard = (0..).zip(to).map(|(note, (_, hops, node, port))| {
        // a host has no latency
        let host = if node == NodeId(4) {
            LATENCY
        } else {
            Duration::ZERO
        };
        let time = at(10_000 * u64::from(note)) + (hop(100).times(hops) - host);
        (time, node, (port, HostId(0).into(), Note(note)))
    });
    assert_eq!(trace, heard.collect::<Vec<_>>());
    assert!(lost.is_empty());
}

#[test]
fn a_program_reaches_every_device() {
    let mut network = row();
    // from the switch in the middle: its left, its right, a switch and a host
    let to: [(Destination, u64, NodeId, u32); 4] = [
        (0.into(), 1, NodeId(0), 1),
        (1.into(), 1, NodeId(2), 0),
        (SWITCHES[2].into(), 1, NodeId(2), 0),
        (HostId(0).into(), 2, NodeId(3), 0),
    ];
    for (note, (to, ..)) in (0..).zip(to) {
        let order = Order::Tell(to, 100, note);
        (network.program_input(at(10_000 * u64::from(note)), SWITCHES[1], order)).unwrap();
    }
    let (trace, _) = run(network);
    let heard = (0..).zip(to).map(|(note, (_, hops, node, port))| {
        let host = if node == NodeId(3) {
            LATENCY
        } else {
            Duration::ZERO
        };
        let time = at(10_000 * u64::from(note)) + (hop(100).times(hops) - host);
        (time, node, (port, SWITCHES[1].into(), Note(note)))
    });
    assert_eq!(trace, heard.collect::<Vec<_>>());
}

/// switch 1 is on the way, and its program hears nothing of what is not for it
#[test]
fn a_message_waits_and_is_lost_as_any_packet() {
    let mut network = row();
    let tell = |note, bytes| Order::Tell(HostId(1).into(), bytes, note);
    // the second waits for the first
    network.start(at(0), HostId(0), tell(0, 9_000)).unwrap();
    network.start(at(0), HostId(0), tell(1, 100)).unwrap();
    // the third finds the cable between switches 1 and 2 cut
    network.start(at(10_000), HostId(0), tell(2, 100)).unwrap();
    let cable = (SWITCHES[1], 1);
    (network.tx_down(at(10_000), cable, at(20_000), WhileDown::Drop)).unwrap();
    let (trace, lost) = run(network);
    let first = hop(9_000).times(4) - LATENCY;
    // right behind the first all the way: preamble and gap are 20 bytes
    let second = first + Duration::from_ps(10 * 120);
    let heard = |took, note| {
        (
            Time::ZERO + took,
            NodeId(4),
            (0, HostId(0).into(), Note(note)),
        )
    };
    assert_eq!(trace, [heard(first, 0), heard(second, 1)]);
    let [
        (
            time,
            node,
            Loss {
                reason: LossReason::LinkDown,
                bytes: 100,
                ..
            },
        ),
    ] = lost[..]
    else {
        panic!("{lost:?}");
    };
    assert_eq!((time, node), (at(10_000) + hop(100).times(2), NodeId(1)));
}

/// one with a port in each of two networks reaches the devices of both
#[test]
fn a_message_takes_the_network_its_receiver_is_in() {
    let mut network: Net = Network::with_program(1, Agent);
    let [a, b] = [0; 2].map(|_| network.switch(LATENCY));
    let host = |network: &mut Net| {
        let transport = OpenLoop::new(OPEN_LOOP);
        let host = (network.host(a, LINK, (QUEUES, QUEUES), transport, Desk)).unwrap();
        network.attach(host, b, LINK, (QUEUES, QUEUES)).unwrap();
        host
    };
    let [first, second] = [(); 2].map(|()| host(&mut network));
    let tell = |to, note| Order::Tell(to, 100, note);
    network.start(at(0), first, tell(b.into(), 0)).unwrap();
    network
        .start(at(1_000), first, tell(second.into(), 1))
        .unwrap();
    network
        .program_input(at(2_000), b, tell(second.into(), 2))
        .unwrap();
    let (trace, _) = run(network);
    let heard = [
        (at(0) + hop(100), NodeId(1), (0, first.into(), Note(0))),
        (
            at(1_000) + hop(100) + link(100),
            NodeId(3),
            (0, first.into(), Note(1)),
        ),
        (at(2_000) + link(100), NodeId(3), (1, b.into(), Note(2))),
    ];
    assert_eq!(trace, heard);
}

/// the circuit switch hangs off the last switch, and the one who tells it is at the first
#[test]
fn a_command_crosses_the_packet_switches() {
    let mut network = row();
    let ocs = network.ocs(RECONFIGURATION);
    for switch in [SWITCHES[0], SWITCHES[1]] {
        network
            .fiber(switch, ocs, LINK, QUEUES, Duration::ZERO)
            .unwrap();
    }
    network.management_link(SWITCHES[2], ocs, LINK).unwrap();
    let connections: Connections = Arc::from([(0, Some(1))]);
    let clear: Connections = Arc::from([(0, None)]);
    network
        .start(at(0), HostId(0), Order::Connect(ocs, connections))
        .unwrap();
    network
        .program_input(at(50_000), SWITCHES[0], Order::Connect(ocs, clear))
        .unwrap();
    let (inputs, nodes) = network.build().unwrap();
    let mut run: Run = Both::with_checksum(inputs);
    // 64 bytes and 8 for each port it names
    let first = at(0) + hop(72).times(3) + link(72);
    let second = at(50_000) + hop(72).times(2) + link(72);
    let before = |time: Time| Time::ZERO + Duration::from_ps(time.as_ps() - 1);
    for (until, connected) in [
        (before(first), None),
        (first, Some(1)),
        (before(second), Some(1)),
        (second, None),
    ] {
        run.run(until, &mut ()).unwrap();
        let ocs = run.node(nodes.ocs[ocs.0 as usize]).ocs().unwrap();
        assert_eq!(ocs.peer(0), connected, "at {until:?}");
    }
}
