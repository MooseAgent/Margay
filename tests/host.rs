//! hosts: ports on several planes, and applications above the transport

mod common;

use common::Both;
use margay::kernel::{Duration, NodeId, Sequential, Time};
use margay::model::app::Completion;
use margay::model::paths::Spray;
use margay::model::presets::{
    csg_htsim_841d9e7, ns3_datacenter_4dd55d8, ue_1_1, uet_htsim_65ea315,
};
use margay::model::roce::FixedRate;
use margay::model::tcp::{self, Algorithm, Tcp};
use margay::model::uet::Nscc;
use margay::model::{
    Application, Clock, Clocked, Device, Either, FatTree, Flow, Host, HostId, LeafSpine, Link,
    Loss, LossModel, LossReason, Ndp, Network, NetworkError, Nic, OpenLoop, Packet, PerPort, Queue,
    Random, Rate, ReceivedFlow, Record, RingAllReduce, Roce, Speed, SwitchId, Transport, Trimming,
    Uet, WhileDown, ndp, open_loop,
};
use std::convert::Infallible;
use std::num::NonZeroU64;

/// 800 Gb/s
const BYTE: Duration = Duration::from_ps(10);
/// 2 m
const CABLE: Duration = Duration::from_ns(10);
const LATENCY: Duration = Duration::from_ns(250);
const LINK: Link = Link {
    preamble: 8,
    ifg: 12,
    ..Link::new(Speed::per_byte(BYTE), CABLE)
};
/// a full packet of `OpenLoop`: 64 bytes of headers, 936 of payload
const PACKET: u32 = 1_000;
const PAYLOAD: u64 = 936;
const OPEN_LOOP: open_loop::Config = open_loop::Config {
    mss: PAYLOAD as u32,
    header_size: 64,
    class: 1,
    spray: false,
};
/// serialization delay of a full packet
const SERIALIZATION: Duration = Duration::from_ps(10 * (8 + 1_000));
/// from one packet's first bit to the next packet's
const SLOT: Duration = Duration::from_ps(10 * (8 + 1_000 + 12));
const ROOMY: [Queue; 2] = [Queue::new(1 << 30); 2];

const FABRIC: LeafSpine = LeafSpine {
    leaves: 2,
    spines: 2,
    hosts_per_leaf: 2,
    planes: 1,
    latency: LATENCY,
    host_link: LINK,
    fabric_link: LINK,
    switch_queues: &ROOMY,
    host_queues: &ROOMY,
};

type Run<T, A> = (
    Both<Device<T, A>>,
    Vec<NodeId>,
    Vec<(
        Time,
        NodeId,
        Record<<T as Transport>::Record, <A as Application>::Record>,
    )>,
);

fn run<T, A>(network: Network<T, A>) -> Run<T, A>
where
    T: Transport + Clone,
    A: Application + Clone + Send,
    A::Timer: Send,
    A::Input: Send,
    T::Record: Clone + Send + PartialEq + std::fmt::Debug,
    A::Record: Clone + Send + PartialEq + std::fmt::Debug,
{
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    let mut trace = Vec::new();
    run.run(Time::MAX, &mut trace).unwrap();
    (run, nodes.hosts, trace)
}

/// two leaves, two spines and two hosts a leaf on each of `planes` planes. host 0 sends
/// `packets` packets to host 2, each with its own entropy value
fn sprayed(planes: u32, packets: u64) -> (Run<OpenLoop, ()>, Vec<HostId>) {
    let mut network = Network::new(1);
    let host = |_| {
        (
            OpenLoop::new(open_loop::Config {
                spray: true,
                ..OPEN_LOOP
            }),
            (),
        )
    };
    let fabric = LeafSpine { planes, ..FABRIC };
    let fabric = fabric.build(&mut network, host).unwrap();
    let flow = Flow::new(fabric.hosts[2], 0, packets * PAYLOAD);
    network.start(Time::ZERO, fabric.hosts[0], flow).unwrap();
    (run(network), fabric.hosts)
}

fn done<A>(
    trace: &[(Time, NodeId, Record<open_loop::Completion, A>)],
) -> Vec<open_loop::Completion> {
    let done = trace.iter().filter_map(|(.., record)| match record {
        Record::Transport(done) => Some(*done),
        _ => None,
    });
    done.collect()
}

