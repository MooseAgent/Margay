//! hosts that do not run the same: each fares as among its own kind

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::presets::ieee_802_3dj_2026::ethernet;
use margay::model::{
    Application, Either, Flow, Forwarding, Host, HostId, Link, MessageHandler, Network, OpenLoop,
    Queue, ReceivedFlow, Record, RingAllReduce, Source, WhileDown, open_loop,
};
use std::fmt::Debug;

/// 800 Gb/s, 2 m
const LINK: Link = ethernet(800, Duration::from_ns(10));
const QUEUES: &[Queue] = &[Queue::new(1 << 30)];
const MEMBERS: u32 = 4;
const CALLERS: u32 = 3;

/// sends flows to `next`, and writes down all that it hears of
#[derive(Clone)]
struct Caller {
    next: HostId,
    flows: u32,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct Arrived(u32);

#[derive(Clone, PartialEq, Debug)]
enum Heard {
    Left(u32),
    Received(HostId, u32),
    Told(Source, Arrived),
    Link(u32, bool),
}

impl MessageHandler<Arrived> for OpenLoop {}

impl Application<Arrived> for Caller {
    /// a flow to start
    type Timer = u32;
    /// how long it waits before each flow
    type Input = Duration;
    type Record = Heard;

    fn input<H: Host<Caller, Arrived>>(&mut self, wait: Duration, host: &mut H) {
        for flow in 1..=self.flows {
            host.timer(wait * u64::from(flow), flow);
        }
    }

    fn timer<H: Host<Caller, Arrived>>(&mut self, flow: u32, host: &mut H) {
        host.start(Flow::new(self.next, flow, 10_000));
    }

    fn sent<H: Host<Caller, Arrived>>(&mut self, flow: Flow, host: &mut H) {
        host.record(|| Heard::Left(flow.id));
    }

    fn received<H: Host<Caller, Arrived>>(&mut self, flow: ReceivedFlow, host: &mut H) {
        host.record(|| Heard::Received(flow.src, flow.id));
        host.send_message(flow.src, 0, 100, Arrived(flow.id));
    }

    fn message<H: Host<Caller, Arrived>>(&mut self, from: Source, what: Arrived, host: &mut H) {
        host.record(|| Heard::Told(from, what.clone()));
    }

    fn link_changed<H: Host<Caller, Arrived>>(&mut self, port: u32, host: &mut H) {
        let is_up = host.is_up(port);
        host.record(|| Heard::Link(port, is_up));
    }
}

/// an application, with its input at time 0
type Start<A> = (A, <A as Application<Arrived>>::Input);
type Trace<A> = Vec<(Time, u32, <A as Application<Arrived>>::Record)>;

/// the members of a ring at one switch, and callers at another. returns what each host writes down
fn run<A>(groups: [Vec<Start<A>>; 2]) -> Trace<A>
where
    A: Application<Arrived, Record: Clone + PartialEq + Debug + Send, Timer: Send, Input: Send>,
    A: Clone + Send,
{
    let mut network = Network::with_program(1, Forwarding::new());
    let transport = OpenLoop::new(open_loop::Config {
        mss: 936,
        header_size: 64,
        class: 0,
        spray: false,
    });
    for group in groups {
        let switch = network.switch(Duration::from_ns(250));
        for (at, (app, input)) in group.into_iter().enumerate() {
            let host = network.host(switch, LINK, (QUEUES, QUEUES), transport.clone(), app);
            let host = host.unwrap();
            network.start(Time::ZERO, host, input).unwrap();
            if at == 0 {
                let [from, until] = [2, 3].map(|us| Time::ZERO + Duration::from_us(us));
                network
                    .tx_down(from, (host, 0), until, WhileDown::Hold)
                    .unwrap();
            }
        }
    }
    let (inputs, nodes) = network.build().unwrap();
    let mut trace = Vec::new();
    let mut run = Both::with_checksum(inputs);
    run.run(Time::MAX, &mut trace).unwrap();
    let of_host = |(time, node, record)| match record {
        Record::App(record) => {
            let host = nodes.hosts.iter().position(|host| *host == node);
            Some((time, host.unwrap() as u32, record))
        }
        _ => None,
    };
    trace.into_iter().filter_map(of_host).collect()
}

fn ring() -> Vec<Start<RingAllReduce>> {
    let member = |at| {
        let beside = [at + MEMBERS - 1, at + 1].map(|at| HostId(at % MEMBERS));
        let compute = Duration::from_us(1);
        (RingAllReduce::new(beside, 50_000, 6, compute), ())
    };
    (0..MEMBERS).map(member).collect()
}

/// their numbers come after those of the ring
fn callers() -> Vec<Start<Caller>> {
    let caller = |at| {
        let next = HostId(MEMBERS + (at + 1) % CALLERS);
        (Caller { next, flows: 5 }, Duration::from_ns(700))
    };
    (0..CALLERS).map(caller).collect()
}

/// what each host writes down is the same with the others beside it as with hosts that do nothing
#[test]
fn a_host_runs_the_one_application_or_the_other() {
    let first = |(app, input)| (Either::First(app), Either::First(input));
    let second = |(app, input)| (Either::Second(app), Either::Second(input));
    let mixed = run([
        ring().into_iter().map(first).collect(),
        callers().into_iter().map(second).collect(),
    ]);
    let (mut of_ring, mut of_callers) = (Vec::new(), Vec::new());
    for (time, host, record) in mixed {
        match record {
            Either::First(record) => of_ring.push((time, host, record)),
            Either::Second(record) => of_callers.push((time, host, record)),
        }
    }
    assert_eq!(of_ring, run([ring(), Vec::new()]));
    assert_eq!(of_ring.len(), MEMBERS as usize);
    let idle = Caller {
        next: HostId(0),
        flows: 0,
    };
    let mut alone = run([vec![(idle, Duration::ZERO); MEMBERS as usize], callers()]);
    alone.retain(|(_, host, _)| *host >= MEMBERS);
    assert_eq!(of_callers, alone);
    // each flow leaves, arrives and is told of, and a link goes down and up
    assert_eq!(of_callers.len() as u32, 3 * 5 * CALLERS + 2);
}

#[test]
#[should_panic(expected = "host 0 runs the other application")]
fn a_host_gets_the_input_of_its_own_application() {
    let ring = ring().into_iter().map(|(app, ())| {
        let wrong = Either::Second(Duration::ZERO);
        (Either::<_, Caller>::First(app), wrong)
    });
    run([ring.collect(), Vec::new()]);
}
