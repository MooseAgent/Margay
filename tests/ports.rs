//! hosts with ports in several networks, and on optical circuit switches

mod common;

use common::Both;
use margay::kernel::{Duration, NodeId, Time};
use margay::model::paths::{Spray, Spraying};
use margay::model::presets::ieee_802_3dj_2026::ethernet;
use margay::model::presets::{csg_htsim_841d9e7, hpcc_2019, mrc_2026, uet_htsim_65ea315};
use margay::model::roce::FixedRate;
use margay::model::tcp::{self, Algorithm};
use margay::model::uet::Nscc;
use margay::model::{
    Address, Application, Device, DeviceId, Flow, Forwarding, Homa, Host, HostId, Link, LinkState,
    Loss, LossReason, MessageHandler, Mptcp, Ndp, Network, NetworkError, NodeMap, OcsId, OpenLoop,
    PerPort, Program, Queue, Random, Rate, ReceivedFlow, Record, Roce, Source, SwitchId, Tcp,
    Transport, Uet, WhileDown, homa, open_loop,
};
use std::collections::BTreeSet;
use std::convert::Infallible;
use std::fmt::Debug;
use std::sync::Arc;

/// 800 Gb/s, 2 m
const LINK: Link = ethernet(800, Duration::from_ns(10));
const LATENCY: Duration = Duration::from_ns(250);
const PAYLOAD: u64 = 936;
const OPEN_LOOP: open_loop::Config = open_loop::Config {
    mss: PAYLOAD as u32,
    header_size: 64,
    class: 0,
    spray: false,
};
const ROOMY: [Queue; 3] = [Queue::new(1 << 40); 3];

/// serialization delay of `bytes`, and a cable
fn link(bytes: u64) -> Duration {
    Duration::from_ps(10 * (8 + bytes)) + LINK.delay
}

fn ns(ns: u64) -> Time {
    Time::ZERO + Duration::from_ns(ns)
}

/// starts flows, and writes down what it hears
#[derive(Clone)]
struct Listener;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Heard {
    Flow(HostId, u32),
    /// a link, and whether it is up
    Link(u32, bool),
}

impl<M> Application<M> for Listener {
    type Timer = Infallible;
    type Input = Flow;
    type Record = Heard;

    fn input<H: Host<Listener, M>>(&mut self, flow: Flow, host: &mut H) {
        host.start(flow);
    }

    fn timer<H: Host<Listener, M>>(&mut self, timer: Infallible, _: &mut H) {
        match timer {}
    }

    fn received<H: Host<Listener, M>>(&mut self, flow: ReceivedFlow, host: &mut H) {
        host.record(|| Heard::Flow(flow.src, flow.id));
    }

    fn link_changed<H: Host<Listener, M>>(&mut self, port: u32, host: &mut H) {
        let is_up = host.is_up(port);
        host.record(|| Heard::Link(port, is_up));
    }
}

type MessageOf<T, S> = <S as Program<<T as Transport>::Header>>::Message;
type RecordOf<T, A, S> = Record<
    <T as Transport>::Record,
    <A as Application<MessageOf<T, S>>>::Record,
    <S as Program<<T as Transport>::Header>>::Record,
>;
type Ran<T, A, S> = (
    Both<Device<T, A, S>>,
    NodeMap,
    Vec<(Time, NodeId, RecordOf<T, A, S>)>,
);

fn run<T, A, S>(network: Network<T, A, S>) -> Ran<T, A, S>
where
    T: Transport<Record: Clone + Send + PartialEq + Debug> + Clone,
    T: MessageHandler<<S as Program<<T as Transport>::Header>>::Message>,
    A: Application<<S as Program<<T as Transport>::Header>>::Message> + Clone + Send,
    A::Timer: Send,
    A::Input: Send,
    A::Record: Clone + Send + PartialEq + Debug,
    S: Program<<T as Transport>::Header, Record: Clone + PartialEq + Debug>,
{
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    let mut trace = Vec::new();
    run.run(Time::MAX, &mut trace).unwrap();
    (run, nodes, trace)
}

/// two networks of a switch each. by host and port, in which of them it is
const IN: [&[usize]; 4] = [&[0, 1], &[1, 0], &[1], &[0, 0, 1]];