/// a flow of eight packets takes seven slots at one port, and three when two ports send
/// four each. then four links and three switches for the last packet
#[test]
fn a_host_sends_on_every_plane_at_once() {
    let across = SERIALIZATION * 4 + CABLE * 4 + LATENCY * 3;
    for (planes, slots) in [(1, 7), (2, 3)] {
        let ((run, nodes, trace), hosts) = sprayed(planes, 8);
        let [done] = done(&trace)[..] else {
            panic!("one flow, done once");
        };
        let flow = (done.src, done.flow, done.size);
        assert_eq!(flow, (hosts[0], 0, 8 * PAYLOAD));
        assert_eq!(done.fct, SLOT * slots + across, "{planes} planes");
        let sender = run.node(nodes[0]).host().unwrap();
        let sent: Vec<u64> = (0..planes)
            .map(|port| sender.port(port).counters().packets)
            .collect();
        assert_eq!(sent.iter().sum::<u64>(), 8);
        assert!(sent.iter().all(|sent| *sent == 8 / u64::from(planes)));
        assert_eq!(trace.len(), 1, "no packet dropped or without a route");
    }
}

/// planes meet at hosts alone: a host has an address on each, and no path leads from
/// one plane to another
#[test]
fn the_directory_knows_each_plane() {
    let mut network = Network::<OpenLoop>::new(1);
    let host = |_| {
        (
            OpenLoop::new(open_loop::Config {
                spray: true,
                ..OPEN_LOOP
            }),
            (),
        )
    };
    let fabric = LeafSpine {
        spines: 4,
        planes: 3,
        ..FABRIC
    };
    let fabric = fabric.build(&mut network, host).unwrap();
    let (_, nodes) = network.build().unwrap();
    let directory = nodes.directory;
    let at = |host: u32, port| {
        directory
            .address(fabric.hosts[host as usize], port)
            .unwrap()
    };
    for port in 0..3 {
        // 4 spines and 2 leaves a plane, spines first: the leaves are switches 4 and 5,
        // 10 and 11, 16 and 17. a leaf's ports 0 to 3 go up
        let leaves = (SwitchId(6 * port + 4), SwitchId(6 * port + 5));
        assert_eq!((at(0, port).switch(), at(3, port).switch()), leaves);
        assert_eq!((at(0, port).port(), at(1, port).port()), (4, 5));
        assert_eq!(directory.host(at(3, port)), Some(fabric.hosts[3]));
        assert_eq!(directory.paths(at(0, port), at(1, port)), 1);
        assert_eq!(directory.paths(at(0, port), at(2, port)), 4);
        assert_eq!(directory.paths(at(0, port), at(2, (port + 1) % 3)), 0);
    }
    assert_eq!(directory.addresses(fabric.hosts[3]).len(), 3);
    assert_eq!(directory.address(fabric.hosts[0], 3), None);
}

/// two hosts whose first ports are in planes apart, and whose second ones meet, or of which
/// one has a port in the first plane alone: packets take the port that leads to the other
#[test]
fn packets_take_a_port_that_leads_to_their_receiver() {
    for (from, to) in [(&[0, 2][..], &[1, 2][..]), (&[0, 1], &[0]), (&[0], &[0, 1])] {
        for spray in [false, true] {
            let mut network = Network::<OpenLoop>::new(1);
            let planes = [(); 3].map(|()| network.switch(LATENCY));
            let queues: (&[Queue], &[Queue]) = (&ROOMY, &ROOMY);
            let hosts = [from, to].map(|ports| {
                let transport = OpenLoop::new(open_loop::Config { spray, ..OPEN_LOOP });
                let host = network.host(planes[ports[0]], LINK, queues, transport, ());
                for port in &ports[1..] {
                    (network.attach(host.unwrap(), planes[*port], LINK, queues)).unwrap();
                }
                host.unwrap()
            });
            for id in 0..2 {
                let (dst, size) = (hosts[1], 10 * PAYLOAD);
                (network.start(Time::ZERO, hosts[0], Flow::new(dst, id, size))).unwrap();
            }
            let (_, _, trace) = run(network);
            let done = |(.., record): &(_, _, Record<_, _>)| matches!(record, Record::Transport(_));
            assert_eq!(trace.iter().filter(|record| done(record)).count(), 2);
            assert_eq!(trace.len(), 2, "{trace:?}");
        }
    }
}

