//! a switch whose ports share nothing serves each on its own, and the kernel takes it in two
//! parts where that makes its steps longer. a program that needs all events of the switch in
//! order, here one that does nothing, has them in order. every packet fares the same in both

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::paths::Spray;
use margay::model::presets::ieee_802_3dj_2026::ethernet;
use margay::model::presets::{csg_htsim_841d9e7, dctcp_2010, ns2_xpass_f4e38bc, uet_htsim_65ea315};
use margay::model::tcp::{self, Algorithm};
use margay::model::uet::Nscc;
use margay::model::{
    Admission, Alpha, Asic, Buffer, Cbfc, Classes, CreditLimit, Descriptor, DeviceId, Events,
    ExpressPass, FatTree, Flow, Hop, HostId, LeafSpine, Link, LinkState, LossModel, Managed,
    MarkAt, Marking, Match, MessageHandler, Multipath, Ndp, Network, OpenLoop, Packet, PacketLoss,
    Pfc, PortCounters, PortId, Program, Queue, QueueDiscipline, Queues, Random, Rate, Record,
    RoundRobin, Shaper, Source, Speed, SwitchId, Tcp, TrafficManager, Transport, Trimming, Uet,
    WhileDown, Xoff, open_loop,
};
use std::convert::Infallible;
use std::fmt::Debug;
use std::num::NonZeroU64;

#[derive(Clone)]
struct Whole;

impl<H> Program<H> for Whole {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = ();

    // to hear of a link that comes up would be one event more
    const EVENTS: Events = Events::NONE.ingress().egress().dequeued().port_idle();
    const SELECTS_NEXT_HOPS: bool = false;
    const READS_ENTROPY: bool = false;
}

/// a program that does nothing
trait Idle<H>:
    Program<H, Shim = (), Message = Infallible, Timer = Infallible, Input = Infallible>
    + Program<H, Record = Infallible, Registers = ()>
    + Send
{
}

impl<H> Idle<H> for () {}
impl<H> Idle<H> for Whole {}

/// does at random whatever a program may do, and tells what it sees
#[derive(Clone)]
struct Anything<const INGRESS: bool, const EGRESS: bool> {
    /// of 1,000 packets, how many it does each thing to
    odds: [u64; 15],
    classes: u64,
    switches: u64,
    held: Vec<(u32, Descriptor<u32>)>,
}

#[derive(Clone, Hash)]
struct Count(u32);

impl MessageHandler<Count> for OpenLoop {}

#[derive(Clone, Hash)]
enum Later {
    Act,
    Send,
    Resume(u32, u8),
    ResumeQueue(u32, u8),
}

impl<const INGRESS: bool, const EGRESS: bool> Anything<INGRESS, EGRESS> {
    fn draw(dice: &mut Dice, classes: u64, switches: u64, circuits: u64) -> Self {
        let most = dice.one(&[2, 20, 70]);
        let mut odds = [(); 15].map(|()| dice.some(50, |dice| dice.between(0, most)).unwrap_or(0));
        odds[12] *= circuits;
        // with the TTL below, each packet brings less than one more on its way
        for more in [2, 7, 8] {
            odds[more] = odds[more].min(40);
        }
        Anything {
            odds,
            classes,
            switches,
            held: Vec::new(),
        }
    }
}

impl<H: Clone, const INGRESS: bool, const EGRESS: bool> Program<H> for Anything<INGRESS, EGRESS> {
    /// a digest of what `egress` has seen at the switches so far
    type Shim = u32;
    type Message = Count;
    type Timer = Later;
    type Input = ();
    type Record = [u64; 3];
    /// packets sent
    type Registers = u32;

    const EVENTS: Events = match (INGRESS, EGRESS) {
        (true, true) => Events::NONE.ingress().egress().link_changed(),
        (true, false) => Events::NONE.ingress().link_changed(),
        (false, true) => Events::NONE.egress().link_changed(),
        (false, false) => Events::NONE.link_changed(),
    };

    fn input<X: Asic<H, Self>>(&mut self, (): (), asic: &mut X) {
        asic.timer(Duration::from_ns(1), Later::Act);
    }

    fn ingress<X: Asic<H, Self>>(&mut self, from: u32, packet: Descriptor<u32>, asic: &mut X) {
        let mut packet = packet;
        let hops = asic.next_hops(packet.dst()).to_vec();
        if hops.is_empty() {
            return asic.unroutable(packet);
        }
        let mut drawn = asic.random().below(1_000);
        let act = self.odds.iter().position(|odds| {
            let is_it = drawn < *odds;
            drawn = drawn.saturating_sub(*odds);
            is_it
        });
        let port = hops[asic.random().below(hops.len() as u64) as usize];
        let class = asic.random().below(self.classes) as u8;
        let ns = 1 + asic.random().below(3_000);
        match act.filter(|act| packet.ttl() > 58 || ![2, 7, 8].contains(act)) {
            Some(0) => {
                let length = |port: &u32| (asic.port(*port).queue_length(), *port);
                let (length, port) = hops.iter().map(length).min().unwrap();
                asic.record(|| [0, length, port.into()]);
                asic.send(port, packet);
            }
            Some(1) => {
                let admission = asic.enqueue(port, packet, ns * 4);
                asic.record(|| [1, u64::from(admission == Admission::Accepted), ns]);
            }
            Some(2) => {
                let copy = asic.replicate(&packet);
                asic.send(port, copy);
                asic.forward(packet);
            }
            Some(3) => match ns % 3 {
                0 => asic.consume(packet),
                1 => asic.drop(packet),
                _ => asic.unroutable(packet),
            },
            Some(4) => {
                self.held.push((port, packet));
                asic.timer(Duration::from_ns(ns), Later::Send);
            }
            Some(5) => {
                packet.set_class(class);
                packet.mark();
                asic.send(port, packet);
            }
            Some(6) => {
                asic.pause_upstream(from, class);
                asic.timer(Duration::from_ns(ns), Later::Resume(from, class));
                asic.forward(packet);
            }
            Some(7) => {
                match ns % 3 {
                    0 => asic.send_message(from, class, 64 + ns as u32, Count(packet.shim)),
                    1 => asic.send_message(
                        SwitchId((ns % self.switches) as u32),
                        class,
                        200,
                        Count(0),
                    ),
                    _ => asic.send_message(HostId((ns % 3) as u32), class, 1_000, Count(1)),
                }
                asic.forward(packet);
            }
            Some(8) => {
                if let Some(header) = asic.header(&packet) {
                    let header = header.clone();
                    let bytes = 64 + ns as u32;
                    asic.originate(Packet::new(packet.dst(), packet.src(), bytes, header));
                }
                asic.forward(packet);
            }
            Some(9) => {
                let free = asic.free_buffer().unwrap_or(0);
                asic.record(|| [9, free, 0]);
                asic.forward(packet);
            }
            Some(10) => {
                let bytes = 64 + (packet.bytes() + ns as u32) % 3_900;
                packet.set_bytes(bytes);
                asic.forward(packet);
            }
            Some(11) => {
                let other = ns as u32 % asic.ports();
                let sent = *asic.registers(other);
                let counters = asic.port(other).counters();
                asic.record(|| [11, sent.into(), counters.bytes]);
                asic.forward(packet);
            }
            Some(12) => {
                let peer = 1 + (ns % (self.switches - 1)) as u32;
                asic.connect(0, [(0, Some(peer))].into());
                asic.forward(packet);
            }
            Some(13) => {
                let other = ns as u32 % asic.ports();
                asic.pause_queue(other, class);
                asic.timer(Duration::from_ns(ns), Later::ResumeQueue(other, class));
                asic.forward(packet);
            }
            Some(14) => {
                let to = packet.dst().switch();
                if to != asic.switch() {
                    let mut routes = asic.routes().clone();
                    let mut ports = hops;
                    ports.dedup();
                    ports.push(port);
                    routes.set_next_hops(to, &ports);
                    asic.set_routes(routes);
                }
                asic.forward(packet);
            }
            _ => {
                asic.record(|| [13, packet.shim.into(), packet.bytes().into()]);
                asic.forward(packet);
            }
        }
    }

