//! what the program of a switch may do: read and write what a packet carries, pick its
//! port, hold it back, tell a neighbour, keep a timer

mod common;

use common::Both;
use margay::kernel::{Duration, NodeId, Time};
use margay::model::presets::{ieee_802_3dj_2026::ethernet, ue_1_1};
use margay::model::{
    Address, Application, Asic, Buffer, Classes, CreditLimit, Descriptor, DeviceId, Events, Flow,
    Hop, Host, HostId, LeafSpine, Link, MessageHandler, Network, OpenLoop, Program, Queue,
    ReceivedFlow, Record, Source, SwitchId, open_loop,
};
use std::convert::Infallible;

/// 800 Gb/s, 2 m
const LINK: Link = ethernet(800, Duration::from_ns(10));
const LATENCY: Duration = Duration::from_ns(250);
const OPEN_LOOP: open_loop::Config = open_loop::Config {
    mss: 936,
    header_size: 64,
    class: 1,
    spray: true,
};
const QUEUES: [Queue; 2] = [Queue::new(1 << 20); 2];
/// serialization delay of `bytes`, a cable, and the switch at its end
fn hop(bytes: u64) -> Duration {
    Duration::from_ps(10 * (8 + bytes)) + LINK.delay + LATENCY
}

/// sends every packet up the last of its next hops, and writes down what it sees
#[derive(Clone, Default)]
struct Watch {
    /// kept back until the timer
    held: Option<Descriptor<Trail>>,
}

/// how many switches a packet has left, and the most it left behind in a queue
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Debug)]
struct Trail {
    hops: u32,
    queue: u64,
}

#[derive(Clone, PartialEq, Eq, Debug)]
enum Seen {
    /// by the last switch
    Trail(Trail),
    /// at a port, what its far end said
    Heard(u32, u32),
    /// bytes a port had sent when a packet left
    Sent(u32),
}

/// the number of the switch that says it
#[derive(Clone, Hash)]
struct Said(u32);

#[derive(Clone, Hash)]
enum Order {
    /// tell the far end of this port the number of the switch
    Tell(u32),
}

impl Program<open_loop::Header> for Watch {
    type Shim = Trail;
    type Message = Said;
    type Timer = ();
    type Input = Order;
    type Record = Seen;
    /// packets the port sent
    type Registers = u32;

    fn ingress<X: Asic<open_loop::Header, Watch>>(
        &mut self,
        _: u32,
        packet: Descriptor<Trail>,
        asic: &mut X,
    ) {
        if packet.dst().switch() == asic.switch() {
            asic.record(|| Seen::Trail(packet.shim));
        }
        // the first packet of the host at port 3 waits here for 5 us
        if packet.src() == Address::new(asic.switch(), 3) && self.held.is_none() {
            self.held = Some(packet);
            return asic.timer(Duration::from_us(5), ());
        }
        let port = *asic.next_hops(packet.dst()).last().unwrap();
        asic.send(port, packet);
    }

    fn message<X: Asic<open_loop::Header, Watch>>(
        &mut self,
        from: Source,
        said: Said,
        asic: &mut X,
    ) {
        asic.record(|| Seen::Heard(from.port, said.0));
    }

    fn timer<X: Asic<open_loop::Header, Watch>>(&mut self, _: (), asic: &mut X) {
        asic.forward(self.held.take().unwrap());
    }

    fn input<X: Asic<open_loop::Header, Watch>>(&mut self, order: Order, asic: &mut X) {
        let Order::Tell(port) = order;
        let (number, sent) = (Said(asic.switch().0), *asic.registers(port));
        asic.send_message(port, 0, 64, number);
        asic.record(|| Seen::Sent(sent));
    }

    fn egress<P: Hop<open_loop::Header, Trail>>(sent: &mut u32, hop: &mut P) {
        let (queue_length, tx_bytes) = (hop.queue_length(), hop.tx_bytes());
        let packet = hop.packet();
        assert_eq!(tx_bytes, u64::from(*sent) * u64::from(packet.bytes()));
        let Trail { hops, queue } = packet.shim;
        packet.shim = Trail {
            hops: hops + 1,
            queue: queue.max(queue_length),
        };
        *sent += 1;
    }
}

