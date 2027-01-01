//! the kernel through its public interface

mod common;

use common::{Both, Source, chatter};
use margay::kernel::{
    Checksum, Delivery, Duration, EffectsOf, Handler, HandlerNode, InEdge, InputError, Inputs,
    NodeId, OutEdge, Rule, Sink, Time, Violation,
};

const NS: Duration = Duration::from_ns(1);

fn at(ns: u64) -> Time {
    Time::ZERO + NS * ns
}

/// on `Do`, sends and sets timers as told. records every tag it receives
#[derive(Clone)]
struct Scripted;

#[derive(Hash, Clone)]
enum Told {
    Do(Vec<(Option<OutEdge>, Duration, u32)>),
    Tag(u32),
}

type Out<'a> = EffectsOf<'a, Scripted>;

impl Handler for Scripted {
    type Message = u32;
    type Body = ();
    type Timer = u32;
    type Input = Told;
    type Record = (Source, u32);

    fn message(&mut self, delivery: &Delivery<u32>, out: &mut Out) {
        out.record(|| (Source::Edge(delivery.from), delivery.message))
    }

    fn timer(&mut self, _: Time, tag: u32, out: &mut Out) {
        out.record(|| (Source::Timer, tag))
    }

    fn input(&mut self, _: Time, told: Told, out: &mut Out) {
        match told {
            Told::Do(steps) => {
                for (edge, delay, tag) in steps {
                    match edge {
                        Some(edge) => out.send(edge, delay, tag, None),
                        None => out.timer(delay, tag),
                    }
                }
            }
            Told::Tag(tag) => out.record(|| (Source::Input, tag)),
        }
    }
}

type Trace = Vec<(Time, NodeId, (Source, u32))>;

fn scripted(nodes: u32) -> (Inputs<HandlerNode<Scripted>>, Vec<NodeId>) {
    let mut inputs = Inputs::new();
    let ids = (0..nodes)
        .map(|_| inputs.node(HandlerNode::new(Scripted)).unwrap())
        .collect();
    (inputs, ids)
}

fn finish(inputs: Inputs<HandlerNode<Scripted>>) -> Result<Trace, Violation> {
    let mut trace = Trace::new();
    Both::new(inputs).run(Time::MAX, &mut trace)?;
    Ok(trace)
}

fn broken(inputs: Inputs<HandlerNode<Scripted>>) -> Rule {
    finish(inputs).unwrap_err().rule
}

#[test]
fn same_time_events_follow_the_source() {
    let (mut inputs, n) = scripted(3);
    // the later edge belongs to the node that runs first
    let (to_r, first) = inputs.edge(n[2], n[0], NS).unwrap();
    let (_, second) = inputs.edge(n[1], n[0], NS).unwrap();
    inputs
        .event(at(0), n[1], Told::Do(vec![(Some(to_r), NS * 5, 4)]))
        .unwrap();
    inputs
        .event(at(0), n[2], Told::Do(vec![(Some(to_r), NS * 5, 3)]))
        .unwrap();
    inputs
        .event(at(0), n[0], Told::Do(vec![(None, NS * 5, 2)]))
        .unwrap();
    inputs.event(at(5), n[0], Told::Tag(1)).unwrap();
    let got: Vec<_> = finish(inputs)
        .unwrap()
        .into_iter()
        .map(|(.., record)| record)
        .collect();
    assert_eq!(got[0], (Source::Input, 1));
    // in either order
    let [a, b] = [(Source::Edge(first), 3), (Source::Edge(second), 4)];
    assert!(got[1..3] == [a, b] || got[1..3] == [b, a], "{got:?}");
    assert_eq!(got[3..], [(Source::Timer, 2)]);
}

/// `senders` nodes send two messages each to another node, all of them for one time, and again
/// every 1,172,800 ps, which is a packet time of the ABM paper. for each time the edges in the
/// order in which they brought theirs
fn ties(senders: u32, seed: u64, times: u64) -> Vec<Vec<u32>> {
    let (mut inputs, n) = scripted(senders + 1);
    inputs.seed(seed);
    let to = n[senders as usize];
    for from in &n[..senders as usize] {
        let (edge, _) = inputs.edge(*from, to, NS).unwrap();
        for time in 0..times {
            let at = Time::from_ps(1_172_800 * time);
            let steps = [1, 2].map(|tag| (Some(edge), NS, tag));
            inputs.event(at, *from, Told::Do(steps.into())).unwrap();
        }
    }
    let got = finish(inputs).unwrap();
    let edge = |source: &Source| match source {
        Source::Edge(edge) => edge.0,
        _ => panic!("{source:?}"),
    };
    got.chunks(2 * senders as usize)
        .map(|together| {
            assert!(together.iter().all(|(at, ..)| *at == together[0].0));
            let pairs = together.chunks(2);
            pairs
                .map(|pair| {
                    // those over one edge stay together, as they were sent
                    let [(.., (a, 1)), (.., (b, 2))] = pair else {
                        panic!("{pair:?}");
                    };
                    assert_eq!(a, b);
                    edge(a)
                })
                .collect()
        })
        .collect()
}