    fn message<X: Asic<H, Self>>(&mut self, from: Source, message: Count, asic: &mut X) {
        let ports = 0..asic.ports();
        let queued = ports.map(|port| asic.port(port).queue_length()).sum();
        asic.record(|| [14, message.0.into(), queued]);
        if let (Count(2..), DeviceId::Switch(switch)) = (message, from.device) {
            asic.send_message(switch, 0, 100, Count(1));
        }
    }

    fn timer<X: Asic<H, Self>>(&mut self, timer: Later, asic: &mut X) {
        match timer {
            Later::Act => {
                let ns = 1 + asic.random().below(3_000);
                let class = asic.random().below(self.classes) as u8;
                let ports = asic.ports().into();
                let port = asic.random().below(ports) as u32;
                match asic.random().below(6) {
                    0 => {
                        asic.pause_upstream(port, class);
                        asic.timer(Duration::from_ns(ns), Later::Resume(port, class));
                    }
                    5 => {
                        asic.pause_queue(port, class);
                        asic.timer(Duration::from_ns(ns), Later::ResumeQueue(port, class));
                    }
                    1 => {
                        let to = SwitchId((ns % self.switches) as u32);
                        asic.send_message(to, class, 200, Count(2));
                    }
                    2 => {
                        let free = asic.free_buffer().unwrap_or(0);
                        asic.record(|| [16, free, 0]);
                    }
                    _ => {
                        let sent = *asic.registers(port);
                        let queued = asic.port(port).queue_length();
                        asic.record(|| [17, sent.into(), queued]);
                    }
                }
                if asic.now() < Time::ZERO + Duration::from_us(80) {
                    asic.timer(Duration::from_ns(ns), Later::Act);
                }
            }
            Later::Resume(port, class) => asic.resume_upstream(port, class),
            Later::ResumeQueue(port, class) => asic.resume_queue(port, class),
            Later::Send => {
                let place = asic.random().below(self.held.len() as u64) as usize;
                let (port, packet) = self.held.swap_remove(place);
                asic.send(port, packet);
            }
        }
    }

    fn link_changed<X: Asic<H, Self>>(&mut self, port: u32, asic: &mut X) {
        let is_up = asic.port(port).is_up();
        asic.record(|| [15, port.into(), is_up.into()]);
    }

    fn egress<P: Hop<H, u32>>(registers: &mut u32, hop: &mut P) {
        *registers += 1;
        let seen = hop.now().as_ps() ^ hop.queue_length() << 20 ^ hop.tx_bytes() << 8;
        let seen = (seen as u32 ^ (seen >> 32) as u32).wrapping_add(*registers);
        let packet = hop.packet();
        packet.shim = (packet.shim ^ seen).wrapping_mul(0x9e37_79b9);
        if packet.shim >> 28 == 0 {
            packet.set_bytes(packet.bytes() + 4);
        }
    }
}

/// does at random whatever a traffic manager may do
#[derive(Clone)]
struct Meddler<const DEQUEUED: bool> {
    /// of 1,000 packets, how many it does each thing to
    odds: [u64; 5],
    classes: u64,
    /// by port, packets that have come into its queues and not left them. a queue by rank does not
    /// tell of those that it drops, so there may be fewer
    queued: Vec<u32>,
}

impl<const DEQUEUED: bool> Meddler<DEQUEUED> {
    fn draw(dice: &mut Dice, classes: u64) -> Self {
        let most = dice.one(&[2, 20, 70]);
        Meddler {
            odds: [(); 5].map(|()| dice.some(60, |dice| dice.between(0, most)).unwrap_or(0)),
            classes,
            queued: Vec::new(),
        }
    }
}

impl<H, const DEQUEUED: bool> TrafficManager<H> for Meddler<DEQUEUED> {
    /// a pause ends
    type Timer = (u32, u8);
    /// bytes sent
    type Registers = u64;

    const EVENTS: Events = match DEQUEUED {
        true => Events::NONE.ingress().egress().dequeued(),
        false => Events::NONE.ingress().egress(),
    };

