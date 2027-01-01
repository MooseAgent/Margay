//! a graph of operations against arithmetic, and against an all-reduce written by hand

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::presets::ieee_802_3dj_2026::ethernet;
use margay::model::tcp::{self, Algorithm, Tcp};
use margay::model::{
    Application, HostId, Link, Network, OpenLoop, OperationGraph, OperationId, Queue, Record,
    RingAllReduce, Transport, open_loop,
};
use std::fmt::Debug;

/// 800 Gb/s, 2 m
const LINK: Link = ethernet(800, Duration::from_ns(10));
const LATENCY: Duration = Duration::from_ns(250);
const QUEUES: &[Queue] = &[Queue::new(1 << 30)];
/// what a packet of `OPEN_LOOP` carries
const PAYLOAD: u64 = 936;

fn open_loop() -> OpenLoop {
    OpenLoop::new(open_loop::Config {
        mss: PAYLOAD as u32,
        header_size: 64,
        class: 0,
        spray: false,
    })
}

/// a message of one packet: twice its length, two cables, and the switch between them
fn flight() -> Duration {
    Duration::from_ps(10 * (8 + 1_000)) * 2 + LINK.delay * 2 + LATENCY
}

/// each application at a host of one switch, with its input at time 0. what they write down
fn run<T, A>(transport: T, apps: Vec<(A, A::Input)>) -> Vec<(Time, u32, A::Record)>
where
    T: Transport<Record: Clone + PartialEq + Debug + Send> + Clone + Send,
    A: Application<Record: Clone + PartialEq + Debug + Send, Timer: Send, Input: Send>,
    A: Clone + Send,
{
    let mut network = Network::new(1);
    let switch = network.switch(LATENCY);
    for (app, input) in apps {
        let host = network.host(switch, LINK, (QUEUES, QUEUES), transport.clone(), app);
        network.start(Time::ZERO, host.unwrap(), input).unwrap();
    }
    let (inputs, nodes) = network.build().unwrap();
    let mut trace = Vec::new();
    Both::with_checksum(inputs)
        .run(Time::MAX, &mut trace)
        .unwrap();
    let of_host = |(time, node, record)| match record {
        Record::App(record) => {
            let host = nodes.hosts.iter().position(|host| *host == node);
            Some((time, host.unwrap() as u32, record))
        }
        _ => None,
    };
    trace.into_iter().filter_map(of_host).collect()
}

/// when operation `id` of `host` ends
fn end(trace: &[(Time, u32, OperationId)], host: u32, id: OperationId) -> Duration {
    let mut ends = trace.iter().filter(|(_, at, of)| (*at, *of) == (host, id));
    let (time, ..) = ends.next().expect("it ends");
    assert!(ends.next().is_none(), "it ends once");
    *time - Time::ZERO
}

const US: Duration = Duration::from_us(1);
const HALF: Duration = Duration::from_ns(500);

#[test]
fn an_operation_starts_when_what_it_requires_has_ended() {
    let (mut first, mut second) = (OperationGraph::new(), OperationGraph::new());
    let computed = first.compute(US);
    let sent = first.send(HostId(1), PAYLOAD, 7);
    first.requires(sent, computed);
    // it waits for the start of a computation, and not for its end
    let beside = first.compute(HALF);
    first.requires_start(beside, computed);
    first.on_cpu(beside, 1);
    let received = second.receive(HostId(0), 7);
    let after = second.compute(US * 3);
    second.requires(after, received);
    let trace = run(open_loop(), vec![(first, ()), (second, ())]);
    assert_eq!(end(&trace, 0, beside), HALF);
    assert_eq!(end(&trace, 0, computed), US);
    // the open loop is done with a flow as its last packet begins
    assert_eq!(end(&trace, 0, sent), US);
    assert_eq!(end(&trace, 1, received), US + flight());
    assert_eq!(end(&trace, 1, after), US * 4 + flight());
}