/// each edge is the first and the last of a tie as often as any other, within four standard
/// deviations
#[test]
fn no_edge_wins_ties_more_often() {
    let times = 4_000;
    for senders in [2, 3, 7] {
        let share = 1.0 / f64::from(senders);
        let (mean, spread) = (
            share * times as f64,
            (times as f64 * share * (1.0 - share)).sqrt(),
        );
        let orders = ties(senders, 1, times);
        for place in [0, senders as usize - 1] {
            for edge in 0..senders {
                let count = orders.iter().filter(|order| order[place] == edge).count();
                assert!(
                    (count as f64 - mean).abs() < 4.0 * spread,
                    "of {senders} edges {edge} was at {place} {count} times"
                );
            }
        }
        assert_eq!(orders, ties(senders, 1, times));
        assert_ne!(orders, ties(senders, 2, times));
    }
}

#[test]
fn an_edge_keeps_the_order_of_sending() {
    let (mut inputs, n) = scripted(2);
    let (edge, _) = inputs.edge(n[0], n[1], NS).unwrap();
    let steps = vec![(Some(edge), NS * 9, 1), (Some(edge), NS * 9, 2)];
    inputs.event(at(0), n[0], Told::Do(steps)).unwrap();
    inputs
        .event(at(4), n[0], Told::Do(vec![(Some(edge), NS * 5, 3)]))
        .unwrap();
    let got: Vec<_> = finish(inputs)
        .unwrap()
        .into_iter()
        .map(|(time, _, (_, tag))| (time, tag))
        .collect();
    assert_eq!(got, [(at(9), 1), (at(9), 2), (at(9), 3)]);
}

/// two messages over one edge arrive at one time, the first sent hundreds of passes before
/// the second
#[test]
fn a_long_delay_keeps_the_order_of_sending() {
    let (mut inputs, n) = scripted(2);
    let (edge, _) = inputs.edge(n[0], n[1], NS).unwrap();
    inputs.edge(n[1], n[0], NS).unwrap();
    for (sent, tag) in [(0, 1), (991, 2)] {
        let step = (Some(edge), NS * (1_000 - sent), tag);
        inputs.event(at(sent), n[0], Told::Do(vec![step])).unwrap();
    }
    assert_eq!(Both::new(inputs.clone()).pass(), (1, NS * 2));
    let got = finish(inputs).unwrap();
    let got: Vec<_> = (got.iter().map(|(time, _, (_, tag))| (*time, *tag))).collect();
    assert_eq!(got, [(at(1_000), 1), (at(1_000), 2)]);
}

#[test]
fn input_events_of_one_time_keep_the_order_given() {
    let (mut inputs, n) = scripted(1);
    for tag in [3, 1, 2] {
        inputs.event(at(7), n[0], Told::Tag(tag)).unwrap();
    }
    let got: Vec<_> = finish(inputs)
        .unwrap()
        .into_iter()
        .map(|(.., (_, tag))| tag)
        .collect();
    assert_eq!(got, [3, 1, 2]);
}

#[test]
fn timers_of_one_time_keep_the_order_set() {
    let (mut inputs, n) = scripted(1);
    let tags = [5, 3, 8, 1, 9, 2, 7, 4, 6, 0];
    let steps = tags.map(|tag| (None, NS * 3, tag)).to_vec();
    inputs.event(at(0), n[0], Told::Do(steps)).unwrap();
    let got: Vec<_> = finish(inputs)
        .unwrap()
        .into_iter()
        .map(|(.., (_, tag))| tag)
        .collect();
    assert_eq!(got, tags);
}