/// hosts of these transports, by their numbers of ports
fn hosts_of<T: Transport>(transport: impl Fn(u32) -> T) -> (Network<T, Listener>, Vec<HostId>) {
    let mut network = Network::new(1);
    let switches = [(); 2].map(|()| network.switch(LATENCY));
    let hosts = (0..).zip(IN).map(|(number, ports)| {
        let host = network.unattached_host(transport(number), Listener);
        for port in ports {
            let queues = (&ROOMY[..], &ROOMY[..]);
            (network.attach(host, switches[*port], LINK, queues)).unwrap();
        }
        host
    });
    let hosts = hosts.collect();
    (network, hosts)
}

/// two flows from each host to each that has a port in one of its networks
fn all_arrive<T>(name: &str, transport: impl Fn(u32) -> T)
where
    T: MessageHandler<Infallible> + Clone,
    T::Record: Clone + Send + PartialEq + Debug,
{
    let (mut network, hosts) = hosts_of(transport);
    let mut expected = BTreeSet::new();
    let mut id = 0;
    for (from, own) in hosts.iter().zip(IN) {
        for (to, ports) in hosts.iter().zip(IN) {
            for _ in 0..2 {
                if from != to && own.iter().any(|port| ports.contains(port)) {
                    let flow = Flow::new(*to, id, 20_000);
                    network.start(Time::ZERO, *from, flow).unwrap();
                    expected.insert((*to, Heard::Flow(*from, id)));
                    id += 1;
                }
            }
        }
    }
    let (_, nodes, trace) = run(network);
    let mut arrived = BTreeSet::new();
    for (_, node, record) in trace {
        match record {
            Record::App(heard) => {
                let host = nodes.hosts.iter().position(|host| *host == node).unwrap();
                arrived.insert((hosts[host], heard));
            }
            Record::Loss(loss) => panic!("{name}: {loss:?}"),
            _ => {}
        }
    }
    assert_eq!(arrived, expected, "{name}");
}

fn roce(_: u32) -> Roce<FixedRate> {
    let line = Rate::of(LINK.speed);
    Roce::new(hpcc_2019::roce(48, 60, false, false), FixedRate(line))
}

fn uet(number: u32) -> Uet {
    let config = uet_htsim_65ea315::uet(LINK.speed, 1 << 30);
    let rtt = Duration::from_us(2);
    let control = Nscc::new(uet_htsim_65ea315::nscc(LINK.speed, rtt, false));
    let random = Random::new(1, number, 0);
    let spray = Spray::new(uet_htsim_65ea315::SPRAYING, 64, random);
    Uet::new(config, control, spray)
}

/// whatever number a port has at the other host, flows find the way there and back
#[test]
fn a_host_is_reached_at_the_port_it_has_in_a_network() {
    let random = |number| Random::new(1, number, 0);
    let ports = |number: u32| IN[number as usize].iter();
    let ndp = |number| Ndp::new(csg_htsim_841d9e7::ndp(LINK.speed), random(number));
    let config = tcp::Config::new(Duration::from_ms(5));
    let tcp = |_| Tcp::new(config, Algorithm::RENO);
    let mptcp = tcp::mptcp::Config::new(config, 3);
    let homa = homa::Config {
        mss: 1_000,
        header_size: 64,
        control_size: 64,
        unscheduled_bytes: 100_000,
        rtt_bytes: 100_000,
        cutoffs: Arc::from([]),
        by_bytes_left: false,
        scheduled_classes: 2,
        resend_timeout: None,
    };
    all_arrive("open loop", |_| OpenLoop::new(OPEN_LOOP));
    all_arrive("RoCEv2", roce);
    all_arrive("Ultra Ethernet", uet);
    all_arrive("MPTCP", |_| Mptcp::new(mptcp, Algorithm::RENO));
    all_arrive("RoCEv2 for each port", |number| {
        PerPort::new(ports(number).map(|_| roce(number)))
    });
    all_arrive("Ultra Ethernet for each port", |number| {
        PerPort::new(ports(number).map(|_| uet(number)))
    });
    all_arrive("TCP for each port", |number| {
        PerPort::new(ports(number).map(|_| tcp(number)))
    });
    all_arrive("NDP for each port", |number| {
        PerPort::new(ports(number).map(|_| ndp(number)))
    });
    all_arrive("Homa for each port", |number| {
        PerPort::new(ports(number).map(|_| Homa::new(homa.clone())))
    });
}

