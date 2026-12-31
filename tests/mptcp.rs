//! MPTCP: subflows over ports of two speeds, a path that fails, linked and uncoupled windows at
//! one bottleneck, and paths that lose

mod common;

use common::Both;
use margay::kernel::{Duration, NodeId, Time};
use margay::model::app::{Application, Host};
use margay::model::tcp::mptcp::{Config, Record as Told};
use margay::model::tcp::{self, Algorithm, Recovery};
use margay::model::{
    Device, Flow, HostId, HostNode, Link, LossModel, Mptcp, Network, Queue, ReceivedFlow, Record,
    Speed, WhileDown,
};
use std::convert::Infallible;

const HOP: Duration = Duration::from_us(5);
const QUEUE: [Queue; 1] = [Queue::new(100 * 1_500)];

const fn config(subflows: u8) -> Config {
    let tcp = tcp::Config {
        recovery: Recovery::Rack,
        initial_window: 10,
        ..tcp::Config::new(Duration::from_ms(5))
    };
    Config::new(tcp, subflows)
}

/// starts flows and writes down which arrive
#[derive(Clone, Copy)]
struct Receive;

impl Application for Receive {
    type Timer = Infallible;
    type Input = Flow;
    type Record = (HostId, u32);

    fn input<H: Host<Receive>>(&mut self, flow: Flow, host: &mut H) {
        host.start(flow);
    }
    fn timer<H: Host<Receive>>(&mut self, timer: Infallible, _: &mut H) {
        match timer {}
    }
    fn received<H: Host<Receive>>(&mut self, flow: ReceivedFlow, host: &mut H) {
        host.record(|| (flow.src, flow.id));
    }
}

type Net = Network<Mptcp, Receive>;
type Trace = Vec<(Time, Record<Told, (HostId, u32)>)>;

struct Ran {
    run: Both<Device<Mptcp, Receive>>,
    hosts: Vec<NodeId>,
    trace: Trace,
}

impl Ran {
    fn host(&self, number: usize) -> &HostNode<Mptcp, Receive> {
        self.run.node(self.hosts[number]).host().unwrap()
    }
}

/// two hosts with a port on a switch each for every one of `speeds`, in Gb/s
fn planes(config: Config, congestion: Algorithm, speeds: &[u64], loss: LossModel) -> Net {
    let mut network = Network::new(1);
    let mut hosts = Vec::new();
    for gbps in speeds {
        let switch = network.switch(Duration::ZERO);
        let link = Link {
            loss,
            ..Link::new(Speed::gbps(*gbps), HOP)
        };
        for number in 0..2 {
            if let Some(host) = hosts.get(number) {
                network
                    .attach(*host, switch, link, (&QUEUE, &QUEUE))
                    .unwrap();
                continue;
            }
            let mptcp = Mptcp::new(config, congestion);
            let host = network.host(switch, link, (&QUEUE, &QUEUE), mptcp, Receive);
            hosts.push(host.unwrap());
        }
    }
    network
}

fn run(network: Net, until: Time) -> Ran {
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    let mut trace = Vec::new();
    run.run(until, &mut trace).unwrap();
    let trace = trace.into_iter().map(|(time, _, record)| (time, record));
    Ran {
        run,
        hosts: nodes.hosts,
        trace: trace.collect(),
    }
}

fn send(network: &mut Net, (from, dst): (u32, u32), id: u32, size: u64) {
    let dst = HostId(dst);
    network
        .start(Time::ZERO, HostId(from), Flow::new(dst, id, size))
        .unwrap();
}

/// the FCT of each flow, by the end
fn done(trace: &Trace) -> Vec<(u32, Duration)> {
    let of = |(_, record): &(Time, _)| match record {
        Record::Transport(Told::Completion { flow, fct, .. }) => Some((*flow, *fct)),
        _ => None,
    };
    trace.iter().filter_map(of).collect()
}

