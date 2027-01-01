//! `Parallel` against `Sequential`: the same events and the same trace, whatever the partitions

mod common;

use common::{Both, Break, Chatty, Word, chatter_with};
use margay::kernel::{
    Delivery, Duration, EffectsOf, Handler, HandlerNode, InputError, Inputs, NodeId, OutEdge,
    Parallel, Rule, Sequential, Time,
};
use margay::model::presets::ieee_802_3dj_2026::ethernet;
use margay::model::{Flow, Link, Network, OpenLoop, Queue, open_loop};
use std::convert::Infallible;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc;
use std::thread;

const LONG: u64 = 5_000;

/// a random graph in `groups` groups: an edge within one is shorter than any between two
fn grouped(
    seed: u64,
    groups: u32,
    breaks: impl Fn(u32) -> Option<(u64, Break)>,
) -> Inputs<HandlerNode<Chatty>> {
    let delay = move |from: u32, to: u32, drawn| match from % groups == to % groups {
        true => Duration::from_ps(100 + drawn % 400),
        false => Duration::from_ps(LONG + drawn),
    };
    chatter_with(seed, 120, 4, delay, breaks)
}

fn random(state: &mut u64, below: u64) -> u64 {
    *state = state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    (*state >> 33) % below
}

#[test]
fn any_parts_and_any_stops_give_the_run_of_one() {
    for seed in 0..40 {
        let groups = [3, 7, 40, 120][seed as usize % 4];
        let mut run = Both::on(grouped(seed, groups, |_| None), &[1, 2, 3, 5]);
        let (mut dice, mut until, mut trace) = (seed, Time::ZERO, Vec::new());
        // stops within a window, at its end, and many windows on
        for _ in 0..30 {
            until = until + Duration::from_ps(1 + random(&mut dice, 4 * LONG));
            run.run(until, &mut trace).unwrap();
        }
        run.run(Time::MAX, &mut trace).unwrap();
        assert!(
            run.events() > 1_000,
            "seed {seed} delivered {}",
            run.events()
        );
        assert_eq!(trace.len() as u64, run.events());
    }
}

/// a run stops several times in a pass, and between packets. then nothing happens for so long
/// that its calendar has no room for what comes next
#[test]
fn a_run_that_stops_often_is_the_same_run() {
    for (seed, step) in [(1, 700), (2, 90_000), (3, 90_000), (4, 900_000)] {
        let mut network = Network::new(seed);
        let queues = [Queue::new(1 << 24)];
        let far = Link {
            delay: Duration::from_us(300),
            ..ethernet(100, Duration::from_ns(10))
        };
        let near = ethernet(100, Duration::from_ns(50));
        let switches = [(); 2].map(|()| network.switch(Duration::from_ns(250)));
        network
            .link(switches[0], switches[1], far, &queues)
            .unwrap();
        let hosts = [0, 0, 1, 1].map(|at| {
            let nic = OpenLoop::new(open_loop::Config {
                mss: 1_440,
                header_size: 60,
                class: 0,
                spray: false,
            });
            let host = network.host(switches[at], near, (&queues, &queues), nic, ());
            host.unwrap()
        });
        let mut dice = seed;
        for id in 0..100 {
            let [src, dst] = [0; 2].map(|_| random(&mut dice, 4) as usize);
            // 10 at a time, with gaps between their packets, and then nothing for long
            let later = u64::from(id / 10) * 150_000 + u64::from(id % 10) * 300;
            let start = Time::ZERO + Duration::from_ns(later + random(&mut dice, 300));
            let flow = Flow::new(
                hosts[if src == dst { (dst + 1) % 4 } else { dst }],
                id,
                1 + random(&mut dice, 3_000),
            );
            network.start(start, hosts[src], flow).unwrap();
        }
        let (inputs, _) = network.build().unwrap();
        let mut run = Both::on(inputs, &[1, 2]);
        let (mut until, mut trace) = (Time::ZERO, Vec::new());
        while let Some(next) = run.next_event() {
            until = until.max(next) + Duration::from_ps(random(&mut dice, step));
            run.run(until, &mut trace).unwrap();
        }
        assert_eq!(trace.len(), 100, "every flow arrives");
    }
}