/// Al-Fares et al.: with k = 4, one path under an edge switch, two within a pod, four
/// between pods
#[test]
fn the_directory_counts_the_paths_of_a_fat_tree() {
    let mut network = Network::<OpenLoop>::new(1);
    let host = |_| {
        (
            OpenLoop::new(open_loop::Config {
                spray: true,
                ..OPEN_LOOP
            }),
            (),
        )
    };
    let tree = FatTree {
        k: 4,
        hosts_per_edge: 2,
        latency: LATENCY,
        host_link: LINK,
        fabric_link: LINK,
        switch_queues: &ROOMY,
        host_queues: &ROOMY,
    };
    let tree = tree.build(&mut network, host).unwrap();
    let (_, nodes) = network.build().unwrap();
    let directory = nodes.directory;
    let paths = |from: usize, to: usize| {
        let at = |host| directory.address(tree.hosts[host], 0).unwrap();
        directory.paths(at(from), at(to))
    };
    assert_eq!(tree.hosts.len(), 16);
    assert_eq!(
        (paths(0, 1), paths(0, 2), paths(0, 4), paths(15, 0)),
        (1, 2, 4, 4)
    );
}

#[test]
fn a_description_of_hosts_is_checked() {
    let mut network = Network::<OpenLoop>::new(1);
    let switch = network.switch(LATENCY);
    let transport = || OpenLoop::new(OPEN_LOOP);
    let host = (network.host(switch, LINK, (&ROOMY, &ROOMY), transport(), ())).unwrap();
    let (nobody, nowhere) = (HostId(1), SwitchId(1));
    let queues: (&[Queue], &[Queue]) = (&ROOMY, &ROOMY);
    assert_eq!(
        network.attach(nobody, switch, LINK, queues).unwrap_err(),
        NetworkError::NoSuchHost(nobody)
    );
    assert_eq!(
        network.attach(host, nowhere, LINK, queues).unwrap_err(),
        NetworkError::NoSuchSwitch(nowhere)
    );
    let second = network.attach(host, switch, LINK, queues).unwrap();
    assert_eq!((second.switch(), second.port()), (switch, 1));
    assert_eq!(network.address(host, 1), Some(second));
    assert_eq!(
        (network.address(host, 2), network.address(nobody, 0)),
        (None, None)
    );
    let down = |network: &mut Network<OpenLoop>, port| {
        network.tx_down(Time::ZERO, port, Time::MAX, WhileDown::Hold)
    };
    assert_eq!(down(&mut network, (host, 1)), Ok(()));
    assert_eq!(
        down(&mut network, (host, 2)),
        Err(NetworkError::NoSuchPort(2))
    );
    assert_eq!(
        down(&mut network, (nobody, 0)),
        Err(NetworkError::NoSuchHost(nobody))
    );
}

/// writes down what the transport tells it
#[derive(Clone)]
struct Listener;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Heard {
    Sent(u32),
    Received(HostId, u32),
}

impl Application for Listener {
    type Timer = Infallible;
    type Input = Flow;
    type Record = Heard;

    fn input<H: Host<Listener>>(&mut self, flow: Flow, host: &mut H) {
        host.start(flow);
    }

    fn timer<H: Host<Listener>>(&mut self, timer: Infallible, _: &mut H) {
        match timer {}
    }

    fn sent<H: Host<Listener>>(&mut self, flow: Flow, host: &mut H) {
        host.record(|| Heard::Sent(flow.id));
    }

    fn received<H: Host<Listener>>(&mut self, flow: ReceivedFlow, host: &mut H) {
        host.record(|| Heard::Received(flow.src, flow.id));
    }
}