    fn enqueue<Q: Queues<H, Self>>(
        &mut self,
        port: u32,
        mut packet: Descriptor<Q::Shim>,
        queues: &mut Q,
    ) -> Admission {
        let mut drawn = queues.random().below(1_000);
        let act = self.odds.iter().position(|odds| {
            let is_it = drawn < *odds;
            drawn = drawn.saturating_sub(*odds);
            is_it
        });
        let bytes = 1 + queues.random().below(9_000);
        let threshold = match act {
            Some(0) => queues.port(port).class_queue_length(packet.class()) + bytes,
            Some(1) => {
                let other = bytes as u32 % queues.ports();
                *queues.registers(other) % (4 * bytes)
            }
            Some(2) => queues.free_buffer().unwrap_or(bytes) / 2,
            Some(3) => {
                packet.mark();
                packet.set_class((bytes % self.classes) as u8);
                u64::MAX
            }
            Some(4) => {
                if let Some(from) = packet.ingress_port() {
                    let class = (bytes % self.classes) as u8;
                    queues.pause_upstream(from, class);
                    queues.timer(Duration::from_ns(bytes), (from, class));
                }
                u64::MAX
            }
            _ => u64::MAX,
        };
        let admission = queues.enqueue(port, packet, threshold);
        if DEQUEUED && admission != Admission::Dropped {
            self.queued.resize(queues.ports() as usize, 0);
            self.queued[port as usize] += 1;
        }
        admission
    }

    fn dequeued<Q: Queues<H, Self>>(&mut self, port: u32, _: u8, _: &mut Q) {
        let queued = &mut self.queued[port as usize];
        *queued = queued
            .checked_sub(1)
            .expect("it came into its queue before");
    }

    fn timer<Q: Queues<H, Self>>(&mut self, (port, class): (u32, u8), queues: &mut Q) {
        queues.resume_upstream(port, class);
    }

    fn egress<G, P: Hop<H, G>>(sent: &mut u64, hop: &mut P) {
        let queued = hop.queue_length();
        let packet = hop.packet();
        *sent += u64::from(packet.bytes());
        if (*sent ^ queued).is_multiple_of(7) {
            packet.mark();
        }
    }
}

const LINK: Link = ethernet(100, Duration::from_ns(500));

const fn trimming(packets: u64) -> [Queue; 2] {
    let trimming = Some(Trimming {
        size: 64,
        class: 0,
        newest: true,
        last_hop: true,
    });
    let data = Queue {
        trimming,
        ..Queue::new(packets * 9_000)
    };
    [Queue::new(packets * 18_000), data]
}

const ROOMY: [Queue; 2] = [Queue::new(1 << 40); 2];

const LEAF_SPINE: LeafSpine = LeafSpine {
    leaves: 2,
    spines: 3,
    hosts_per_leaf: 4,
    planes: 1,
    latency: Duration::from_ns(500),
    host_link: LINK,
    fabric_link: LINK,
    switch_queues: &ROOMY,
    host_queues: &ROOMY,
};
const FAT_TREE: FatTree = FatTree {
    k: 4,
    hosts_per_edge: 2,
    latency: Duration::ZERO,
    host_link: LINK,
    fabric_link: LINK,
    switch_queues: &ROOMY,
    host_queues: &ROOMY,
};

/// what happened: the records of transports by host, what became of packets, and what each
/// port of each switch counted
#[derive(PartialEq, Debug)]
struct Outcome<R> {
    done: Vec<(Time, usize, R)>,
    losses: Vec<(Time, String)>,
    ports: Vec<Vec<PortCounters>>,
}

/// step of the kernel, events, outcome
type Ran<R> = (Duration, u64, Outcome<R>);

/// `far`: hosts take 2 us to send, longer than a packet goes between two switches
fn run<T, S>(mut network: Network<T, (), S>, far: bool) -> Ran<T::Record>
where
    T: MessageHandler<Infallible> + Clone + Send,
    T::Header: Clone + Send,
    T::Timer: Clone + Send,
    T::Record: Clone + Send + PartialEq + Debug,
    S: Idle<T::Header>,
{
    let ports = (0..16).flat_map(|host| [0, 1].map(|port| PortId::Host(HostId(host), port)));
    for port in ports.filter(|_| far) {
        if let Ok(link) = network.link_from(port) {
            link.delay = link.delay + Duration::from_us(2);
        }
    }
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Both::on(inputs, &[1, 2]);
    let (_, step) = run.pass();
    let mut trace = Vec::new();
    run.run(Time::MAX, &mut trace).unwrap();
    let (mut done, mut losses) = (Vec::new(), Vec::new());
    for (time, node, record) in trace {
        match record {
            Record::Transport(record) => {
                let host = nodes.hosts.iter().position(|host| *host == node);
                done.push((time, host.unwrap(), record));
            }
            Record::Loss(loss) => losses.push((time, format!("{loss:?}"))),
            _ => {}
        }
    }
    losses.sort();
    let ports = nodes.switches.iter().map(|switch| {
        let ports = run.node(*switch).ports();
        ports.map(|port| port.counters()).collect()
    });
    let ports = ports.collect();
    let outcome = Outcome {
        done,
        losses,
        ports,
    };
    (step, run.events(), outcome)
}

/// `cuts`: of cables at a switch in two parts, an event of each part
fn alike<R: PartialEq + Debug>(far: bool, cuts: u64, apart: Ran<R>, whole: Ran<R>) {
    assert_eq!(apart.0 > whole.0, far, "{:?} and {:?}", apart.0, whole.0);
    assert_eq!(apart.1, whole.1 + cuts, "events");
    assert!(apart.2.done.len() > 10 && !apart.2.losses.is_empty());
    assert_eq!(apart.2, whole.2);
}

/// 15 senders to one receiver and a permutation at once. queues of eight packets trim, and
/// draw which packet to cut. a cable is cut and mended
#[test]
fn ndp_on_a_fat_tree() {
    fn network<S: Program<<Ndp as Transport>::Header>>(program: S) -> Network<Ndp, (), S> {
        let mut network = Network::with_program(3, program);
        network.multipath(Multipath::SourceRouting);
        let config = csg_htsim_841d9e7::ndp(LINK.speed);
        let host = |number| (Ndp::new(config, Random::new(3, number, 0)), ());
        let fabric = FatTree {
            latency: Duration::from_ns(500),
            switch_queues: &trimming(8),
            ..FAT_TREE
        };
        let tree = fabric.build(&mut network, host).unwrap();
        for (host, from) in (0..).zip(&tree.hosts) {
            for (id, to) in [(0, 0), (1, (host + 5) % 16)] {
                let flow = Flow::new(tree.hosts[to], id, 300_000);
                if to != host {
                    network.start(Time::ZERO, *from, flow).unwrap();
                }
            }
        }
        let us = |us| Time::ZERO + Duration::from_us(us);
        network.link_down(us(40), (SwitchId(5), 1), us(90)).unwrap();
        network
    }
    for (far, cuts) in [(false, 0), (true, 2)] {
        alike(far, cuts, run(network(()), far), run(network(Whole), far));
    }
}