/// leaves them to the application
impl MessageHandler<Said> for OpenLoop {}

/// writes down what it hears of
#[derive(Clone)]
struct Listener;

impl Application<Said> for Listener {
    type Timer = Infallible;
    type Input = Flow;
    type Record = (DeviceId, u32);

    fn input<H: Host<Listener, Said>>(&mut self, flow: Flow, host: &mut H) {
        host.start(flow);
    }

    fn timer<H: Host<Listener, Said>>(&mut self, timer: Infallible, _: &mut H) {
        match timer {}
    }

    fn received<H: Host<Listener, Said>>(&mut self, flow: ReceivedFlow, host: &mut H) {
        host.record(|| (flow.src.into(), flow.id));
    }

    fn message<H: Host<Listener, Said>>(&mut self, from: Source, said: Said, host: &mut H) {
        host.record(|| (from.device, said.0));
    }
}

type Trace = Vec<(
    Time,
    NodeId,
    Record<open_loop::Completion, (DeviceId, u32), Seen>,
)>;

/// two leaves of four hosts and two spines. each `(from, to, packets)` starts at zero
fn run(flows: &[(u32, u32, u64)], told: &[(Time, u32, u32)]) -> (Trace, Vec<u64>) {
    let mut network = Network::with_program(1, Watch::default());
    let fabric = LeafSpine {
        leaves: 2,
        spines: 2,
        hosts_per_leaf: 4,
        planes: 1,
        latency: LATENCY,
        host_link: LINK,
        fabric_link: LINK,
        switch_queues: &QUEUES,
        host_queues: &QUEUES,
    }
    .build(&mut network, |_| (OpenLoop::new(OPEN_LOOP), Listener))
    .unwrap();
    for (id, (from, to, packets)) in (0..).zip(flows) {
        let (dst, size) = (HostId(*to), packets * 936);
        network
            .start(Time::ZERO, HostId(*from), Flow::new(dst, id, size))
            .unwrap();
    }
    for (time, switch, port) in told {
        network
            .program_input(*time, SwitchId(*switch), Order::Tell(*port))
            .unwrap();
    }
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    let mut trace = Trace::new();
    run.run(Time::MAX, &mut trace).unwrap();
    let spines = fabric.spines.iter().map(|spine| {
        let ports = run.node(nodes.switches[spine.0 as usize]).ports();
        ports.map(|port| port.counters().packets).sum()
    });
    let spines = spines.collect();
    (trace, spines)
}

/// a flow whose packets have each their own entropy value takes one spine, because the
/// program says so. the last switch reads what the two before it wrote
#[test]
fn a_program_picks_the_port_and_writes_for_the_next() {
    let (trace, spines) = run(&[(0, 4, 100)], &[]);
    assert_eq!(spines, [0, 100]);
    let trails: Vec<_> = trace
        .iter()
        .filter_map(|(.., record)| match record {
            Record::Program(Seen::Trail(trail)) => Some(*trail),
            _ => None,
        })
        .collect();
    assert_eq!(trails, [Trail { hops: 2, queue: 0 }; 100]);
}

/// two hosts send to two others over one link between switches: a packet that leaves the
/// first leaf leaves behind what is queued there, at most half of what was sent
#[test]
fn a_program_sees_the_queue_a_packet_leaves_behind() {
    let (trace, _) = run(&[(0, 4, 50), (2, 5, 50)], &[]);
    let most = trace.iter().filter_map(|(.., record)| match record {
        Record::Program(Seen::Trail(trail)) => Some(trail.queue),
        _ => None,
    });
    assert_eq!(most.max(), Some(50_000));
}