/// host 0 starts `flows` for host 1, each at a time. host 1 sends on `back`
fn pair<T: Transport>(
    transport: impl Fn(u32) -> T,
    back: Link,
    flows: &[(Duration, u32, u64)],
) -> Network<T, Listener> {
    let mut network = Network::new(1);
    let switch = network.switch(LATENCY);
    let queues: (&[Queue], &[Queue]) = (&ROOMY, &ROOMY);
    let from = network.host(switch, LINK, queues, transport(0), Listener);
    let dst = (network.host(switch, [LINK, back], queues, transport(1), Listener)).unwrap();
    for (at, id, size) in flows.iter().copied() {
        let flow = Flow::new(dst, id, size);
        (network.start(Time::ZERO + at, from.unwrap(), flow)).unwrap();
    }
    network
}

/// what each host's application heard, and when
fn heard<R>(trace: &[(Time, NodeId, Record<R, Heard>)]) -> Vec<(Duration, NodeId, Heard)> {
    let heard = trace
        .iter()
        .filter_map(|(time, node, record)| match record {
            Record::App(heard) => Some((*time - Time::ZERO, *node, *heard)),
            _ => None,
        });
    heard.collect()
}

fn tcp() -> Tcp {
    let config = tcp::Config::new(Duration::from_ms(1));
    Tcp::new(config, Algorithm::RENO)
}

/// the id of a flow is not free again when the flow has ended
#[test]
#[should_panic(expected = "host 0 starts flow 7 after flow 7, and ids go up")]
fn a_flow_id_is_used_once() {
    let flows = [(Duration::ZERO, 7, 1_000), (Duration::from_ms(5), 7, 2_000)];
    let (inputs, _) = pair(|_| tcp(), LINK, &flows).build().unwrap();
    let mut run = Sequential::new(inputs);
    let _ = run.run(Time::MAX, &mut ());
}

/// it does not leave at another one without a word
#[test]
#[should_panic(expected = "host 0 starts flow 0 at port 1, and has 1 of them")]
fn a_flow_leaves_at_a_port_that_is_there() {
    let mut network = Network::new(1);
    let switch = network.switch(LATENCY);
    let hosts = [(); 2].map(|()| {
        let transport = OpenLoop::new(OPEN_LOOP);
        let host = network.host(switch, LINK, (&ROOMY, &ROOMY), transport, ());
        host.unwrap()
    });
    let flow = Flow {
        port: Some(1),
        ..Flow::new(hosts[1], 0, PAYLOAD)
    };
    network.start(Time::ZERO, hosts[0], flow).unwrap();
    let (inputs, _) = network.build().unwrap();
    let _ = Sequential::new(inputs).run(Time::MAX, &mut ());
}

#[test]
#[should_panic(expected = "host 0 starts flow 3, which has no bytes")]
fn a_flow_has_a_byte_at_least() {
    let flows = [(Duration::ZERO, 3, 0)];
    let (inputs, _) = pair(|_| tcp(), LINK, &flows).build().unwrap();
    let mut run = Sequential::new(inputs);
    let _ = run.run(Time::MAX, &mut ());
}

/// without one it would leave in no time
#[test]
#[should_panic(expected = "a packet without payload has 1 to 65,535 bytes, and not 0")]
fn an_ack_has_a_byte_at_least() {
    let config = tcp::Config {
        header_size: 0,
        ..tcp::Config::new(Duration::from_ms(1))
    };
    Tcp::new(config, Algorithm::RENO);
}

/// ten segments, ten ACKs, and the tenth is lost. the flow has arrived, the sender does
/// not know, and its RTO sends the last segment again: the receiver acknowledges it, and
/// neither application hears twice
#[test]
fn a_flow_that_has_arrived_is_acknowledged_again() {
    let back = Link {
        loss: LossModel::Every(NonZeroU64::new(10).unwrap()),
        ..LINK
    };
    let network = pair(|_| tcp(), back, &[(Duration::ZERO, 4, 10 * 1_460)]);
    let (run, hosts, trace) = run(network);
    let [(arrived, at, first), (ended, by, second)] = heard(&trace)[..] else {
        panic!("{:?}", heard(&trace));
    };
    assert_eq!((at, first), (hosts[1], Heard::Received(HostId(0), 4)));
    assert_eq!((by, second), (hosts[0], Heard::Sent(4)));
    assert!(arrived < Duration::from_ms(1) && ended > Duration::from_ms(1));
    let done = trace.iter().find_map(|(.., record)| match record {
        Record::Transport(tcp::Record::Completion {
            retransmits,
            timeouts,
            ..
        }) => Some((*retransmits, *timeouts)),
        _ => None,
    });
    assert_eq!(done, Some((1, 1)));
    let sender = run.node(hosts[0]).host().unwrap();
    assert_eq!(
        (sender.unfinished_flows(), sender.port(0).counters().packets),
        (0, 11)
    );
}