/// a transport says how many ports of its host it can use
#[test]
fn a_host_with_more_ports_than_its_transport_can_use_is_refused() {
    fn built<T: Transport>(transport: T, ports: u32) -> Result<(), NetworkError> {
        let mut network = Network::<T>::new(1);
        let switch = network.switch(Duration::ZERO);
        let host = network.unattached_host(transport, ());
        for _ in 0..ports {
            network
                .attach(host, switch, LINK, (&ROOMY, &ROOMY))
                .unwrap();
        }
        network.build().map(|_| ())
    }
    let refused = Err(NetworkError::TooManyPorts(HostId(0)));
    assert_eq!(built(uet(0), 16), Ok(()));
    assert_eq!(built(uet(0), 17), refused);
    assert_eq!(built(OpenLoop::new(OPEN_LOOP), 64), Ok(()));
    assert_eq!(built(OpenLoop::new(OPEN_LOOP), 65), refused);
    assert_eq!(built(roce(0), 65), Ok(()));
    for count in [0, 1, 2] {
        let each = || PerPort::new((0..count).map(roce));
        assert_eq!(built(each(), count + 1), refused);
        assert!(count == 0 || built(each(), count) == Ok(()));
    }
}

/// a transport that knows port 0 alone would not hear what comes to another
#[test]
fn a_transport_of_one_port_is_refused_where_a_flow_comes_to_another() {
    let tcp = |_| Tcp::new(tcp::Config::new(Duration::from_ms(5)), Algorithm::RENO);
    let (network, hosts) = hosts_of(tcp);
    let refused = network.build().map(|_| ());
    assert_eq!(refused, Err(NetworkError::Ports(hosts[1], hosts[0])));
    let mut network = Network::<Tcp<Algorithm>>::new(1);
    let host = network.unattached_host(tcp(0), ());
    let refused = network.build().map(|_| ());
    assert_eq!(refused, Err(NetworkError::Unattached(host)));
}

/// two hosts with two ports each, in two networks. a flow leaves at the port that it names, and
/// what answers it comes there
#[test]
fn a_flow_names_its_port() {
    fn sent<T>(transport: impl Fn() -> T, port: u32) -> [[u64; 2]; 2]
    where
        T: MessageHandler<Infallible> + Clone,
        T::Record: Clone + Send + PartialEq + Debug,
    {
        let mut network = Network::<T>::new(1);
        let switches = [(); 2].map(|()| network.switch(LATENCY));
        let hosts = [(); 2].map(|()| {
            let host = network.unattached_host(transport(), ());
            for switch in switches {
                (network.attach(host, switch, LINK, (&ROOMY, &ROOMY))).unwrap();
            }
            host
        });
        for id in 0..4 {
            let port = Some(port);
            let flow = Flow {
                port,
                ..Flow::new(hosts[1], id, 10_000)
            };
            network.start(Time::ZERO, hosts[0], flow).unwrap();
        }
        let (run, nodes, _) = run(network);
        [0, 1].map(|host| {
            let host = run.node(nodes.hosts[host]).host().unwrap();
            assert_eq!(host.unfinished_flows(), 0);
            [0, 1].map(|port| host.port(port).counters().packets)
        })
    }
    let line = Rate::of(LINK.speed);
    let roce = || Roce::new(hpcc_2019::roce(48, 60, false, false), FixedRate(line));
    let tcp = || Tcp::new(tcp::Config::new(Duration::from_ms(5)), Algorithm::RENO);
    for port in [0, 1] {
        let (here, other) = (port as usize, 1 - port as usize);
        let counts = [
            sent(|| OpenLoop::new(OPEN_LOOP), port),
            sent(roce, port),
            sent(|| PerPort::new([(); 2].map(|()| tcp())), port),
        ];
        for (counts, answers) in counts.into_iter().zip([false, true, true]) {
            assert!(counts[0][here] > 25, "{counts:?}");
            assert_eq!(counts[1][here] > 0, answers, "{counts:?}");
            assert_eq!([counts[0][other], counts[1][other]], [0; 2], "{counts:?}");
        }
    }
}