/// a CPU takes one after the other, and a send or a receive for as long as the overhead
#[test]
fn a_cpu_does_one_operation_at_a_time() {
    let overhead = Duration::from_ns(100);
    let graph = || OperationGraph::new().overhead(overhead).eager(PAYLOAD);
    let (mut first, mut second) = (graph(), graph());
    let computed = [US, US * 2].map(|time| first.compute(time));
    let sent = first.send(HostId(1), PAYLOAD, 0);
    let busy = second.compute(US * 5);
    let received = second.receive(HostId(0), 0);
    let other = second.receive(HostId(0), 1);
    second.on_cpu(other, 1);
    let to_other = first.send(HostId(1), PAYLOAD, 1);
    let trace = run(open_loop(), vec![(first, ()), (second, ())]);
    assert_eq!(computed.map(|id| end(&trace, 0, id)), [US, US * 3]);
    // an eager send ends as it leaves its CPU
    assert_eq!(end(&trace, 0, sent), US * 3 + overhead);
    assert_eq!(end(&trace, 0, to_other), US * 3 + overhead * 2);
    assert_eq!(end(&trace, 1, busy), US * 5);
    assert_eq!(end(&trace, 1, received), US * 5 + overhead);
    assert_eq!(end(&trace, 1, other), US * 3 + overhead * 3 + flight());
}

/// the first of two receives of one tag gets the message that is sent first, which comes last
#[test]
fn messages_meet_receives_in_the_order_in_which_they_were_sent() {
    let tcp = Tcp::new(tcp::Config::new(Duration::from_ms(1)), Algorithm::RENO);
    let (mut first, mut second) = (OperationGraph::new(), OperationGraph::new());
    let [long, short] = [10_000_000, 1].map(|bytes| first.send(HostId(1), bytes, 3));
    let receives = [(); 2].map(|()| second.receive(HostId(0), 3));
    // this one begins after both have come
    let late = second.compute(US * 1_000);
    second.on_cpu(late, 1);
    let last = second.receive(HostId(0), 4);
    second.requires(last, late);
    first.send(HostId(1), 1, 4);
    let trace = run(tcp, vec![(first, ()), (second, ())]);
    let [long, short] = [long, short].map(|id| end(&trace, 0, id));
    let received = receives.map(|id| end(&trace, 1, id));
    assert!(short < US * 10 && long > US * 100, "{short:?} {long:?}");
    assert!(received[0] < long && received[0] > US * 100, "{received:?}");
    assert!(received[1] < short, "{received:?}");
    assert_eq!(end(&trace, 1, last), US * 1_000);
}

/// the first send of a graph waits for 10 us, and the second goes at once. both have one tag, and so
/// the first receive to start gets the message of the second send, and what follows it can begin
#[test]
fn messages_of_one_tag_go_by_when_they_start_and_not_by_their_place() {
    let (mut first, mut second) = (OperationGraph::new(), OperationGraph::new());
    let later = first.send(HostId(1), PAYLOAD, 7);
    let at_once = first.send(HostId(1), PAYLOAD, 7);
    let computed = first.compute(US * 10);
    first.requires(later, computed);
    // of these the one that is written second starts first
    let last = second.receive(HostId(0), 7);
    let next = second.receive(HostId(0), 7);
    let follows = second.compute(US * 5);
    second.requires(follows, next);
    second.requires(last, next);
    let trace = run(open_loop(), vec![(first, ()), (second, ())]);
    assert!(end(&trace, 0, at_once) < US);
    assert_eq!(end(&trace, 1, next), flight());
    assert_eq!(end(&trace, 1, follows), flight() + US * 5);
    assert_eq!(end(&trace, 1, last), US * 10 + flight());
}

/// two of three messages are enough, and the third changes nothing
#[test]
fn an_operation_can_do_with_some_of_what_it_requires() {
    let mut graphs = vec![OperationGraph::new(); 4];
    let mut sum = None;
    for from in 1..4 {
        let computed = graphs[from as usize].compute(US * u64::from(from));
        let sent = graphs[from as usize].send(HostId(0), PAYLOAD, 0);
        graphs[from as usize].requires(sent, computed);
        let received = graphs[0].receive(HostId(from), 0);
        let sum = *sum.get_or_insert_with(|| graphs[0].compute(US));
        graphs[0].requires(sum, received);
    }
    let sum = sum.unwrap();
    graphs[0].requires_any(sum, 2);
    let trace = run(
        open_loop(),
        graphs.into_iter().map(|graph| (graph, ())).collect(),
    );
    assert_eq!(end(&trace, 0, sum), US * 3 + flight());
}