/// DCTCP by ECMP between two leaves. links lose packets now and then
#[test]
fn dctcp_on_a_leaf_spine() {
    fn network<S: Program<<Tcp as Transport>::Header>>(program: S) -> Network<Tcp, (), S> {
        let mut network = Network::with_program(4, program);
        let config = tcp::Config {
            ecn: tcp::EcnMode::Dctcp(dctcp_2010::DCTCP),
            ..tcp::Config::new(dctcp_2010::MIN_RTO)
        };
        let marks = [Queue {
            marking: Some(dctcp_2010::MARKING_10G),
            ..Queue::new(300_000)
        }];
        let lossy = Link {
            loss: LossModel::Bernoulli(1 << 20),
            ..LINK
        };
        let host = |_| (Tcp::new(config, Algorithm::RENO), ());
        let fabric = LeafSpine {
            fabric_link: lossy,
            switch_queues: &marks,
            ..LEAF_SPINE
        };
        let made = fabric.build(&mut network, host).unwrap();
        for host in 0..8 {
            for id in 0..4 {
                let flow = Flow::new(made.hosts[(host + 3 + id as usize) % 8], id, 2_000_000);
                let at = Time::ZERO + Duration::from_us(u64::from(id) * 20);
                network.start(at, made.hosts[host], flow).unwrap();
            }
        }
        network
    }
    for far in [false, true] {
        alike(far, 0, run(network(()), far), run(network(Whole), far));
    }
}

/// UET sprayed over two planes of cut-through switches, all hosts to all others, with a
/// spine that fails and comes back
#[test]
fn uet_on_two_planes() {
    fn network<S: Program<<Uet as Transport>::Header>>(program: S) -> Network<Uet, (), S> {
        let mut network = Network::with_program(5, program);
        network.cut_through(64);
        let speed = Speed::gbps(200);
        let rtt = Duration::from_us(10);
        let config = uet_htsim_65ea315::uet(speed, 250_000);
        let control = Nscc::new(uet_htsim_65ea315::nscc(speed, rtt, true));
        let host = |number| {
            let random = Random::new(5, number, 0);
            let spray = Spray::new(uet_htsim_65ea315::SPRAYING, uet_htsim_65ea315::EVS, random);
            (Uet::new(config, control.clone(), spray), ())
        };
        let fabric = LeafSpine {
            leaves: 3,
            spines: 2,
            hosts_per_leaf: 3,
            planes: 2,
            switch_queues: &trimming(20),
            ..LEAF_SPINE
        };
        let made = fabric.build(&mut network, host).unwrap();
        for from in &made.hosts {
            for HostId(id) in made.hosts.iter().filter(|to| *to != from) {
                let flow = Flow::new(HostId(*id), *id, 400_000);
                network.start(Time::ZERO, *from, flow).unwrap();
            }
        }
        let us = |us| Time::ZERO + Duration::from_us(us);
        network
            .switch_down(us(30), made.spines[1], us(300))
            .unwrap();
        network
    }
    for (far, cuts) in [(false, 0), (true, 3)] {
        alike(far, cuts, run(network(()), far), run(network(Whole), far));
    }
}

/// ExpressPass from every host to 2 others. shapers hold credits back, and drop them
#[test]
fn expresspass_on_a_fat_tree() {
    use ns2_xpass_f4e38bc::{LINK, expresspass, queues};
    fn network<S>(program: S) -> Network<ExpressPass, (), S>
    where
        S: Program<<ExpressPass as Transport>::Header>,
    {
        let mut network = Network::with_program(5, program);
        network.multipath(Multipath::SourceRouting);
        let host = |number| {
            (
                ExpressPass::new(expresspass(LINK.speed), Random::new(5, number, 0)),
                (),
            )
        };
        let queues = queues(LINK.speed);
        let fabric = FatTree {
            switch_queues: &queues,
            host_queues: &queues,
            ..FAT_TREE
        };
        let tree = fabric.build(&mut network, host).unwrap();
        for (host, from) in (0..).zip(&tree.hosts) {
            for (id, to) in [(host % 4, 0), (4 + host % 4, (host + 5) % 16)] {
                let flow = Flow::new(tree.hosts[to as usize], id, 300_000);
                if to != host {
                    network.start(Time::ZERO, *from, flow).unwrap();
                }
            }
        }
        network
    }
    for far in [false, true] {
        alike(far, 0, run(network(()), far), run(network(Whole), far));
    }
}

/// leaves 1 and 2 have no spine in common, so what one sends the other goes down to leaf 0 and
/// up again. that leaf has to be taken whole
#[test]
fn dctcp_down_and_up_again() {
    fn network<S: Program<<Tcp as Transport>::Header>>(program: S) -> Network<Tcp, (), S> {
        let mut network = Network::with_program(6, program);
        let config = tcp::Config {
            ecn: tcp::EcnMode::Dctcp(dctcp_2010::DCTCP),
            ..tcp::Config::new(dctcp_2010::MIN_RTO)
        };
        let queues = [Queue {
            marking: Some(dctcp_2010::MARKING_10G),
            ..Queue::new(100_000)
        }];
        let [spine, other, both, one, two] = [(); 5].map(|()| network.switch(Duration::ZERO));
        for (leaf, spine) in [(both, spine), (both, other), (one, spine), (two, other)] {
            network.link(leaf, spine, LINK, &queues).unwrap();
        }
        let mut hosts = Vec::new();
        for leaf in [both, one, two].into_iter().cycle().take(9) {
            let transport = Tcp::new(config, Algorithm::RENO);
            let queues = (&queues[..], &ROOMY[..1]);
            hosts.push(network.host(leaf, LINK, queues, transport, ()).unwrap());
        }
        for (host, from) in (0..).zip(&hosts) {
            for id in 0..3 {
                let flow = Flow::new(hosts[(host + 1 + id) % 9], id as u32, 1_000_000);
                network.start(Time::ZERO, *from, flow).unwrap();
            }
        }
        network
    }
    let step = |far| {
        let (apart, whole) = (run(network(()), far), run(network(Whole), far));
        let step = apart.0;
        alike(false, 0, apart, whole);
        step
    };
    assert_eq!(step(false), step(true));
}