/// the port of the receiver in one network goes down. the sender hears of it by the receiver's
/// number for that port, and leaves that network alone whatever its own number is
#[test]
fn a_sender_knows_which_of_its_ports_the_receiver_means() {
    let sent = |order: [usize; 2]| {
        let mut network = Network::<Uet>::new(1);
        let switches = [(); 2].map(|()| network.switch(LATENCY));
        let rtt = Duration::from_us(3);
        let control = Nscc::new(mrc_2026::nscc(2, LINK.speed, rtt));
        let hosts = [[0, 1], order].map(|order| {
            let spray = Spray::new(Spraying::Oblivious, 64, Random::new(1, 0, 0));
            let uet = Uet::new(mrc_2026::mrc(rtt), control.clone(), spray);
            let host = network.unattached_host(uet, ());
            for place in order {
                (network.attach(host, switches[place], LINK, (&ROOMY, &ROOMY))).unwrap();
            }
            host
        });
        let down = order.iter().position(|place| *place == 1).unwrap() as u32;
        let port = (hosts[1], down);
        (network.tx_down(ns(100_000), port, Time::MAX, WhileDown::Drop)).unwrap();
        let flow = Flow::new(hosts[1], 0, 100_000_000);
        network.start(Time::ZERO, hosts[0], flow).unwrap();
        let (run, nodes, _) = run(network);
        let host = run.node(nodes.hosts[0]).host().unwrap();
        assert_eq!(host.unfinished_flows(), 0);
        [0, 1].map(|port| host.port(port).counters().bytes)
    };
    let (alike, swapped) = (sent([0, 1]), sent([1, 0]));
    // 100 us at the rate of a port are 10 MB, and a tenth of the flow
    for [stays, leaves] in [alike, swapped] {
        assert!(
            (8_000_000..13_000_000).contains(&leaves),
            "{stays} {leaves}"
        );
        assert!(stays > 85_000_000, "{stays} {leaves}");
    }
}

/// hosts on one circuit switch, which takes 1 us to make a circuit
fn on_circuits<S: Program<open_loop::Header>>(
    count: u32,
    program: S,
    lock: Duration,
) -> (Network<OpenLoop, Listener, S>, OcsId, Vec<HostId>)
where
    Listener: Application<S::Message, Input = Flow>,
{
    let mut network = Network::with_program(1, program);
    let ocs = network.ocs(Duration::from_us(1));
    let hosts = (0..count).map(|number| {
        let host = network.unattached_host(OpenLoop::new(OPEN_LOOP), Listener);
        let port = network.fiber(host, ocs, LINK, &ROOMY, lock).unwrap();
        assert_eq!(port, number);
        host
    });
    let hosts = hosts.collect();
    (network, ocs, hosts)
}

/// 0 and 1 are connected, and at 5 us 0 goes to 2. a packet passes the circuit switch as light
/// does, and at the wrong host it goes no further
#[test]
fn hosts_send_over_circuits() {
    let (mut network, ocs, hosts) = on_circuits(3, (), Duration::ZERO);
    network.connect(ocs, 0, 1).unwrap();
    network.reconfigure(ns(5_000), ocs, 0, Some(2)).unwrap();
    // to whom, and when
    let flows = [(1, 0), (2, 2_000), (2, 5_500), (2, 6_000), (1, 7_000)];
    for (id, (to, at)) in (0..).zip(flows) {
        let flow = Flow::new(hosts[to], id, PAYLOAD);
        network.start(ns(at), hosts[0], flow).unwrap();
    }
    network
        .start(ns(8_000), hosts[2], Flow::new(hosts[0], 9, PAYLOAD))
        .unwrap();
    let (_, nodes, trace) = run(network);
    /// what became of a packet: arrived with this number, or lost on its way to this host
    #[derive(PartialEq, Debug)]
    enum End {
        Arrived(u32),
        Astray(HostId),
        Dark(HostId),
    }
    let to = |dst| nodes.directory.host(dst).unwrap();
    let ends = trace.into_iter().filter_map(|(time, node, record)| {
        let end = match record {
            Record::App(Heard::Flow(_, id)) => End::Arrived(id),
            Record::Loss(Loss {
                reason: LossReason::Unroutable,
                dst,
                ..
            }) => End::Astray(to(dst)),
            Record::Loss(Loss {
                reason: LossReason::NoCircuit,
                dst,
                ..
            }) => End::Dark(to(dst)),
            _ => return None,
        };
        Some((time, node, end))
    });
    let (half, all) = (link(1_000), link(1_000) + LINK.delay);
    let [zero, one, two] = nodes.hosts[..] else {
        panic!("three hosts");
    };
    let expected = [
        (ns(0) + all, one, End::Arrived(0)),
        (ns(2_000) + all, one, End::Astray(hosts[2])),
        (ns(5_500) + half, nodes.ocs[0], End::Dark(hosts[2])),
        (ns(6_000) + all, two, End::Arrived(3)),
        (ns(7_000) + all, two, End::Astray(hosts[1])),
        (ns(8_000) + all, zero, End::Arrived(9)),
    ];
    assert_eq!(ends.collect::<Vec<_>>(), expected);
}