#[test]
fn a_run_stops_at_its_limit_and_goes_on() {
    let (mut inputs, n) = scripted(1);
    for ns in [1, 2, 2, 3] {
        inputs.event(at(ns), n[0], Told::Tag(0)).unwrap();
    }
    let mut run = Both::new(inputs);
    let mut trace = Trace::new();
    run.run(at(2), &mut trace).unwrap();
    assert_eq!(
        (run.events(), run.now(), run.next_event()),
        (3, at(2), Some(at(3)))
    );
    run.run(Time::MAX, &mut trace).unwrap();
    assert_eq!(
        (run.events(), run.now(), run.next_event()),
        (4, at(3), None)
    );
}

/// how far a run is depends on how far it was told to go, and not on the events that it had: what
/// can still be given to it is the same for every seed
#[test]
fn a_run_is_where_it_was_told_to_go() {
    let (mut inputs, n) = scripted(1);
    inputs.event(at(10), n[0], Told::Tag(0)).unwrap();
    let mut run = Both::new(inputs);
    let give = |run: &mut Both<_>, ns| run.event(at(ns), n[0], Told::Tag(0));
    let past = |ns| Err(InputError::Past(at(ns)));
    assert_eq!((run.now(), give(&mut run, 0)), (at(0), Ok(())));
    run.run(at(100), &mut ()).unwrap();
    assert_eq!((run.events(), run.now()), (2, at(100)));
    assert_eq!(give(&mut run, 50), past(50));
    assert_eq!(give(&mut run, 100), past(100));
    // it does not go back
    run.run(at(20), &mut ()).unwrap();
    assert_eq!((run.now(), give(&mut run, 101)), (at(100), Ok(())));
    // until nothing is left: what follows can come right after the last event
    for last in [101, 102] {
        run.run(Time::MAX, &mut ()).unwrap();
        assert_eq!((run.now(), give(&mut run, last)), (at(last), past(last)));
        assert_eq!(give(&mut run, last + 1), Ok(()));
    }
    run.run(at(200), &mut ()).unwrap();
    run.run(Time::MAX, &mut ()).unwrap();
    assert_eq!((run.events(), run.now()), (5, at(200)));
}

#[test]
fn no_trace_no_records() {
    #[derive(Clone)]
    struct Loud;
    impl Handler for Loud {
        type Message = ();
        type Body = ();
        type Timer = ();
        type Input = ();
        type Record = ();
        fn message(&mut self, _: &Delivery<()>, _: &mut EffectsOf<Loud>) {}
        fn timer(&mut self, _: Time, _: (), _: &mut EffectsOf<Loud>) {}
        fn input(&mut self, _: Time, _: (), out: &mut EffectsOf<Loud>) {
            out.record(|| panic!("built a record nobody keeps"));
        }
    }
    let mut inputs = Inputs::new();
    let node = inputs.node(HandlerNode::new(Loud)).unwrap();
    inputs.event(at(0), node, ()).unwrap();
    Both::new(inputs).run(Time::MAX, &mut ()).unwrap();
}

#[test]
fn input_is_checked() {
    let (mut inputs, n) = scripted(2);
    let nobody = NodeId(2);
    assert_eq!(
        inputs.edge(n[0], nobody, NS).unwrap_err(),
        InputError::NoSuchNode(nobody)
    );
    assert_eq!(
        inputs.edge(nobody, n[0], NS).unwrap_err(),
        InputError::NoSuchNode(nobody)
    );
    assert_eq!(
        inputs.event(at(0), nobody, Told::Tag(0)).unwrap_err(),
        InputError::NoSuchNode(nobody)
    );
    assert_eq!(
        inputs.event(Time::MAX, n[0], Told::Tag(0)).unwrap_err(),
        InputError::TimeOverflow
    );
    let zero = InputError::ZeroDelay {
        from: n[0],
        to: n[1],
    };
    assert_eq!(inputs.edge(n[0], n[1], Duration::ZERO).unwrap_err(), zero);
    assert_eq!(
        inputs.edge(n[0], n[1], NS).unwrap(),
        (OutEdge(0), InEdge(0))
    );
    assert_eq!(
        inputs.edge(n[0], n[0], NS).unwrap(),
        (OutEdge(1), InEdge(0))
    );
    assert_eq!(
        inputs.edge(n[1], n[0], NS).unwrap(),
        (OutEdge(0), InEdge(1))
    );
}

fn one_step(
    delay_of_edge: Duration,
    step: (Option<OutEdge>, Duration, u32),
) -> Inputs<HandlerNode<Scripted>> {
    let (mut inputs, n) = scripted(2);
    inputs.edge(n[0], n[1], delay_of_edge).unwrap();
    inputs.event(at(1), n[0], Told::Do(vec![step])).unwrap();
    inputs
}