/// a message is a packet of its own: it takes its bytes on the link, the cable and the
/// latency of the switch at the far end. a host hears one as well
#[test]
fn a_program_tells_its_neighbour() {
    // spines are switches 0 and 1, leaves 2 and 3. port 1 of a leaf leads to spine 1
    let at = Time::ZERO + Duration::from_us(1);
    let (trace, _) = run(&[], &[(at, 2, 1), (at, 2, 3)]);
    let leaf = NodeId(2);
    let heard = [
        (at, leaf, Record::Program(Seen::Sent(0))),
        (at, leaf, Record::Program(Seen::Sent(0))),
        (
            at + (hop(64) - LATENCY),
            NodeId(4 + 1),
            Record::App((SwitchId(2).into(), 2)),
        ),
        (at + hop(64), NodeId(1), Record::Program(Seen::Heard(0, 2))),
    ];
    assert_eq!(trace, heard);
}

/// host 1 is at port 3 of its leaf, after the two spines
#[test]
fn a_program_holds_a_packet_back() {
    let (trace, _) = run(&[(1, 4, 1)], &[]);
    let done = trace.iter().find_map(|(time, _, record)| match record {
        Record::Transport(done) => Some((*time, done.src, done.flow, done.fct)),
        _ => None,
    });
    let across = hop(1_000).times(4) - LATENCY + Duration::from_us(5);
    assert_eq!(done, Some((Time::ZERO + across, HostId(1), 0, across)));
}

/// adds up what packets leave behind at each port
#[derive(Clone)]
struct Behind;

#[derive(Clone, Copy, Hash)]
enum Ask {
    Pause(u32),
    Tell(u32),
}

impl<H> Program<H> for Behind {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Ask;
    type Record = u64;
    type Registers = u64;

    const EVENTS: Events = Events::NONE.egress();

    fn input<X: Asic<H, Self>>(&mut self, ask: Ask, asic: &mut X) {
        match ask {
            Ask::Pause(port) => asic.pause_upstream(port, 0),
            Ask::Tell(port) => {
                let bytes = *asic.registers(port);
                asic.record(|| bytes);
            }
        }
    }

    fn egress<P: Hop<H, ()>>(bytes: &mut u64, hop: &mut P) {
        *bytes += hop.queue_length();
    }
}

/// a packet of a paused class waits, and 40 of another class leave as they come
#[test]
fn a_program_sees_what_a_paused_class_has() {
    let mut network = Network::with_program(1, Behind);
    let [here, there] = [(); 2].map(|()| network.switch(LATENCY));
    let queues = [Queue::new(1 << 20); 2];
    network.link(here, there, LINK, &queues).unwrap();
    let mut host = |switch, class| {
        let config = open_loop::Config { class, ..OPEN_LOOP };
        let queues = (&queues[..], &queues[..]);
        (network.host(switch, LINK, queues, OpenLoop::new(config), ())).unwrap()
    };
    let (waits, goes, to) = (host(here, 0), host(here, 1), host(there, 0));
    let us = |us| Time::ZERO + Duration::from_us(us);
    network.program_input(us(0), there, Ask::Pause(0)).unwrap();
    network.start(us(5), waits, Flow::new(to, 0, 936)).unwrap();
    network
        .start(us(10), goes, Flow::new(to, 1, 40 * 936))
        .unwrap();
    network.program_input(us(50), here, Ask::Tell(0)).unwrap();
    let (inputs, _) = network.build().unwrap();
    let mut trace = Vec::new();
    Both::with_checksum(inputs).run(us(60), &mut trace).unwrap();
    let told = trace.iter().filter_map(|(.., record)| match record {
        Record::Program(bytes) => Some(*bytes),
        _ => None,
    });
    assert_eq!(told.collect::<Vec<_>>(), [40 * 1_000]);
}

/// at port 0, classes 0 and 1 take turns by the clock, as the slices of a calendar queue do
#[derive(Clone)]
struct Calendar {
    slot: Duration,
    open: u8,
}

impl<H> Program<H> for Calendar {
    type Shim = ();
    type Message = Infallible;
    type Timer = ();
    type Input = ();
    type Record = Infallible;
    type Registers = ();

    const EVENTS: Events = Events::NONE;