/// each host has 2 fibers on a circuit switch, and the second leads to the first of the next host.
/// data goes around this ring, and what answers it comes back over the same circuits
#[test]
fn hosts_form_a_ring_of_circuits() {
    let mut network = Network::new(1);
    let ocs = network.ocs(Duration::ZERO);
    let hosts = [(); 3].map(|()| {
        let tcp = || Tcp::new(tcp::Config::new(Duration::from_ms(5)), Algorithm::RENO);
        let host = network.unattached_host(PerPort::new([tcp(), tcp()]), Listener);
        for _ in 0..2 {
            (network.fiber(host, ocs, LINK, &ROOMY, Duration::ZERO)).unwrap();
        }
        host
    });
    for host in 0..3 {
        let next = (host + 1) % 3;
        network.connect(ocs, 2 * host + 1, 2 * next).unwrap();
        let (to, port) = (hosts[next as usize], Some(1));
        let flow = Flow::new(to, 0, 20_000);
        (network.start(Time::ZERO, hosts[host as usize], Flow { port, ..flow })).unwrap();
    }
    let (run, nodes, trace) = run(network);
    let mut heard: Vec<_> = trace
        .into_iter()
        .filter_map(|(time, node, record)| match record {
            Record::App(heard) => Some((time, node, heard)),
            Record::Loss(loss) => panic!("{loss:?}"),
            _ => None,
        })
        .collect();
    heard.sort();
    let at = heard[0].0;
    let flows = [2, 0, 1].map(|from| Heard::Flow(hosts[from], 0));
    let expected = (nodes.hosts.iter().zip(flows)).map(|(node, flow)| (at, *node, flow));
    assert_eq!(heard, expected.collect::<Vec<_>>());
    for host in &nodes.hosts {
        let host = run.node(*host).host().unwrap();
        assert_eq!(host.unfinished_flows(), 0);
        let bytes = [0, 1].map(|port| host.port(port).counters().bytes);
        assert!(bytes[0] < 2_000 && bytes[1] > 20_000, "{bytes:?}");
    }
}

/// loss of signal is detected. a circuit made at 5 us is lit at 6 us, and up once both receivers
/// have locked, 500 ns later. a host hears so as light would tell it, and holds a packet that it is
/// given meanwhile
#[test]
fn a_host_holds_its_packets_while_its_circuit_is_dark() {
    let lock = Duration::from_ns(500);
    let (mut network, ocs, hosts) = on_circuits(4, (), lock);
    network.detect_loss_of_signal(ocs, WhileDown::Hold).unwrap();
    network.connect(ocs, 0, 1).unwrap();
    network.reconfigure(ns(5_000), ocs, 0, Some(2)).unwrap();
    let flow = Flow::new(hosts[2], 0, PAYLOAD);
    network.start(ns(5_500), hosts[0], flow).unwrap();
    let (_, nodes, trace) = run(network);
    let mut heard: Vec<_> = trace
        .into_iter()
        .filter_map(|(time, node, record)| {
            let host = nodes.hosts.iter().position(|host| *host == node);
            match record {
                Record::App(heard) => Some((time, host.unwrap(), heard)),
                Record::Transport(_) => None,
                record => panic!("{record:?}"),
            }
        })
        .collect();
    heard.sort();
    let (down, up) = (
        |_: u32| Heard::Link(0, false),
        |_: u32| Heard::Link(0, true),
    );
    let expected = [
        (ns(0), 2, down(0)),
        (ns(0), 3, down(0)),
        (ns(5_010), 0, down(0)),
        (ns(5_010), 1, down(0)),
        (ns(5_010), 2, down(0)),
        (ns(6_510), 0, up(0)),
        (ns(6_510), 2, up(0)),
        (
            ns(6_510) + link(1_000) + LINK.delay,
            2,
            Heard::Flow(hosts[0], 0),
        ),
    ];
    assert_eq!(heard, expected);
}