#[test]
fn a_send_needs_an_edge() {
    let edge = OutEdge(1);
    assert_eq!(
        broken(one_step(NS, (Some(edge), NS, 0))),
        Rule::NoSuchEdge(edge)
    );
}

#[test]
fn a_send_waits_the_minimum_of_its_edge() {
    let (edge, delay, minimum) = (OutEdge(0), NS * 2, NS * 3);
    let rule = Rule::ShortDelay {
        edge,
        delay,
        minimum,
    };
    assert_eq!(broken(one_step(minimum, (Some(edge), delay, 0))), rule);
}

#[test]
fn the_minimum_itself_is_enough() {
    let (edge, minimum) = (OutEdge(0), NS * 3);
    assert_eq!(
        finish(one_step(minimum, (Some(edge), minimum, 0)))
            .unwrap()
            .len(),
        1
    );
    let delay = minimum - Duration::from_ps(1);
    let rule = Rule::ShortDelay {
        edge,
        delay,
        minimum,
    };
    assert_eq!(broken(one_step(minimum, (Some(edge), delay, 0))), rule);
    assert_eq!(
        finish(one_step(NS, (None, Duration::from_ps(1), 0)))
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn a_send_cannot_overtake() {
    let (mut inputs, n) = scripted(2);
    let (edge, _) = inputs.edge(n[0], n[1], NS).unwrap();
    let steps = vec![(Some(edge), NS * 9, 1), (Some(edge), NS * 8, 2)];
    inputs.event(at(1), n[0], Told::Do(steps)).unwrap();
    let rule = Rule::OutOfOrder {
        edge,
        arrival: at(9),
        last: at(10),
    };
    let violation = Violation {
        time: at(1),
        node: n[0],
        rule,
    };
    let mut run = Both::new(inputs);
    assert_eq!(run.run(Time::MAX, &mut ()), Err(violation));
    assert_eq!(run.run(Time::MAX, &mut ()), Err(violation));
}

#[test]
fn a_timer_needs_a_delay() {
    assert_eq!(
        broken(one_step(NS, (None, Duration::ZERO, 0))),
        Rule::ZeroTimer
    );
}

#[test]
fn time_ends() {
    // the event of `one_step` is at 1 ns
    let forever = Time::MAX - at(1);
    let last = forever - Duration::from_ps(1);
    for edge in [None, Some(OutEdge(0))] {
        assert_eq!(broken(one_step(NS, (edge, forever, 0))), Rule::TimeOverflow);
        assert_eq!(finish(one_step(NS, (edge, last, 0))).unwrap().len(), 1);
    }
}

struct Ordered {
    last: (Time, NodeId, Source),
    records: u64,
}

impl Sink<Source> for Ordered {
    fn record(&mut self, time: Time, node: NodeId, from: Source) {
        // no edge goes before another
        let from = match from {
            Source::Edge(_) => Source::Edge(InEdge(0)),
            other => other,
        };
        assert!(
            self.last <= (time, node, from),
            "time, then node, then source"
        );
        self.last = (time, node, from);
        self.records += 1;
    }
}

fn chattered(seed: u64) -> (Checksum, u64) {
    let nodes = 200;
    let mut run = Both::with_checksum(chatter(seed, nodes, 4));
    let mut sink = Ordered {
        last: (Time::ZERO, NodeId(0), Source::Input),
        records: 0,
    };
    run.run(Time::MAX, &mut sink).unwrap();
    let sent: u64 = run.nodes().map(|node| node.handler.sent).sum();
    assert_eq!(run.events(), u64::from(nodes) + sent, "every event once");
    assert_eq!(sink.records, run.events());
    (run.checksum().unwrap(), run.events())
}

#[test]
fn every_event_arrives_once_and_in_order() {
    for seed in 0..20 {
        let (_, delivered) = chattered(seed);
        assert!(delivered > 1_000, "seed {seed} delivered {delivered}");
    }
}

#[test]
fn the_same_inputs_give_the_same_checksum() {
    assert_eq!(chattered(7), chattered(7));
    assert_ne!(chattered(7).0, chattered(8).0);
}

/// the same on every machine CI has. a change of the model above changes it
#[test]
fn the_checksum_does_not_depend_on_the_machine() {
    assert_eq!(chattered(1).0.to_string(), "1a9d1066be5c3c79");
}