/// a run is copied half way, and the copy gets ten input events more, some at one time. it
/// is then the run that had them from the start, and the first run is what it would have been
#[test]
fn a_copy_with_other_events_is_another_run() {
    for seed in 0..5 {
        let inputs = grouped(seed, 7, |_| None);
        let finish = |mut run: Both<HandlerNode<Chatty>>| {
            let mut trace = Vec::new();
            run.run(Time::MAX, &mut trace).unwrap();
            (run.now(), run.checksum(), trace)
        };
        let whole = finish(Both::with_checksum(inputs.clone()));
        let half = Time::from_ps(whole.0.as_ps() / 2);
        let mut run = Both::with_checksum(inputs.clone());
        let mut first = Vec::new();
        run.run(half, &mut first).unwrap();

        let (mut copy, mut other) = (run.clone(), inputs);
        let mut dice = seed;
        for _ in 0..10 {
            let time = run.now() + Duration::from_ps(1 + 1_000 * random(&mut dice, 5));
            let node = NodeId(random(&mut dice, 3) as u32);
            copy.event(time, node, Word::at(time)).unwrap();
            other.event(time, node, Word::at(time)).unwrap();
        }
        let (run, copy) = (finish(run), finish(copy));
        assert_eq!((run.0, run.1), (whole.0, whole.1));
        assert!([first.clone(), run.2].concat() == whole.2);
        let other = finish(Both::with_checksum(other));
        assert_ne!(copy.1, whole.1);
        assert_eq!((copy.0, copy.1), (other.0, other.1));
        assert!([first, copy.2].concat() == other.2);
    }
}

#[test]
fn an_event_cannot_be_given_for_the_past() {
    let mut run = Both::with_checksum(grouped(1, 7, |_| None));
    let give = |run: &mut Both<HandlerNode<Chatty>>, time, node| {
        run.event(time, NodeId(node), Word::at(time))
    };
    assert_eq!(give(&mut run, Time::ZERO, 0), Ok(()));
    assert_eq!(
        give(&mut run, Time::ZERO, 120),
        Err(InputError::NoSuchNode(NodeId(120)))
    );
    run.run(Time::from_ps(5_000), &mut ()).unwrap();
    let now = run.now();
    assert_eq!(give(&mut run, now, 0), Err(InputError::Past(now)));
    assert_eq!(give(&mut run, now + Duration::from_ps(1), 0), Ok(()));
    let end = Err(InputError::TimeOverflow);
    assert_eq!(give(&mut run, Time::MAX, 0), end);
}

#[test]
fn the_first_violation_of_one_is_the_violation_of_all() {
    let rules = [
        Break::NoSuchEdge,
        Break::ShortDelay,
        Break::OutOfOrder,
        Break::ZeroTimer,
        Break::TimeOverflow,
    ];
    for seed in 0..40 {
        // several nodes break rules, in several partitions, some in the same window
        let breaks = |node: u32| {
            let rule = rules[(node as usize + seed as usize) % rules.len()];
            (node % 9 == seed as u32 % 9).then_some((2 + u64::from(node % 5), rule))
        };
        let mut run = Both::on(grouped(seed, 7, breaks), &[1, 2, 3]);
        let mut trace = Vec::new();
        let violation = run.run(Time::MAX, &mut trace).unwrap_err();
        assert_eq!(violation.node.0 % 9, seed as u32 % 9);
        let broke = rules[(violation.node.0 as usize + seed as usize) % rules.len()];
        let fits = matches!(
            (broke, violation.rule),
            (Break::NoSuchEdge, Rule::NoSuchEdge(_))
                | (Break::ShortDelay, Rule::ShortDelay { .. })
                | (Break::OutOfOrder, Rule::OutOfOrder { .. })
                | (Break::ZeroTimer, Rule::ZeroTimer)
                | (Break::TimeOverflow, Rule::TimeOverflow)
        );
        assert!(fits, "{broke:?} gave {:?}", violation.rule);
        assert!(
            trace
                .iter()
                .all(|(time, node, _)| (*time, *node) < (violation.time, violation.node))
        );
        assert_eq!(
            run.run(Time::MAX, &mut trace),
            Err(violation),
            "a broken run stays broken"
        );
    }
}