/// of outages that overlap the last says when the link is up
#[test]
fn a_host_hears_of_outages() {
    let mut network = Network::<OpenLoop, Listener>::new(1);
    let switch = network.switch(LATENCY);
    let transport = OpenLoop::new(OPEN_LOOP);
    let host = network.host(switch, LINK, (&ROOMY, &ROOMY), transport, Listener);
    let port = (host.unwrap(), 0);
    let us = |us: u64| ns(1_000 * us);
    for (from, until) in [(20, 50), (30, 60), (70, 90), (80, 80)] {
        (network.tx_down(us(from), port, us(until), WhileDown::Hold)).unwrap();
    }
    let (_, _, trace) = run(network);
    let heard = trace.iter().map(|(time, _, record)| match record {
        Record::App(Heard::Link(0, is_up)) => (*time, *is_up),
        _ => panic!("{record:?}"),
    });
    let expected = [
        (20, false),
        (30, false),
        (60, true),
        (70, false),
        (80, true),
    ];
    let expected = expected.map(|(at, is_up)| (us(at), is_up));
    assert_eq!(heard.collect::<Vec<_>>(), expected);
}

/// wants a circuit to this host
#[derive(Clone, Hash)]
struct Want(HostId);

impl MessageHandler<Want> for OpenLoop {}

/// asks the controller for a circuit to the receiver of a flow, and starts the flow once it is there.
/// the controller gives it one
#[derive(Clone)]
struct Asks {
    controller: HostId,
    ocs: OcsId,
    flow: Option<Flow>,
}

impl Application<Want> for Asks {
    type Timer = Infallible;
    type Input = Flow;
    type Record = Heard;

    fn input<H: Host<Asks, Want>>(&mut self, flow: Flow, host: &mut H) {
        self.flow = Some(flow);
        host.send_message(self.controller, 0, 100, Want(flow.dst));
    }

    fn timer<H: Host<Asks, Want>>(&mut self, timer: Infallible, _: &mut H) {
        match timer {}
    }

    fn message<H: Host<Asks, Want>>(&mut self, from: Source, Want(to): Want, host: &mut H) {
        let DeviceId::Host(from) = from.device else {
            panic!("{from:?}");
        };
        // host `n` is at port `n`
        host.connect(self.ocs, [(from.0, Some(to.0))].into());
    }

    fn link_changed<H: Host<Asks, Want>>(&mut self, port: u32, host: &mut H) {
        assert_eq!(port, 1);
        if host.is_up(port)
            && let Some(flow) = self.flow.take()
        {
            let port = Some(port);
            host.start(Flow { port, ..flow });
        }
    }

    fn received<H: Host<Asks, Want>>(&mut self, flow: ReceivedFlow, host: &mut H) {
        host.record(|| Heard::Flow(flow.src, flow.id));
    }
}