    fn input<X: Asic<H, Self>>(&mut self, (): (), asic: &mut X) {
        asic.pause_queue(0, 1);
        asic.timer(self.slot, ());
    }

    fn timer<X: Asic<H, Self>>(&mut self, (): (), asic: &mut X) {
        asic.pause_queue(0, self.open);
        self.open = 1 - self.open;
        asic.resume_queue(0, self.open);
        asic.timer(self.slot, ());
    }
}

/// two hosts send in a class each as fast as their link. the third gets packets one right after
/// the other, and in each slot those of one class alone
#[test]
fn a_program_turns_a_calendar_queue() {
    let (slot, open) = (Duration::from_ns(200), 0);
    let mut network = Network::with_program(1, Calendar { slot, open });
    let switch = network.switch(LATENCY);
    let queues = [Queue::new(1 << 20); 2];
    let hosts = [0, 0, 1].map(|class| {
        let config = open_loop::Config { class, ..OPEN_LOOP };
        let queues = (&queues[..], &queues[..]);
        (network.host(switch, LINK, queues, OpenLoop::new(config), ())).unwrap()
    });
    network.program_input(Time::ZERO, switch, ()).unwrap();
    // a flow is one packet
    for id in 0..400 {
        for from in &hosts[1..] {
            let flow = Flow::new(hosts[0], id, 936);
            network.start(Time::ZERO, *from, flow).unwrap();
        }
    }
    let (inputs, _) = network.build().unwrap();
    let mut trace = Vec::new();
    let until = Time::ZERO + Duration::from_us(20);
    (Both::with_checksum(inputs).run(until, &mut trace)).unwrap();
    // with 20 bytes of preamble and gap
    let packet = Duration::from_ps(10 * 1_020);
    let to_host = Duration::from_ps(10 * 1_008) + LINK.delay;
    let sent: Vec<(Duration, HostId)> = (trace.iter())
        .filter_map(|(time, _, record)| match record {
            Record::Transport(done) => Some((*time - (Time::ZERO + to_host), done.src)),
            _ => None,
        })
        .collect();
    assert_eq!(sent.len(), 800);
    for (at, src) in &sent {
        let open = at.as_ps() / slot.as_ps() % 2;
        assert_eq!(*src, hosts[1 + open as usize], "at {at:?}");
    }
    // while both classes have packets
    let after = |pair: &[(Duration, HostId)]| pair[1].0 - pair[0].0;
    assert!(sent[..700].windows(2).all(|pair| after(pair) == packet));
}

/// says which one it is
#[derive(Clone)]
struct Named(u32);

impl<H> Program<H> for Named {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = u32;
    type Registers = ();

    const EVENTS: Events = Events::NONE.ingress();

    fn ingress<X: Asic<H, Self>>(&mut self, _: u32, packet: Descriptor, asic: &mut X) {
        asic.record(|| self.0);
        asic.forward(packet);
    }
}

#[test]
fn a_switch_can_run_a_program_of_its_own() {
    let mut network = Network::with_program(1, Named(7));
    let switches = [(); 3].map(|()| network.switch(LATENCY));
    for pair in switches.windows(2) {
        network.link(pair[0], pair[1], LINK, &QUEUES).unwrap();
    }
    let hosts = [switches[0], switches[2]].map(|switch| {
        let queues = (&QUEUES[..], &QUEUES[..]);
        let host = OpenLoop::new(OPEN_LOOP);
        network.host(switch, LINK, queues, host, ()).unwrap()
    });
    network.switch_program(switches[1], Named(9)).unwrap();
    (network.start(Time::ZERO, hosts[0], Flow::new(hosts[1], 0, 1))).unwrap();
    let (inputs, _) = network.build().unwrap();
    let mut trace = Vec::new();
    (Both::with_checksum(inputs).run(Time::MAX, &mut trace)).unwrap();
    let names = trace.iter().filter_map(|(_, node, record)| match record {
        Record::Program(name) => Some((*node, *name)),
        _ => None,
    });
    let expected = [(0, 7), (1, 9), (2, 7)].map(|(node, name)| (NodeId(node), name));
    assert_eq!(names.collect::<Vec<_>>(), expected);
}