/// ports of 1 and 4 Gb/s: a flow of 20 MB takes the time of 5 Gb/s, and a flow with one
/// subflow that of 1 Gb/s
#[test]
fn a_flow_fills_all_ports() {
    for (subflows, gbps) in [(2, 5), (4, 5), (1, 1)] {
        let mut network = planes(config(subflows), Algorithm::LIA, &[1, 4], LossModel::None);
        send(&mut network, (0, 1), 0, 20_000_000);
        let trace = run(network, Time::MAX).trace;
        let [(0, fct)] = done(&trace)[..] else {
            panic!("one flow");
        };
        let least = Duration::from_ns(20_000_000 * 8 / gbps);
        let over = fct.as_ps() as f64 / least.as_ps() as f64;
        assert!((1.0..1.1).contains(&over), "{subflows} subflows: {over}");
    }
}

/// one of two ports loses its light for good. what it had in flight goes by the other, if
/// subflows may send for one another, and the flow stays unfinished if not
#[test]
fn a_flow_survives_a_path() {
    for reinjection in [true, false] {
        let config = Config {
            reinjection,
            ..config(2)
        };
        let mut network = planes(config, Algorithm::LIA, &[1, 1], LossModel::None);
        send(&mut network, (0, 1), 0, 10_000_000);
        let (at, port) = (Time::ZERO + Duration::from_ms(2), (HostId(0), 1));
        network
            .link_down(at, port, Time::MAX, WhileDown::Drop)
            .unwrap();
        let trace = run(network, Time::ZERO + Duration::from_s(2)).trace;
        let arrived = |(_, record): &&(Time, _)| matches!(record, Record::App(_));
        assert_eq!(
            trace.iter().filter(arrived).count(),
            usize::from(reinjection)
        );
        if reinjection {
            // 2 ms on both, and the rest on one
            let [(0, fct)] = done(&trace)[..] else {
                panic!("one flow");
            };
            let ms = fct.as_ps() as f64 / 1e9;
            assert!((78.0..90.0).contains(&ms), "{ms} ms");
        }
    }
}

/// a path that loses one packet in 1,000 and has room for more. by the square root law four
/// uncoupled subflows get four times what one gets, and linked ones the same as one if their
/// windows are equal. alpha goes by the largest window, which makes it a little more
#[test]
fn linked_subflows_take_what_one_flow_does() {
    let rate = |subflows, congestion| {
        let loss = LossModel::Bernoulli(u32::MAX / 1_000);
        let mut network = planes(config(subflows), congestion, &[10], loss);
        for port in [(HostId(0), 0), (HostId(1), 0)] {
            network.link_from(port).unwrap().delay = Duration::from_us(200);
        }
        send(&mut network, (0, 1), 0, 1 << 40);
        let ran = run(network, Time::ZERO + Duration::from_s(4));
        ran.host(0).transport().snd_una(0).unwrap() as f64
    };
    let one = rate(1, Algorithm::LIA);
    let (linked, uncoupled) = (
        rate(4, Algorithm::LIA) / one,
        rate(4, Algorithm::RENO) / one,
    );
    assert!((1.0..1.25).contains(&linked), "linked: {linked}");
    assert!((3.6..4.4).contains(&uncoupled), "uncoupled: {uncoupled}");
}

/// flows of 1 byte to 3 MB over two ports that lose one packet in 50, with delayed ACKs and
/// without: each arrives once and is done
#[test]
fn every_flow_arrives_once() {
    let loss = LossModel::Bernoulli(u32::MAX / 50);
    for (recovery, delayed_ack) in [
        (Recovery::Rack, None),
        (Recovery::NewReno, Some(Duration::from_us(200))),
    ] {
        let config = Config {
            tcp: tcp::Config {
                recovery,
                delayed_ack,
                ..config(3).tcp
            },
            ..config(3)
        };
        let mut network = planes(config, Algorithm::LIA, &[10, 1], loss);
        let sizes = [1, 1_460, 1_461, 14_600, 100_000, 3_000_000];
        for (id, size) in (0..).zip(sizes) {
            send(&mut network, (id % 2, 1 - id % 2), id, size);
        }
        let ran = run(network, Time::MAX);
        let app = |(_, record): &(Time, _)| match record {
            Record::App((_, id)) => Some(*id),
            _ => None,
        };
        let mut arrived: Vec<u32> = ran.trace.iter().filter_map(app).collect();
        arrived.sort_unstable();
        assert_eq!(arrived, [0, 1, 2, 3, 4, 5], "{recovery:?}");
        assert_eq!(done(&ran.trace).len(), 6);
        for host in [0, 1] {
            assert_eq!(ran.host(host).unfinished_flows(), 0);
        }
    }
}