/// port 0 of every host is at a packet switch, and port 1 on a circuit switch that is managed from
/// there. the controller is another host at the packet switch. the time until the flow has arrived is
/// that of the message, the command, the circuit and the flow
#[test]
fn a_host_asks_a_controller_for_a_circuit() {
    let (hosts, lock) = (3, Duration::from_ns(500));
    let mut network = Network::with_program(1, Forwarding::<Want>::new());
    let switch = network.switch(LATENCY);
    let ocs = network.ocs(Duration::from_us(1));
    network.detect_loss_of_signal(ocs, WhileDown::Hold).unwrap();
    let controller = HostId(hosts);
    let flow = None;
    let app = Asks {
        controller,
        ocs,
        flow,
    };
    let mut host = || {
        let queues = (&ROOMY[..], &ROOMY[..]);
        (network.host(switch, LINK, queues, OpenLoop::new(OPEN_LOOP), app.clone())).unwrap()
    };
    let hosts: Vec<_> = (0..hosts).map(|_| host()).collect();
    assert_eq!(host(), controller);
    for host in &hosts {
        network.fiber(*host, ocs, LINK, &ROOMY, lock).unwrap();
    }
    network.management_link(switch, ocs, LINK).unwrap();
    let flow = Flow::new(hosts[2], 0, 10 * PAYLOAD);
    network.start(ns(1_000), hosts[0], flow).unwrap();
    let (run, nodes, trace) = run(network);
    let message = link(100) * 2 + LATENCY;
    // a command is a packet of 64 bytes and 8 for each connection
    let command = link(72) * 2 + LATENCY;
    let up = ns(1_000) + message + command + Duration::from_us(1) + LINK.delay + lock;
    let slot = Duration::from_ps(10 * 1_020);
    let arrives = up + slot * 9 + link(1_000) + LINK.delay;
    let heard = trace
        .into_iter()
        .filter_map(|(time, node, record)| match record {
            Record::App(heard) => Some((time, node, heard)),
            _ => None,
        });
    let expected = [(arrives, nodes.hosts[2], Heard::Flow(hosts[0], 0))];
    assert_eq!(heard.collect::<Vec<_>>(), expected);
    let sent = run.node(nodes.hosts[0]).host().unwrap();
    assert_eq!(
        [0, 1].map(|port| sent.port(port).counters().packets),
        [1, 10]
    );
}

/// host 0 is on a circuit switch, and host 1 behind a ToR that is on it too. packets find the way in
/// both directions, over the first circuit and over one that the ToR gets routes for
#[test]
fn a_host_on_a_circuit_reaches_one_behind_a_tor() {
    let mut network = Network::<OpenLoop, Listener>::new(1);
    let ocs = network.ocs(Duration::ZERO);
    let tors = [(); 2].map(|()| network.switch(LATENCY));
    let alone = network.unattached_host(OpenLoop::new(OPEN_LOOP), Listener);
    (network.fiber(alone, ocs, LINK, &ROOMY, Duration::ZERO)).unwrap();
    let behind = tors.map(|tor| {
        (network.fiber(tor, ocs, LINK, &ROOMY, Duration::ZERO)).unwrap();
        let queues = (&ROOMY[..], &ROOMY[..]);
        let transport = OpenLoop::new(OPEN_LOOP);
        network
            .host(tor, LINK, queues, transport, Listener)
            .unwrap()
    });
    network.connect(ocs, 0, 1).unwrap();
    network.reconfigure(ns(5_000), ocs, 0, Some(2)).unwrap();
    let routes = (network.routes(&LinkState::default().connected(ocs, 0, 2))).unwrap();
    assert_eq!(routes.len(), 2);
    for routes in routes {
        network.reroute(ns(5_000), routes.switch(), routes).unwrap();
    }
    for (id, (at, from, to)) in (0..).zip([
        (0, alone, behind[0]),
        (0, behind[0], alone),
        (6_000, alone, behind[1]),
        (6_000, behind[1], alone),
    ]) {
        network
            .start(ns(at), from, Flow::new(to, id, PAYLOAD))
            .unwrap();
    }
    let (_, nodes, trace) = run(network);
    let mut heard: Vec<_> = trace
        .into_iter()
        .filter_map(|(time, node, record)| match record {
            Record::App(heard) => Some((time, node, heard)),
            Record::Loss(loss) => panic!("{loss:?}"),
            _ => None,
        })
        .collect();
    heard.sort();
    // a fiber, light through the circuit switch, a fiber, the ToR, a cable
    let across = link(1_000) + LINK.delay + LATENCY + link(1_000);
    let node = |host: HostId| nodes.hosts[host.0 as usize];
    let mut expected = vec![
        (ns(0) + across, node(behind[0]), Heard::Flow(alone, 0)),
        (ns(0) + across, node(alone), Heard::Flow(behind[0], 1)),
        (ns(6_000) + across, node(behind[1]), Heard::Flow(alone, 2)),
        (ns(6_000) + across, node(alone), Heard::Flow(behind[1], 3)),
    ];
    expected.sort();
    assert_eq!(heard, expected);
    let address = nodes.directory.address(alone, 0).unwrap();
    assert_eq!(address, Address::new(SwitchId(2), 0));
}