/// what `Dice::network` draws routes by, and hosts on circuit switches
const REROUTES: u32 = 9;
const FIBERS: u32 = 10;
const SPEEDS: u32 = 11;
/// and for faults
const FAULTS: u32 = 12;
/// whether it is aligned
const ALIGNED: u32 = 13;

/// of a packet of 1,000 bytes at 100 Gb/s, with preamble and gap
const SLOT: u64 = 81_600;

/// draws a network
struct Dice {
    random: Random,
    /// speeds, distances and packets are alike and flows start by the same clock, so that much
    /// happens at the same time
    is_aligned: bool,
}

impl Dice {
    fn new(seed: u64, what: u32) -> Dice {
        Dice {
            random: Random::new(seed, what, 0),
            is_aligned: false,
        }
    }

    fn between(&mut self, least: u64, most: u64) -> u64 {
        least + self.random.below(most - least + 1)
    }

    fn one<T: Copy>(&mut self, of: &[T]) -> T {
        of[self.random.below(of.len() as u64) as usize]
    }

    fn is(&mut self, percent: u64) -> bool {
        self.random.below(100) < percent
    }

    fn some<T>(&mut self, percent: u64, what: impl FnOnce(&mut Dice) -> T) -> Option<T> {
        self.is(percent).then(|| what(self))
    }

    fn time(&mut self, us: u64) -> Time {
        let time = self.random.below(us * 1_000_000);
        Time::from_ps(if self.is_aligned {
            time / SLOT * SLOT
        } else {
            time
        })
    }

    fn cable(&mut self, gbps: u64) -> Link {
        let most = self.one(&[20, 500, 3_000]);
        let delay = self.between(1, most);
        match self.is_aligned {
            true => ethernet(100, Duration::from_ps(SLOT * (1 + delay / 500))),
            false => ethernet(gbps, Duration::from_ns(delay)),
        }
    }

    fn link(&mut self) -> Link {
        let (loss, retry) = match self.between(0, 14) {
            0 => (self.every(5, 40), None),
            1 => (LossModel::Bernoulli(self.between(1, 1 << 28) as u32), None),
            2 => {
                let loss = LossModel::Bernoulli(self.between(1, 1 << 28) as u32);
                (loss, Some(Duration::from_ns(self.between(0, 2_000))))
            }
            _ => (LossModel::None, None),
        };
        let gbps = self.one(&[10, 25, 100, 400, 3_200]);
        Link {
            loss,
            retry,
            ..self.cable(gbps)
        }
    }

    fn every(&mut self, least: u64, most: u64) -> LossModel {
        LossModel::Every(NonZeroU64::new(self.between(least, most)).unwrap())
    }

    /// those of a port, for `classes`. `ranks`: packets may be served by rank
    fn queues(&mut self, classes: u64, lossless: Classes, ranks: bool) -> Vec<Queue> {
        // the last classes take turns
        let turns = self.between(0, 3 * classes);
        let queue = |class: u64| {
            let mut queue = Queue::new(self.between(3_000, 60_000));
            queue.marking = self.some(40, |dice| {
                let kmin = dice.between(0, 15_000);
                Marking {
                    kmin,
                    kmax: kmin + dice.one(&[0, 5_000, 20_000]),
                    pmax: dice.one(&[Marking::ALWAYS, 200_000]),
                    at: dice.one(&[MarkAt::Enqueue, MarkAt::Dequeue, MarkAt::Port]),
                    last_hop: dice.is(80),
                }
            });
            if class >= turns {
                let by = [RoundRobin::Packet, RoundRobin::Deficit(1_500)];
                queue.round_robin = Some(self.one(&by));
            }
            if lossless.has(class as u8) {
                queue.size = 1 << 40;
                return queue;
            }
            match self.between(0, 5) {
                0 if class > 0 && !lossless.has(0) => {
                    queue.trimming = Some(Trimming {
                        size: 64,
                        class: 0,
                        newest: self.is(50),
                        last_hop: self.is(50),
                    });
                }
                1 if ranks && class < turns => queue.discipline = QueueDiscipline::Pfabric,
                2 => {
                    queue.shaper = Some(Shaper {
                        rate: Rate::gbps(self.one(&[1, 8, 40])),
                        burst: self.between(4_100, 20_000) as u32,
                    });
                }
                _ => {}
            }
            queue
        };
        (0..classes).map(queue).collect()
    }

    fn credits(&mut self, classes: Classes) -> Cbfc {
        let credit_size = self.one(&[1, 64, 256]);
        // of the longest packet at least
        let credits = self.between(5_000, 40_000) as u32 / credit_size;
        Cbfc {
            classes,
            credit_size,
            overhead: self.between(0, 28) as i32 - 16,
            limit: match self.is(80) {
                true => CreditLimit::PerClass(credits),
                false => CreditLimit::PerPort(credits),
            },
            cf_min_timer: self.one(&[0, 800, 1_600]),
            cc_msg_timer: Duration::from_us(self.between(1, 20)),
            latency: Duration::from_ns(self.one(&[0, 20, 200, 1_000])),
        }
    }

    fn buffer(&mut self, lossless: Classes) -> Buffer {
        let alpha =
            |dice: &mut Dice| dice.one(&[Alpha::new(1, 8), Alpha::new(1, 1), Alpha::new(8, 1)]);
        let has_any = lossless != Classes::default();
        let by_credits = has_any && self.is(50);
        let cbfc = by_credits.then(|| self.credits(lossless));
        // 12 ports at most
        let reserved = cbfc.map_or(0, |cbfc| match cbfc.limit {
            CreditLimit::PerClass(credits) => 36 * u64::from(credits * cbfc.credit_size),
            CreditLimit::PerPort(credits) => 12 * u64::from(credits * cbfc.credit_size),
            _ => unreachable!(),
        });
        Buffer {
            alpha: self.some(50, alpha),
            cbfc,
            pfc: (has_any && !by_credits).then(|| Pfc {
                classes: lossless,
                xoff: match self.is(50) {
                    true => Xoff::Bytes(self.between(5_000, 40_000)),
                    false => Xoff::Free(alpha(self)),
                },
                xon_offset: self.between(0, 5_000),
            }),
            watermark: self.is(50),
            ..Buffer::new(reserved + self.one(&[20_000, 100_000, 1 << 39]))
        }
    }