/// hosts 0 and 1 share a switch, hosts 2 and 3 another, and all four a third, as a rack has a
/// fabric of its own beside the one for all. host 0 sends two flows of ten packets to each of
/// the others. the packets that host 0 sends at each port
fn two_fabrics<T>(transport: impl Fn(u32) -> T) -> [u64; 2]
where
    T: Transport + Clone,
    T::Record: Clone + Send + PartialEq + std::fmt::Debug,
{
    let mut network = Network::new(1);
    let [one, two, all] = [(); 3].map(|()| network.switch(LATENCY));
    let queues: (&[Queue], &[Queue]) = (&ROOMY, &ROOMY);
    let hosts: Vec<HostId> = (0..4)
        .map(|number| {
            let own = if number < 2 { one } else { two };
            let host = network.host(own, LINK, queues, transport(number), Listener);
            network.attach(host.unwrap(), all, LINK, queues).unwrap();
            host.unwrap()
        })
        .collect();
    for id in 0..6 {
        let flow = Flow::new(hosts[1 + id as usize / 2], id, 10_000);
        network.start(Time::ZERO, hosts[0], flow).unwrap();
    }
    let (run, nodes, trace) = run(network);
    let lost = trace
        .iter()
        .any(|record| matches!(record.2, Record::Loss(_)));
    assert!(!lost, "every packet has a route");
    let received = |heard: &&(Duration, NodeId, Heard)| matches!(heard.2, Heard::Received(..));
    assert_eq!(heard(&trace).iter().filter(received).count(), 6);
    let sender = run.node(nodes[0]).host().unwrap();
    [0, 1].map(|port| sender.port(port).counters().packets)
}

#[test]
fn a_flow_leaves_at_a_port_that_leads_to_its_receiver() {
    let config = ns3_datacenter_4dd55d8::roce(48, 60, false);
    let roce = |_| Roce::new(config, FixedRate(Rate::gbps(800)));
    // of the flows to host 1 the second takes the shared fabric, as do all to the others
    assert_eq!(two_fabrics(roce), [10, 50]);
    let speed = Speed::gbps(1_600);
    let rtt = Duration::from_us(2);
    let config = uet_htsim_65ea315::uet(speed, ue_1_1::bdp(speed, rtt));
    let control = Nscc::new(uet_htsim_65ea315::nscc(speed, rtt, true));
    let uet = |number| {
        let random = Random::new(1, number, 0);
        let spray = Spray::new(uet_htsim_65ea315::SPRAYING, uet_htsim_65ea315::EVS, random);
        Uet::new(config, control.clone(), spray)
    };
    let [own, shared] = two_fabrics(uet);
    assert!(own > 0 && own < shared, "{own} and {shared}");
}

/// sends a packet each time its port is idle, and a short one in between
#[derive(Clone)]
struct OneByOne;

impl Transport for OneByOne {
    type Header = ();
    type Timer = ();
    /// the port was called idle
    type Record = ();

    fn start<N: Nic<OneByOne>>(&mut self, flow: Flow, nic: &mut N) {
        let dst = nic.directory().address(flow.dst, 0).unwrap();
        nic.send(0, Packet::new(dst, nic.address(0), PACKET, ()));
        nic.notify_idle(0);
        nic.timer(CABLE, ());
    }

    fn timer<N: Nic<OneByOne>>(&mut self, (): (), nic: &mut N) {
        let own = nic.address(0);
        nic.send(0, Packet::new(own, own, 64, ()));
    }

    fn port_idle<N: Nic<OneByOne>>(&mut self, _: u32, nic: &mut N) {
        nic.record(|| ());
        if nic.now() < Time::ZERO + SLOT * 5 {
            let own = nic.address(0);
            nic.send(0, Packet::new(own, own, PACKET, ()));
            nic.notify_idle(0);
        }
    }