/// tells the switch it is told of, and says who tells it
#[derive(Clone)]
struct Relay;

impl<H> Program<H> for Relay {
    type Shim = ();
    type Message = Said;
    type Timer = Infallible;
    type Input = SwitchId;
    type Record = DeviceId;
    type Registers = ();

    const EVENTS: Events = Events::NONE;

    fn input<X: Asic<H, Self>>(&mut self, to: SwitchId, asic: &mut X) {
        asic.send_message(to, 0, 100, Said(asic.switch().0));
    }

    fn message<X: Asic<H, Self>>(&mut self, from: Source, _: Said, asic: &mut X) {
        asic.record(|| from.device);
    }
}

/// hosts attach to the first of 4 switches in a row alone
#[test]
fn a_message_crosses_switches_to_one_without_hosts() {
    let mut network: Network<OpenLoop, (), Relay> = Network::with_program(1, Relay);
    let switches = [(); 4].map(|()| network.switch(LATENCY));
    for pair in switches.windows(2) {
        network.link(pair[0], pair[1], LINK, &QUEUES).unwrap();
    }
    let queues = (&QUEUES[..], &QUEUES[..]);
    let host = OpenLoop::new(OPEN_LOOP);
    (network.host(switches[0], LINK, queues, host, ())).unwrap();
    let (first, last) = (switches[0], switches[3]);
    network.program_input(Time::ZERO, first, last).unwrap();
    network.program_input(Time::ZERO, last, first).unwrap();
    let (inputs, _) = network.build().unwrap();
    let mut trace = Vec::new();
    (Both::with_checksum(inputs).run(Time::MAX, &mut trace)).unwrap();
    let heard = trace.iter().filter_map(|(_, node, record)| match record {
        Record::Program(heard) => Some((*node, *heard)),
        _ => None,
    });
    let expected = [(NodeId(0), last.into()), (NodeId(3), first.into())];
    assert_eq!(heard.collect::<Vec<_>>(), expected);
}

/// makes packets longer as they leave, and gives them another class
#[derive(Clone)]
struct Rewrite {
    more: u32,
    class: u8,
}

impl<H> Program<H> for Rewrite {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    /// those of `Rewrite`
    type Registers = (u32, u8);

    const EVENTS: Events = Events::NONE.egress();
    const SELECTS_NEXT_HOPS: bool = false;
    const READS_ENTROPY: bool = false;

    fn registers(&self, _: SwitchId, _: u32) -> (u32, u8) {
        (self.more, self.class)
    }

    fn egress<P: Hop<H, ()>>((more, class): &mut (u32, u8), hop: &mut P) {
        let packet = hop.packet();
        packet.set_bytes(packet.bytes() + *more);
        packet.set_class(*class);
    }
}

/// how many packets of 1,000 bytes in class 1 arrive of 8 that come to one port at once
fn of_eight(program: Rewrite, queue: u64, buffer: Option<Buffer>) -> usize {
    let mut network = Network::with_program(1, program);
    if let Some(buffer) = buffer {
        network.buffer(buffer);
    }
    let switch = network.switch(LATENCY);
    let queues = [Queue::new(queue); 3];
    let hosts = [(); 9].map(|()| {
        let transport = OpenLoop::new(OPEN_LOOP);
        let host = network.host(switch, LINK, (&queues, &QUEUES), transport, ());
        host.unwrap()
    });
    for (id, host) in (0..8).zip(hosts) {
        let flow = Flow::new(hosts[8], id, 936);
        network.start(Time::ZERO, host, flow).unwrap();
    }
    let mut run = Both::with_checksum(network.build().unwrap().0);
    let mut trace = Vec::new();
    run.run(Time::MAX, &mut trace).unwrap();
    let arrived = |record: &Record<_>| matches!(record, Record::Transport(_));
    trace.iter().filter(|(.., record)| arrived(record)).count()
}