/// `RingAllReduce` as a graph: each step sends on what came in the one before
#[test]
fn a_ring_is_a_graph() {
    let (members, steps, chunk) = (5, 8, 100_000);
    let beside = |member: u32, more| HostId((member + more) % members);
    let tcp = || Tcp::new(tcp::Config::new(Duration::from_ms(1)), Algorithm::RENO);
    let ring = (0..members).map(|member| {
        let beside = [members - 1, 1].map(|more| beside(member, more));
        (RingAllReduce::new(beside, chunk, steps, US), ())
    });
    let ring = run(tcp(), ring.collect());
    let mut last = OperationId(0);
    let graphs = (0..members).map(|member| {
        let mut graph = OperationGraph::new();
        let mut before = None;
        for step in 0..steps {
            let send = graph.send(beside(member, 1), chunk, step);
            let receive = graph.receive(beside(member, members - 1), step);
            if let Some(before) = before {
                graph.requires(send, before);
                graph.requires(receive, before);
            }
            let reduce = graph.compute(US);
            graph.requires(reduce, receive);
            (before, last) = (Some(reduce), receive);
        }
        (graph, ())
    });
    let graphs = run(tcp(), graphs.collect());
    assert_eq!(ring.len(), members as usize);
    for (time, member, completion) in ring {
        assert_eq!(end(&graphs, member, last), time - Time::ZERO);
        assert_eq!(completion.cct, time - Time::ZERO);
    }
}

/// all of the grammar: comments, a label or none, spaces before a colon and a `b`, a line that goes
/// on after a bracket, and options left out
const GOAL: &str = "
num_ranks 3 // ranks
rank 1 { l1: recv 936b from 0 tag 7 cpu 0 nic 0
    l2 : calc 3000 /* ns,
    and a line more */ cpu 1
    l2 requires l1
    c: calc 100
    c irequires l2
}
rank 0 {
    computed: calc 1000 cpu 0
    s: send 936 b to 1 tag 7
    s requires computed
    calc 500 cpu 1
}";

#[test]
fn goal_is_read() {
    let hosts = [1, 0, 2].map(HostId);
    let graphs = OperationGraph::read_goal(GOAL, &hosts).unwrap();
    let left: Vec<_> = graphs.iter().map(|graph| graph.unfinished()).collect();
    assert_eq!(left, [3, 3, 0]);
    // rank 0 is at host 1, and rank 1 at host 0
    let [first, second, third] = graphs.try_into().unwrap();
    let trace = run(open_loop(), vec![(second, ()), (first, ()), (third, ())]);
    let ends = |host| [0, 1, 2].map(|id| end(&trace, host, OperationId(id)));
    assert_eq!(ends(1), [US, US, HALF]);
    let there = US + flight();
    assert_eq!(
        ends(0),
        [there, there + US * 3, there + Duration::from_ns(100)]
    );
}

#[test]
fn what_is_wrong_with_a_goal_is_named() {
    let hosts = [HostId(0), HostId(1)];
    for (text, line, word) in [
        (
            "num_ranks 3",
            1,
            "num_ranks, which is not the number of hosts",
        ),
        ("num_ranks two", 1, "two"),
        ("rank 2 {\n}", 2, "rank 2"),
        ("rank 0 {\n}\nrank 0 {\n}", 4, "rank 0"),
        ("rank 0\n{ }", 1, "the line ends"),
        ("rank 0 {\n l1: calc 5\n", 3, "the text ends in a rank"),
        ("rank 0 {\n l1: calc 5b\n}", 2, "5b"),
        ("rank 0 {\n l1: calc 99999999999999999\n}", 2, "calc"),
        ("rank 0 {\n l1: send 5 to 1\n}", 2, "to"),
        ("rank 0 {\n l1: send 5b from 1\n}", 2, "from"),
        ("rank 0 {\n l1: send 5b to 2\n}", 2, "2"),
        ("rank 0 {\n l1: recv 5b from -1\n}", 2, "-1"),
        ("rank 0 {\n l1: recv 5b from 1 tag -1\n}", 2, "-1"),
        ("rank 0 {\n l1: calc 5 cpu 256\n}", 2, "256"),
        ("rank 0 {\n l1: wait 5\n}", 2, "wait"),
        ("rank 0 {\n l1: calc 5\n l1 requires l2\n}", 3, "l2"),
        ("rank 0 {\n l1: calc 5\n l1: calc 5\n}", 3, "a second l1"),
        ("rank 0 {\n l1: calc 5\n l1 needs l1\n}", 3, "needs"),
        ("calc 5", 1, "calc"),
    ] {
        let error = OperationGraph::read_goal(text, &hosts).unwrap_err();
        assert_eq!((error.line, &*error.word), (Some(line), word), "{text}");
    }
}