    /// hosts at one switch that send to the first of them about as much as its link carries, and
    /// the us that this takes. the first may be behind another switch
    /// `make`, `input`: as for `network`
    fn port<S: Program<open_loop::Header>>(
        &mut self,
        make: impl FnOnce(&mut Dice, u64, u64, u64) -> S,
        input: Option<S::Input>,
    ) -> (Network<OpenLoop, (), S>, u64) {
        let (seed, classes) = (self.between(0, 1_000), self.between(1, 3));
        let switches = self.between(1, 2);
        let mut network = Network::with_program(seed, make(self, classes, switches, 0));
        // at 128, 3,200 and 12,800 Gb/s a byte takes no whole ps
        let gbps = self.one(&[10, 100, 128, 3_200, 12_800]);
        let mut link = self.cable(gbps);
        if self.is(50) {
            (link.preamble, link.ifg) = (0, 0);
        }
        let switches: Vec<SwitchId> = (0..switches)
            .map(|_| network.switch(Duration::from_ns(self.between(0, 600))))
            .collect();
        for (switch, input) in switches.iter().zip(input.iter().cycle()) {
            (network.program_input(Time::ZERO, *switch, input.clone())).unwrap();
        }
        let queues = |dice: &mut Dice| {
            let mut queues = dice.queues(classes, Classes::default(), false);
            for queue in &mut queues {
                queue.size = dice.between(4_000, 20_000);
            }
            queues
        };
        for others in switches.windows(2) {
            let queues = queues(self);
            (network.link(others[0], others[1], link, &queues)).unwrap();
        }
        let mut hosts = Vec::new();
        for _ in 0..self.between(3, 9) {
            let bytes = self.one(&[100, 500, 4_000]);
            let (bytes, class) = (self.between(bytes / 2, bytes), self.between(0, classes - 1));
            let host = OpenLoop::new(open_loop::Config {
                mss: bytes as u32 - 40,
                header_size: 40,
                class: class as u8,
                spray: false,
            });
            let queues = queues(self);
            let switch = match hosts.is_empty() {
                true => switches[0],
                false => switches[switches.len() - 1],
            };
            hosts.push((network.host(switch, link, (&queues, &queues), host, ())).unwrap());
        }
        let sizes: Vec<u64> = (0..self.between(5, 40))
            .map(|_| self.between(1, 9_000))
            .collect();
        // with headers
        let ns = sizes.iter().sum::<u64>() * 9 / gbps;
        let window = ns * self.between(50, 150) / 100 + 1;
        let mut starts: Vec<u64> = sizes.iter().map(|_| self.random.below(window)).collect();
        starts.sort_unstable();
        for (id, (start, size)) in (0..).zip(starts.into_iter().zip(sizes)) {
            let from = self.between(1, hosts.len() as u64 - 1);
            let (start, dst) = (Time::ZERO + Duration::from_ns(start), hosts[0]);
            let flow = Flow::new(dst, id, size);
            network.start(start, hosts[from as usize], flow).unwrap();
        }
        (network, window / 1_000 + 1)
    }