/// passes a token around a ring. the node told to panics when the token comes
#[derive(Clone)]
struct Ring(bool);

impl Handler for Ring {
    type Message = u32;
    type Body = ();
    type Timer = Infallible;
    type Input = u32;
    type Record = u32;

    fn message(&mut self, delivery: &Delivery<u32>, out: &mut EffectsOf<Ring>) {
        self.input(delivery.time, delivery.message, out)
    }

    fn timer(&mut self, _: Time, timer: Infallible, _: &mut EffectsOf<Ring>) {
        match timer {}
    }

    fn input(&mut self, _: Time, laps: u32, out: &mut EffectsOf<Ring>) {
        assert!(!self.0, "told to");
        out.record(|| laps);
        if laps > 0 {
            out.send(OutEdge(0), Duration::from_ns(1), laps - 1, None);
        }
    }
}

/// two rings of `nodes` nodes each, with a token on each for 100 steps
fn rings(nodes: u32, panics: Option<u32>) -> Inputs<HandlerNode<Ring>> {
    let mut inputs = Inputs::new();
    for node in 0..2 * nodes {
        inputs
            .node(HandlerNode::new(Ring(panics == Some(node))))
            .unwrap();
    }
    for ring in [0, nodes] {
        for node in 0..nodes {
            let next = NodeId(ring + (node + 1) % nodes);
            let node = NodeId(ring + node);
            inputs.edge(node, next, Duration::from_ns(1)).unwrap();
        }
        inputs.event(Time::ZERO, NodeId(ring + 2), 100).unwrap();
    }
    inputs
}

#[test]
fn a_panic_on_any_thread_ends_the_run() {
    let mut whole = Parallel::new(rings(4, None), 2);
    // a thread for each ring. a pass takes the token once around
    assert_eq!(
        (whole.threads(), whole.phases(), whole.lookahead()),
        (2, 1, Duration::from_ns(4))
    );
    whole.run(Time::MAX, &mut ()).unwrap();
    assert_eq!(whole.events(), 202);
    for node in 0..8 {
        let (done, ended) = mpsc::channel();
        thread::spawn(move || {
            let mut run = Parallel::new(rings(4, Some(node)), 2);
            let outcome = catch_unwind(AssertUnwindSafe(|| run.run(Time::MAX, &mut ())));
            done.send(outcome.is_err())
        });
        // a thread left waiting for the one that panicked would never answer
        let panicked = ended.recv_timeout(std::time::Duration::from_secs(60));
        assert_eq!(panicked, Ok(true), "node {node}");
    }
}

#[test]
fn few_nodes_or_none() {
    let mut none = Parallel::<HandlerNode<Ring>>::with_checksum(Inputs::new(), 4);
    none.run(Time::MAX, &mut ()).unwrap();
    assert_eq!(
        (none.threads(), none.events(), none.next_event()),
        (1, 0, None)
    );
    assert_eq!(
        none.checksum(),
        Sequential::<HandlerNode<Ring>>::with_checksum(Inputs::new()).checksum()
    );

    for threads in [0, 1, 2, 64] {
        let mut run = Both::on(rings(3, None), &[threads]);
        let mut trace = Vec::new();
        run.run(Time::MAX, &mut trace).unwrap();
        assert_eq!(trace.len(), 202);
    }
}

/// counts down by timer, alone
#[derive(Clone)]
struct Alone;

impl Handler for Alone {
    type Message = Infallible;
    type Body = Infallible;
    type Timer = u64;
    type Input = u64;
    type Record = u64;

    fn message(&mut self, delivery: &Delivery<Infallible>, _: &mut EffectsOf<Alone>) {
        match delivery.message {}
    }