    fn receive<N: Nic<OneByOne>>(&mut self, _: u32, _: Packet<()>, _: &mut N) {}
}

/// a port is idle when its last packet has left, not when it starts to
#[test]
fn a_port_is_idle_when_all_has_left() {
    let (_, hosts, trace) = run(pair(|_| OneByOne, LINK, &[(Duration::ZERO, 0, 1)]));
    let idle = trace
        .iter()
        .filter_map(|(time, node, record)| match record {
            Record::Transport(()) => Some((*time - Time::ZERO, *node)),
            _ => None,
        });
    let short = BYTE * (8 + 64 + 12);
    let want = (1..=5).map(|packets| (SLOT * packets + short, hosts[0]));
    assert!(idle.eq(want), "{trace:?}");
}

/// has a packet to send when the run begins
#[derive(Clone)]
struct Early(u32);

impl Transport for Early {
    type Header = ();
    type Timer = Infallible;
    type Record = u32;

    const HANDLES_INIT: bool = true;

    fn init<N: Nic<Early>>(&mut self, nic: &mut N) {
        let Early(number) = *self;
        nic.record(|| number);
        let own = nic.address(0);
        nic.send(0, Packet::new(own, own, PACKET, ()));
    }

    fn start<N: Nic<Early>>(&mut self, _: Flow, _: &mut N) {}

    fn receive<N: Nic<Early>>(&mut self, _: u32, _: Packet<()>, nic: &mut N) {
        let Early(number) = *self;
        nic.record(|| number + 10);
    }

    fn timer<N: Nic<Early>>(&mut self, timer: Infallible, _: &mut N) {
        match timer {}
    }
}

/// a transport hears that the run begins whatever it is wrapped in
#[test]
fn every_transport_begins() {
    let transport = |_| {
        let first = Clocked::new(Clock::default(), Early(1));
        let second = PerPort::new([Early(2)]);
        margay::model::Both::new(first, second, |_| true)
    };
    let (.., trace) = run(pair(transport, LINK, &[]));
    let heard = trace.iter().filter_map(|(time, _, record)| match record {
        Record::Transport(Either::First(number) | Either::Second(number)) => Some((*time, *number)),
        _ => None,
    });
    let arrives = Time::ZERO + SERIALIZATION * 2 + CABLE * 2 + LATENCY;
    let begin = [(Time::ZERO, 1), (Time::ZERO, 2)];
    let want = [
        begin,
        begin,
        [(arrives, 11), (arrives, 11)],
        [(arrives + SLOT, 12), (arrives + SLOT, 12)],
    ];
    assert!(heard.eq(want.into_iter().flatten()), "{trace:?}");
}

/// flows of one packet that start together leave one after another, however many
#[test]
fn flows_that_start_together_all_leave() {
    let across = SERIALIZATION * 2 + CABLE * 2 + LATENCY;
    for count in 1..=5 {
        let flows: Vec<_> = (0..count).map(|id| (Duration::ZERO, id, PAYLOAD)).collect();
        let transport = |_| OpenLoop::new(OPEN_LOOP);
        let (_, hosts, trace) = run(pair(transport, LINK, &flows));
        let heard = heard(&trace);
        let arrived = heard.into_iter().filter(|(_, node, _)| *node == hosts[1]);
        let want = (0..count).map(|id| {
            let at = across + SLOT * u64::from(id);
            (at, hosts[1], Heard::Received(HostId(0), id))
        });
        assert!(arrived.eq(want), "{count} flows");
    }
}

/// steps of each member that is done, and how long they took
fn ring_done<R>(trace: &[(Time, NodeId, Record<R, Completion>)]) -> Vec<(u32, Duration)> {
    let done = trace.iter().filter_map(|(.., record)| match record {
        Record::App(done) => Some((done.steps, done.cct)),
        _ => None,
    });
    done.collect()
}

/// the hosts before and after `member` in a ring
fn beside(member: u32, members: u32) -> [HostId; 2] {
    [member + members - 1, member + 1].map(|host| HostId(host % members))
}