    /// switches with 3 hosts each, joined by cables and perhaps by a circuit switch, with
    /// flows, outages and changes of circuits
    /// `make`: the program, for as many classes, switches and circuit switches
    fn network<S: Program<open_loop::Header>>(
        &mut self,
        make: impl FnOnce(&mut Dice, u64, u64, u64) -> S,
        input: Option<S::Input>,
    ) -> Network<OpenLoop, (), S> {
        let seed = self.between(0, 1_000);
        self.is_aligned = Dice::new(seed, ALIGNED).is(30);
        let is_aligned = self.is_aligned;
        let stream = |what| Dice {
            is_aligned,
            ..Dice::new(seed, what)
        };
        let by = match S::READS_ENTROPY {
            true => &[Multipath::Ecmp, Multipath::RoundRobin][..],
            false => &[
                Multipath::Ecmp,
                Multipath::SourceRouting,
                Multipath::RoundRobin,
            ],
        };
        let (by, is_cut_through) = (self.one(by), self.is(20));
        let (classes, ranks) = (self.between(1, 3), by != Multipath::SourceRouting);
        let has_circuits = self.is(30);
        let lossless = match !has_circuits && self.is(30) {
            true => self.between(1, (1 << classes) - 1),
            false => 0,
        };
        let shares = lossless != 0 || self.is(50);
        let lossless: Vec<u8> = (0..32).filter(|class| lossless >> class & 1 != 0).collect();
        let lossless = Classes::of(&lossless);
        let (count, latency) = (self.between(2, 4), self.between(0, 600));
        let latency = match is_aligned {
            true => Duration::from_ps(latency / 200 * SLOT),
            false => Duration::from_ns(latency),
        };
        let mut network =
            Network::with_program(seed, make(self, classes, count, has_circuits.into()));
        network.multipath(by);
        if is_cut_through {
            network.cut_through(64);
        }
        if shares {
            network.buffer(self.buffer(lossless));
        }

        let switches: Vec<SwitchId> = (0..count).map(|_| network.switch(latency)).collect();
        for (switch, input) in switches.iter().zip(input.iter().cycle()) {
            (network.program_input(Time::ZERO, *switch, input.clone())).unwrap();
        }
        let ocs = has_circuits.then(|| {
            let ocs = network.ocs(Duration::from_ns(self.between(0, 2_000)));
            for switch in &switches {
                let (cable, queues) = (self.cable(100), self.queues(classes, lossless, ranks));
                (network.fiber(*switch, ocs, cable, &queues, Duration::ZERO)).unwrap();
            }
            if self.is(70) {
                let packets = self.one(&[WhileDown::Hold, WhileDown::Drop]);
                network.detect_loss_of_signal(ocs, packets).unwrap();
            }
            network.connect(ocs, 0, 1).unwrap();
            ocs
        });
        for (at, switch) in switches.iter().enumerate().skip(1) {
            for _ in 0..self.between(1, 2) {
                let (to, link) = (self.one(&switches[..at]), self.link());
                let queues = self.queues(classes, lossless, ranks);
                network.link(*switch, to, link, &queues).unwrap();
            }
        }
        let mut hosts = Vec::new();
        for switch in &switches {
            for _ in 0..3 {
                let (bytes, class) = (self.between(200, 4_000), self.between(0, classes - 1));
                let bytes = if is_aligned { 1_000 } else { bytes };
                let host = OpenLoop::new(open_loop::Config {
                    mss: bytes as u32 - 64,
                    header_size: 64,
                    class: class as u8,
                    spray: self.is(50),
                });
                let queues = [(); 2].map(|()| self.queues(classes, lossless, ranks));
                let queues = (&queues[0][..], &queues[1][..]);
                hosts.push((network.host(*switch, self.link(), queues, host, ())).unwrap());
            }
        }
        // some hosts are on the circuit switch as well, and some flows go that way
        let dice = &mut stream(FIBERS);
        let mut fibers: Vec<Option<u32>> = vec![None; hosts.len()];
        if let Some(ocs) = ocs.filter(|_| dice.is(50)) {
            for (host, fiber) in hosts.iter().zip(&mut fibers) {
                *fiber = dice.some(40, |dice| {
                    let (cable, queues) = (dice.cable(100), dice.queues(classes, lossless, ranks));
                    let lock = Duration::from_ns(dice.between(0, 100));
                    (network.fiber(*host, ocs, cable, &queues, lock)).unwrap()
                });
            }
            let ports: Vec<u32> = (0..count as u32)
                .chain(fibers.iter().copied().flatten())
                .collect();
            for _ in 0..dice.between(1, 6) {
                let (a, b) = (dice.one(&ports), dice.one(&ports));
                if a != b {
                    network.reconfigure(dice.time(60), ocs, a, Some(b)).unwrap();
                }
            }
        }

        let mut starts: Vec<Time> = (0..self.between(10, 60)).map(|_| self.time(40)).collect();
        starts.sort_unstable();
        for (id, start) in (0..).zip(starts) {
            let (from, to) = (
                self.between(0, 3 * count - 1),
                self.between(1, 3 * count - 1),
            );
            let (from, to) = (from as usize, ((from + to) % (3 * count)) as usize);
            let size = match self.between(1, 60_000) {
                size if is_aligned => (1 + size / 1_000) * (1_000 - 64),
                size => size,
            };
            let mut flow = Flow::new(hosts[to], id, size);
            if fibers[from].is_some() && fibers[to].is_some() && dice.is(50) {
                flow.port = Some(1);
            }
            network.start(start, hosts[from], flow).unwrap();
        }
        for _ in 0..self.between(0, 4) {
            let (switch, time, until) = (self.one(&switches), self.time(60), self.time(90));
            let port = PortId::from((switch, self.between(0, 3) as u32));
            let packets = self.one(&[WhileDown::Hold, WhileDown::Drop]);
            // some name a port of a circuit switch, or are over before they begin
            let _ = match self.between(0, 2) {
                0 => network.link_down(time, port, until),
                1 => network.switch_down(time, switch, until),
                _ => network.tx_down(time, port, until, packets),
            };
        }
        for ocs in ocs.iter().cycle().take(self.between(0, 4) as usize) {
            let to = self.some(70, |dice| dice.between(1, count - 1) as u32);
            network.reconfigure(self.time(80), *ocs, 0, to).unwrap();
        }
        // some switches hear that a cable is down, each at a time of its own, if it is or not
        let dice = &mut stream(REROUTES);
        let changes = dice.some(40, |dice| dice.between(1, 3));
        for _ in 0..changes.unwrap_or(0) {
            let mut links = LinkState::default();
            links = match dice.is(80) {
                true => links.link_down((dice.one(&switches), dice.between(0, 3) as u32)),
                false => links.switch_down(dice.one(&switches)),
            };
            if let (Some(ocs), true) = (ocs, dice.is(50)) {
                links = links.connected(ocs, 0, dice.between(1, count - 1) as u32);
            }
            // there may be no such port
            for routes in network.routes(&links).into_iter().flatten() {
                if dice.is(70) {
                    let (time, switch) = (dice.time(80), routes.switch());
                    network.reroute(time, switch, routes).unwrap();
                }
            }
        }
        // some cables get slower, and perhaps faster again
        let dice = &mut stream(SPEEDS);
        let changes = dice.some(40, |dice| dice.between(1, 6));
        for _ in 0..changes.unwrap_or(0) {
            let port = match dice.is(50) {
                true => PortId::from((dice.one(&switches), dice.between(0, 6) as u32)),
                false => PortId::from((dice.one(&hosts), 0)),
            };
            // there may be no such port, or a fiber
            if let Ok(made) = network.link_from(port).map(|link| link.speed.time(8)) {
                let speeds = [10, 25, 50, 100, 200, 400, 800, 3_200].map(Speed::gbps);
                let speeds = speeds.into_iter().filter(|speed| speed.time(8) >= made);
                let speed = dice.one(&speeds.collect::<Vec<_>>());
                let _ = network.link_speed(dice.time(60), port, speed);
            }
        }
        // some ports are late to notice a cut, and some lose packets that nobody misses
        let dice = &mut stream(FAULTS);
        if dice.is(40) {
            network.detection_time(Duration::from_ns(dice.between(0, 5_000)));
        }
        let faults = dice.some(40, |dice| dice.between(1, 4));
        for _ in 0..faults.unwrap_or(0) {
            let switch = dice.one(&switches);
            let port = match dice.is(50) {
                true => PortId::from((switch, dice.between(0, 3) as u32)),
                false => PortId::from((dice.one(&hosts), 0)),
            };
            let share = |dice: &mut Dice| dice.some(30, |dice| dice.between(0, 1 << 31) as u32);
            let packets = Match {
                src: dice.some(30, |dice| dice.one(&switches)),
                dst: dice.some(30, |dice| dice.one(&switches)),
                pairs: share(dice).unwrap_or(u32::MAX),
                flows: share(dice).unwrap_or(u32::MAX),
                ..Match::ALL
            };
            let model = match dice.is(50) {
                true => dice.every(1, 5),
                false => LossModel::Bernoulli(dice.between(0, 1 << 31) as u32),
            };
            let (time, until) = (dice.time(60), dice.time(90));
            let loss = PacketLoss { packets, model };
            // there may be no such port
            let _ = match dice.is(70) {
                true => network.tx_loss(time, port, until, loss),
                false => network.switch_loss(time, switch, until, loss),
            };
        }
        network
    }
}