/// a packet has the room in its queue that it came with, until its last bit has left. what a program
/// makes of it takes its time on the wire alone
#[test]
fn a_queue_counts_a_packet_as_it_came() {
    for (more, class) in [(0, 1), (2_000, 1), (0, 2), (2_000, 2), (0, 0)] {
        for (queue, fit) in [(8_192, 8), (7_999, 7), (4_096, 4), (3_000, 3)] {
            let program = Rewrite { more, class };
            assert_eq!(of_eight(program.clone(), queue, None), fit);
            // queues that share as much have no more room
            let buffer = Buffer::new(queue);
            assert_eq!(of_eight(program, 1 << 20, Some(buffer)), fit);
        }
    }
}

/// a port has asked for credits by the class that the packet waits in
#[test]
#[should_panic(expected = "with credits, a packet gets another class at ingress")]
fn a_packet_keeps_its_class_at_egress_where_it_needs_credits() {
    let limit = CreditLimit::PerClass(1_600);
    let buffer = Buffer {
        cbfc: Some(ue_1_1::cbfc(Classes::of(&[1]), 64, limit)),
        ..Buffer::new(1 << 30)
    };
    of_eight(Rewrite { more: 0, class: 2 }, 1 << 20, Some(buffer));
}

/// drops the first packet or keeps it back, and sends the second twice
#[derive(Clone, Default)]
struct Copies {
    drops: bool,
    seen: u32,
    held: Option<Descriptor>,
}

impl<H: Clone + Send> Program<H> for Copies {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = ();

    const EVENTS: Events = Events::NONE.ingress();

    fn ingress<X: Asic<H, Copies>>(&mut self, _: u32, packet: Descriptor, asic: &mut X) {
        self.seen += 1;
        match self.seen {
            1 if self.drops => asic.drop(packet),
            1 => self.held = Some(packet),
            _ => {
                let copy = asic.replicate(&packet);
                asic.forward(packet);
                asic.forward(copy);
            }
        }
        if self.seen == 2
            && let Some(first) = self.held.take()
        {
            asic.forward(first);
        }
    }
}

/// 2 packets, of which one comes twice. the flow is complete once the other has come too, and never
/// without it. the flow after it is one packet, comes twice and is complete once
#[test]
fn a_copy_of_a_packet_completes_no_flow() {
    for drops in [true, false] {
        let mut network = Network::with_program(
            1,
            Copies {
                drops,
                ..Copies::default()
            },
        );
        let switch = network.switch(LATENCY);
        let hosts = [(); 2].map(|()| {
            let transport = OpenLoop::new(OPEN_LOOP);
            let host = network.host(switch, LINK, (&QUEUES, &QUEUES), transport, ());
            host.unwrap()
        });
        for (id, packets) in [(0, 2), (1, 1)] {
            let flow = Flow::new(hosts[1], id, packets * 936);
            network.start(Time::ZERO, hosts[0], flow).unwrap();
        }
        let (inputs, nodes) = network.build().unwrap();
        let mut run = Both::with_checksum(inputs);
        let mut trace = Vec::new();
        run.run(Time::MAX, &mut trace).unwrap();
        let slot = Duration::from_ps(10 * 1_020);
        // the second packet is at the switch a slot after the first, and goes ahead of it twice
        let end = Time::ZERO + slot + hop(1_000) + slot * 2 + (hop(1_000) - LATENCY);
        let ends = trace.iter().filter_map(|(time, _, record)| match record {
            Record::Transport(done) => Some((*time, done.size)),
            _ => None,
        });
        let want = match drops {
            true => vec![(end, 936)],
            false => vec![(end, 2 * 936), (end + slot, 936)],
        };
        assert_eq!(ends.collect::<Vec<_>>(), want);
        let receiver = run.node(nodes.hosts[1]).host().unwrap().transport();
        assert_eq!(receiver.completed(), want.len() as u64);
        let left = receiver.received(hosts[0], 0);
        assert_eq!(
            left.map(|left| (left.packets, left.bytes)),
            drops.then_some((1, 936))
        );
    }
}