/// `members` hosts on one switch in a ring, every one started at time zero
fn ring<T>(
    members: u32,
    (chunk, steps, compute, window): (u64, u32, Duration, u32),
    transport: impl Fn(u32) -> T,
) -> Run<T, RingAllReduce>
where
    T: Transport + Clone,
    T::Record: Clone + Send + PartialEq + std::fmt::Debug,
{
    let mut network = Network::new(1);
    let switch = network.switch(LATENCY);
    for member in 0..members {
        let app = RingAllReduce::new(beside(member, members), chunk, steps, compute);
        let app = app.window(window);
        let host = network.host(switch, LINK, (&ROOMY, &ROOMY), transport(member), app);
        network.start(Time::ZERO, host.unwrap(), ()).unwrap();
    }
    run(network)
}

/// three members, a chunk of one packet. the open-loop transport is done with a chunk as
/// it leaves, so a step lasts until the chunk from the member before has crossed the
/// switch: two links and one switch. then 1 us of compute
#[test]
fn a_ring_waits_for_each_chunk_before_the_next_step() {
    let compute = Duration::from_us(1);
    let transport = |_| OpenLoop::new(OPEN_LOOP);
    let (run, hosts, trace) = ring(3, (PAYLOAD, 4, compute, 1), transport);
    let across = SERIALIZATION * 2 + CABLE * 2 + LATENCY;
    assert_eq!(ring_done(&trace), [(4, across * 4 + compute * 3); 3]);
    assert_eq!(done(&trace).len(), 3 * 4);
    for host in hosts {
        let host = run.node(host).host().unwrap();
        assert_eq!((host.app().step(), host.port(0).counters().packets), (4, 4));
    }
}

/// two members, a chunk of one segment, no compute. a chunk is sent on when it has arrived, over
/// two links and a switch. TCP is done with it when its ACK is back, by the same way, and with
/// a window of 1 a step lasts until then, but for the last
#[test]
fn a_ring_over_tcp_waits_for_the_acknowledgement_with_a_window_of_1() {
    let config = tcp::Config::new(Duration::from_ms(10));
    let (data, ack, ifg) = (8 + 1_500, 8 + 40, 12);
    let way = |bytes| BYTE * (2 * bytes) + CABLE * 2 + LATENCY;
    // the ACK of a chunk leaves just before the next chunk
    let one_way = way(data) * 3 + BYTE * (2 * (ack + ifg));
    let waits = way(data) * 3 + way(ack) * 2;
    for (window, took) in [(1, waits), (2, one_way), (3, one_way)] {
        let (_, _, trace) = ring(2, (1_460, 3, Duration::ZERO, window), |_| {
            Tcp::new(config, Algorithm::RENO)
        });
        assert_eq!(ring_done(&trace), [(3, took); 2]);
        let flows = trace.iter().filter(|(.., record)| {
            matches!(
                record,
                Record::Transport(tcp::Record::Completion { timeouts: 0, .. })
            )
        });
        assert_eq!(flows.count(), 2 * 3);
    }
}

/// an all-reduce over four members is six steps. over NDP every member ends, and every
/// chunk is acknowledged
#[test]
fn a_ring_over_ndp_ends() {
    let config = csg_htsim_841d9e7::ndp(LINK.speed);
    let data = Queue {
        trimming: Some(Trimming {
            size: 64,
            class: 0,
            newest: true,
            last_hop: false,
        }),
        ..Queue::new(8 * 9_064)
    };
    let queues = [ROOMY[0], data];
    let mut network = Network::new(1);
    let switch = network.switch(LATENCY);
    let (members, steps) = (4, 6);
    for member in 0..members {
        let app = RingAllReduce::new(
            beside(member, members),
            300_000,
            steps,
            Duration::from_us(5),
        );
        let transport = Ndp::new(config, Random::new(1, member, 0));
        let host = network.host(switch, LINK, (&queues, &queues), transport, app);
        network.start(Time::ZERO, host.unwrap(), ()).unwrap();
    }
    let (_, _, trace) = run(network);
    let rings = ring_done(&trace);
    assert_eq!(rings.len(), members as usize);
    assert!(rings.iter().all(|ring| ring.0 == steps));
    let flows = trace
        .iter()
        .filter(|(.., record)| matches!(record, Record::Transport(ndp::Completion { .. })));
    assert_eq!(flows.count(), (members * steps) as usize);
    let losses = trace.iter().filter(|(.., record)| {
        matches!(
            record,
            Record::Loss(Loss {
                reason: LossReason::QueueFull | LossReason::Unroutable,
                ..
            })
        )
    });
    assert_eq!(losses.count(), 0);
}