    fn timer(&mut self, now: Time, left: u64, out: &mut EffectsOf<Alone>) {
        self.input(now, left, out)
    }

    fn input(&mut self, _: Time, left: u64, out: &mut EffectsOf<Alone>) {
        out.record(|| left);
        if left > 0 {
            out.timer(Duration::from_ps(left), left - 1);
        }
    }
}

/// passes as long as they can be where no node hears of another, and 2^63 of them around a cycle
/// of 1 ps. in one call, and with a stop
#[test]
fn a_run_goes_to_the_end_of_time() {
    let ps = Duration::from_ps;
    let ways = [(None, ps(u32::MAX.into())), (Some(ps(1)), ps(1))];
    for ((cycle, step), stop) in ways
        .into_iter()
        .flat_map(|way| [(way, None), (way, Some(40))])
    {
        let mut inputs = Inputs::new();
        for node in 0..5 {
            let id = inputs.node(HandlerNode::new(Alone)).unwrap();
            inputs.event(Time::from_ps(node), id, 10 + node).unwrap();
        }
        if let Some(cycle) = cycle {
            inputs.edge(NodeId(3), NodeId(3), cycle).unwrap();
        }
        let end = Time::MAX.as_ps();
        for before in [40, 17, 16, 2, 1] {
            let time = Time::from_ps(end - before);
            inputs.event(time, NodeId(3), 0).unwrap();
        }
        let mut run = Both::on(inputs, &[1, 2, 3]);
        assert_eq!(run.pass().1, step);
        let mut trace = Vec::new();
        for until in stop.map(Time::from_ps).into_iter().chain([Time::MAX]) {
            run.run(until, &mut trace).unwrap();
        }
        assert_eq!(
            (run.now(), run.next_event()),
            (Time::from_ps(end - 1), None)
        );
        assert_eq!(trace.len(), 11 + 12 + 13 + 14 + 15 + 5);
    }
}

const HOST: Link = ethernet(800, Duration::from_ns(10));
const OPEN_LOOP: open_loop::Config = open_loop::Config {
    mss: 936,
    header_size: 64,
    class: 0,
    spray: true,
};
const QUEUES: [Queue; 1] = [Queue::new(1 << 20)];

/// `leaves` switches of `each` hosts under `spines` switches, every host sending to another
fn two_tier(
    spines: u32,
    leaves: u32,
    each: u32,
    trunk: Duration,
) -> Both<margay::model::Device<OpenLoop>> {
    let inside = Duration::from_ns(250);
    let mut network = Network::new(1);
    let spines: Vec<_> = (0..spines).map(|_| network.switch(inside)).collect();
    let mut hosts = Vec::new();
    for _ in 0..leaves {
        let leaf = network.switch(inside);
        for spine in &spines {
            let link = Link {
                delay: trunk,
                ..HOST
            };
            network.link(leaf, *spine, link, &QUEUES).unwrap();
        }
        for _ in 0..each {
            let burst = OpenLoop::new(OPEN_LOOP);
            hosts.push(
                network
                    .host(leaf, HOST, (&QUEUES, &QUEUES), burst, ())
                    .unwrap(),
            );
        }
    }
    for (from, to) in hosts
        .iter()
        .zip(hosts.iter().cycle().skip(hosts.len() / 2 + 1))
    {
        let message = Flow::new(*to, 0, 20_000);
        network.start(Time::ZERO, *from, message).unwrap();
    }
    Both::with_checksum(network.build().unwrap().0)
}

/// hosts begin, and what a host sends another at the same switch takes its cable,
/// the switch and the cable of the other: 10 ns, 250 ns and 10 ns
#[test]
fn a_pass_goes_the_least_delay_between_hosts() {
    let mut run = two_tier(4, 6, 8, Duration::from_ns(50));
    assert_eq!(run.pass().1, Duration::from_ns(270));
    let mut trace = Vec::new();
    run.run(Time::MAX, &mut trace).unwrap();
    assert!(run.events() > 5_000);
}