/// packets lost, marked and paused of all ports
fn fares_the_same<S>(network: Network<OpenLoop, (), S>, dice: &mut Dice, us: u64) -> [u64; 3]
where
    S: Program<open_loop::Header>,
    S::Record: Clone + PartialEq + Debug,
    OpenLoop: MessageHandler<S::Message>,
{
    let (inputs, _) = network.build().unwrap();
    let mut run = Both::on(inputs, &[1, 2]);
    let step = Duration::from_ns(dice.between(us * 30, us * 300));
    let mut stop = Time::ZERO;
    while run.next_event().is_some() {
        stop = match stop < Time::ZERO + Duration::from_us(us) {
            true => stop + step,
            false => Time::MAX,
        };
        run.run(stop, &mut Vec::new()).unwrap();
        run.each(|node| {
            let ports = node.ports().map(|port| {
                let queued = [0, 1, 2].map(|class| port.class_queue_length(class));
                (port.counters(), queued)
            });
            let peak = node.switch().and_then(|switch| switch.buffer_watermark());
            (ports.collect::<Vec<_>>(), peak)
        });
    }
    let ports = run.nodes().flat_map(|node| node.ports());
    let counts = ports.map(|port| {
        let counters = port.counters();
        let lost = counters.dropped + counters.trimmed;
        [lost, counters.marked, counters.pauses]
    });
    counts.fold([0; 3], |all, port| [0, 1, 2].map(|at| all[at] + port[at]))
}

#[test]
fn any_network_fares_the_same_in_both_orders() {
    let mut counts = [0; 3];
    // the last have found something that others had not
    for seed in (0..300).chain([1_067, 1_226, 7_779]) {
        println!("seed {seed}");
        let dice = &mut Dice::new(seed, 0);
        let network = dice.network(|_, _, _, _| (), None);
        let ran = fares_the_same(network, dice, 100);
        counts = [0, 1, 2].map(|at| counts[at] + ran[at]);
    }
    let [lost, marked, paused] = counts;
    assert!(
        lost > 10_000 && marked > 1_000 && paused > 100,
        "{counts:?}"
    );
}

/// a program does what is its own in order, and each port follows by itself
#[test]
fn any_program_fares_the_same_in_both_orders() {
    let mut counts = [0; 3];
    for seed in (0..300).chain([1_776, 7_615]) {
        println!("seed {seed}");
        let dice = &mut Dice::new(seed, 2);
        let ran = match dice.between(0, 5) {
            0 => {
                let network = dice.network(Anything::<false, false>::draw, Some(()));
                fares_the_same(network, dice, 100)
            }
            1 => {
                let network = dice.network(Anything::<false, true>::draw, Some(()));
                fares_the_same(network, dice, 100)
            }
            2 | 3 => {
                let network = dice.network(Anything::<true, false>::draw, Some(()));
                fares_the_same(network, dice, 100)
            }
            _ => {
                let network = dice.network(Anything::<true, true>::draw, Some(()));
                fares_the_same(network, dice, 100)
            }
        };
        counts = [0, 1, 2].map(|at| counts[at] + ran[at]);
    }
    let [lost, marked, paused] = counts;
    assert!(
        lost > 10_000 && marked > 1_000 && paused > 100,
        "{counts:?}"
    );
}

/// so does a traffic manager, whatever program it is behind
#[test]
fn any_traffic_manager_fares_the_same_in_both_orders() {
    let mut counts = [0; 3];
    for seed in (0..300).chain([537, 24_101_937]) {
        println!("seed {seed}");
        let dice = &mut Dice::new(seed, 3);
        let ran = match dice.between(0, 2) {
            0 => {
                let network = dice.network(
                    |dice, classes, _, _| Managed::new((), Meddler::<false>::draw(dice, classes)),
                    None,
                );
                fares_the_same(network, dice, 100)
            }
            1 => {
                let make = |dice: &mut Dice, classes, switches, circuits| {
                    let program = Anything::<true, true>::draw(dice, classes, switches, circuits);
                    Managed::new(program, Meddler::<false>::draw(dice, classes))
                };
                fares_the_same(dice.network(make, Some(())), dice, 100)
            }
            _ => {
                let make = |dice: &mut Dice, classes, switches, circuits| {
                    let program = Anything::<true, false>::draw(dice, classes, switches, circuits);
                    Managed::new(program, Meddler::<true>::draw(dice, classes))
                };
                fares_the_same(dice.network(make, Some(())), dice, 100)
            }
        };
        counts = [0, 1, 2].map(|at| counts[at] + ran[at]);
    }
    let [lost, marked, paused] = counts;
    assert!(
        lost > 10_000 && marked > 1_000 && paused > 100,
        "{counts:?}"
    );
}

#[test]
fn any_port_fares_the_same_in_both_orders() {
    let mut counts = [0; 3];
    for seed in 0..400 {
        println!("seed {seed}");
        let dice = &mut Dice::new(seed, 1);
        let ran = match dice.between(0, 3) {
            0 | 1 => {
                let (network, us) = dice.port(|_, _, _, _| (), None);
                fares_the_same(network, dice, us)
            }
            2 => {
                let (network, us) = dice.port(Anything::<false, true>::draw, Some(()));
                fares_the_same(network, dice, us)
            }
            _ => {
                let (network, us) = dice.port(Anything::<true, true>::draw, Some(()));
                fares_the_same(network, dice, us)
            }
        };
        counts = [0, 1, 2].map(|at| counts[at] + ran[at]);
    }
    let [lost, marked, _] = counts;
    assert!(lost > 10_000 && marked > 10_000, "{counts:?}");
}