/// two members on two planes, one with cables 100 times as long, and a chunk of two
/// packets, one a plane. a step ends when both are here, and not with the packet that was
/// sent last and comes first
#[test]
fn a_ring_waits_for_a_packet_that_is_overtaken() {
    let far = Link {
        delay: CABLE * 100,
        ..LINK
    };
    let mut network = Network::new(1);
    let (slow, fast) = (network.switch(LATENCY), network.switch(LATENCY));
    let queues: (&[Queue], &[Queue]) = (&ROOMY, &ROOMY);
    for member in 0..2 {
        let app = RingAllReduce::new(beside(member, 2), 2 * PAYLOAD, 3, Duration::ZERO);
        let transport = OpenLoop::new(open_loop::Config {
            spray: true,
            ..OPEN_LOOP
        });
        let host = (network.host(slow, far, queues, transport, app)).unwrap();
        network.attach(host, fast, LINK, queues).unwrap();
        network.start(Time::ZERO, host, ()).unwrap();
    }
    let (_, _, trace) = run(network);
    let step = SERIALIZATION * 2 + CABLE * 200 + LATENCY;
    assert_eq!(ring_done(&trace), [(3, step * 3); 2]);
}

/// nobody sends a lost packet again: a member waits for ever, and does not take the last
/// packet of the chunk for all of it
#[test]
fn a_ring_waits_for_ever_for_a_lost_packet() {
    let lossy = Link {
        loss: LossModel::Every(NonZeroU64::new(2).unwrap()),
        ..LINK
    };
    let mut network = Network::new(1);
    let switch = network.switch(LATENCY);
    for member in 0..2 {
        let app = RingAllReduce::new(beside(member, 2), 3 * PAYLOAD, 1, Duration::ZERO);
        let transport = OpenLoop::new(OPEN_LOOP);
        let host = network.host(switch, [LINK, lossy], (&ROOMY, &ROOMY), transport, app);
        network.start(Time::ZERO, host.unwrap(), ()).unwrap();
    }
    let (run, hosts, trace) = run(network);
    assert_eq!((ring_done(&trace), done(&trace)), (vec![], vec![]));
    for (host, from) in hosts.iter().zip([1, 0]) {
        let host = run.node(*host).host().unwrap();
        let arrived = host.transport().received(HostId(from), 0).unwrap();
        assert_eq!((host.app().step(), arrived.packets), (0, 2));
    }
}

/// the switch drops what it has for member 1 in the first step. member 1 never ends that step,
/// whatever comes after, and each of the others ends one more than the member before it
#[test]
fn a_ring_does_not_take_a_chunk_for_the_lost_one_before_it() {
    let mut network = Network::new(1);
    let switch = network.switch(LATENCY);
    for member in 0..4 {
        let app = RingAllReduce::new(beside(member, 4), PAYLOAD, 4, Duration::ZERO);
        let transport = OpenLoop::new(OPEN_LOOP);
        let host = network.host(switch, LINK, (&ROOMY, &ROOMY), transport, app);
        network.start(Time::ZERO, host.unwrap(), ()).unwrap();
    }
    let to_1 = network.address(HostId(1), 0).unwrap().port();
    let step = SERIALIZATION * 2 + CABLE * 2 + LATENCY;
    (network.tx_down(
        Time::ZERO,
        (switch, to_1),
        Time::ZERO + step,
        WhileDown::Drop,
    ))
    .unwrap();
    let (run, hosts, trace) = run(network);
    let step = |host: &NodeId| run.node(*host).host().unwrap().app().step();
    let steps: Vec<_> = hosts.iter().map(step).collect();
    assert_eq!((steps, ring_done(&trace)), (vec![3, 0, 1, 2], vec![]));
}
