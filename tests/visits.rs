//! a node of groups that share nothing can do all of one group before the next, and can be
//! taken in parts. it is then the node that handles one event after the other, whatever the
//! visits

mod common;

use common::Both;
use margay::kernel::{
    Bucket, Delivery, Duration, InboxOf, InputError, Inputs, Node, NodeId, OutEdge, OutboxOf,
    Parallel, Part, Rule, Time, Violation,
};
use std::convert::Infallible;

const GROUPS: u32 = 5;
const LEAST: Duration = Duration::from_ns(50);

/// a group mixes what comes for it into one number, and sends that on over its own edge
#[derive(Clone)]
struct Groups {
    numbers: [u64; GROUPS as usize],
    /// it goes group by group where it can
    divides: bool,
    parts: u32,
}

#[derive(Clone, Copy, Hash)]
struct Token {
    /// that it is for: of the level of the group that sends it, or a higher one
    group: u32,
    /// how far it still goes
    hops: u32,
    number: u64,
}

fn level(group: u32) -> u32 {
    group / 2
}

fn mix(a: u64, b: u64) -> u64 {
    let x = (a ^ b).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x ^ x >> 29
}

impl Groups {
    /// each level is a part, as far as there are parts
    fn part_of(&self, group: u32) -> u32 {
        level(group).min(self.parts - 1)
    }

    /// what the group of a token makes of it: its number, and the token that it sends on
    fn mixes(&mut self, now: Time, from: u32, token: Token) -> (u64, Option<Token>) {
        let number = &mut self.numbers[token.group as usize];
        *number = mix(*number, token.number ^ now.as_ps() ^ u64::from(from));
        let (number, lowest) = (*number, 2 * level(token.group));
        let next = token.hops.checked_sub(1).map(|hops| Token {
            group: lowest + (number >> 40) as u32 % (GROUPS - lowest),
            hops,
            number,
        });
        (number, next)
    }

    fn hear(&mut self, now: Time, from: u32, token: Token, out: &mut OutboxOf<Groups>) {
        let group = token.group;
        let (number, next) = self.mixes(now, from, token);
        // in the lane of the group: the groups do not take turns in time
        out.record(now, group, || (group, number));
        if let Some(next) = next {
            // the delay is that of the edge, so that nothing overtakes
            out.send((now, LEAST), OutEdge(group), &next, None);
        }
    }
}

impl Node for Groups {
    type Message = Token;
    type Body = Infallible;
    type Input = Token;
    type Record = (u32, u64);

    fn visit(&mut self, inbox: &mut InboxOf<Self>, out: &mut OutboxOf<Self>) -> Time {
        let part = inbox.part();
        if self.divides && inbox.can_group() {
            inbox.group_by(GROUPS as usize, |_, token, _| {
                Some(Bucket {
                    group: token.group,
                    kind: token.hops % 3,
                    size: 1,
                })
            });
            while let Some((group, mut tokens)) = inbox.next_group() {
                if self.part_of(group) > part {
                    let tokens = tokens.in_order();
                    tokens.iter().for_each(|delivery| out.pass_on(&delivery));
                    continue;
                }
                for Delivery {
                    time,
                    from,
                    message,
                    ..
                } in tokens.in_order().iter()
                {
                    assert_eq!((message.group, self.part_of(group)), (group, part));
                    self.hear(time, from.0, message, out);
                }
            }
            return Time::MAX;
        }
        inbox.sort();
        loop {
            if inbox.next_input() <= inbox.next_message() {
                let Some((now, token)) = inbox.input() else {
                    return Time::MAX;
                };
                self.hear(now, u32::MAX, token, out);
            } else if let Some(delivery) = inbox.message() {
                let token = delivery.message;
                match self.part_of(token.group) > part {
                    true => out.pass_on(&delivery),
                    false => self.hear(delivery.time, delivery.from.0, token, out),
                }
            }
        }
    }

    fn part(&self, token: &Token) -> Option<u32> {
        Some(self.part_of(token.group))
    }
}

/// `nodes` of them, each with an edge from every group to a node of its own choice
fn inputs(nodes: u32, divides: bool, parts: u32) -> Inputs<Groups> {
    let mut inputs = Inputs::new();
    let node = |number: u32| Groups {
        numbers: [number.into(); GROUPS as usize],
        divides,
        parts,
    };
    for number in 0..nodes {
        let id = inputs.node(node(number)).unwrap();
        inputs.divide(id, parts).unwrap();
    }
    for from in 0..nodes {
        for group in 0..GROUPS {
            let to = NodeId((from * 7 + group * 3 + 1) % nodes);
            let number = node(from).part_of(group);
            let ends = [NodeId(from), to].map(|node| Part { node, number });
            inputs.edge(ends[0], ends[1], LEAST).unwrap();
        }
        for nth in 0..20 {
            let at = Time::ZERO + Duration::from_ps(u64::from(nth * 1_700 + from % 3));
            let token = Token {
                group: nth % GROUPS,
                hops: 15,
                number: u64::from(from * 100 + nth),
            };
            inputs.event(at, NodeId(from), token).unwrap();
        }
    }
    inputs
}

type Trace = Vec<(Time, NodeId, (u32, u64))>;

fn run(inputs: Inputs<Groups>) -> (Trace, u64) {
    let mut run = Both::with_checksum(inputs);
    let mut trace = Vec::new();
    run.run(Time::ZERO + Duration::from_ns(333), &mut trace)
        .unwrap();
    run.run(Time::MAX, &mut trace).unwrap();
    (trace, run.events())
}

#[test]
fn group_by_group_and_part_by_part_is_in_order() {
    for nodes in [1, 2, 9, 40] {
        let in_order = run(inputs(nodes, false, 1));
        assert!(in_order.0.len() > 300, "{} records", in_order.0.len());
        for (divides, parts) in [(true, 1), (false, 2), (true, 2), (false, 3), (true, 3)] {
            let other = run(inputs(nodes, divides, parts));
            assert!(in_order == other, "{nodes} nodes in {parts} parts");
        }
    }
}

/// a rack: two hosts at a switch, and one more switch behind it. `parts`: of the first one
fn rack(parts: u32) -> Inputs<Groups> {
    let mut inputs = Inputs::new();
    let mut node = |parts| {
        let numbers = [0; GROUPS as usize];
        let id = inputs.node(Groups {
            numbers,
            divides: true,
            parts,
        });
        inputs.divide(id.unwrap(), parts).unwrap();
        id.unwrap()
    };
    let (leaf, hosts, spine) = (node(parts), [node(1), node(1)], node(1));
    let [up, down] = [0, parts - 1].map(|number| Part { node: leaf, number });
    let (long, short) = (Duration::from_ns(400), Duration::from_ns(10));
    for host in hosts {
        inputs.edge(host, up, long).unwrap();
        inputs.edge(down, host, long).unwrap();
    }
    inputs.edge(up, spine, short).unwrap();
    inputs.edge(spine, down, short).unwrap();
    inputs
}

#[test]
fn a_loop_that_no_message_takes_does_not_shorten_a_pass() {
    let lookahead = |parts| Parallel::new(rack(parts), 1).lookahead();
    assert_eq!(lookahead(1), Duration::from_ns(20));
    assert_eq!(lookahead(2), Duration::from_ns(800));
}

#[test]
fn a_part_has_its_own_edges() {
    let mut inputs = rack(2);
    let leaf = NodeId(0);
    let part = Part {
        node: leaf,
        number: 2,
    };
    let refused = inputs.edge(part, leaf, LEAST);
    assert_eq!(refused, Err(InputError::NoSuchPart(part)));
    assert_eq!(inputs.divide(leaf, 3), Err(InputError::HasEdges(leaf)));
    // the token is for the first part, and its group has the edge of the second
    let token = |group| Token {
        group,
        hops: 1,
        number: 0,
    };
    inputs.event(Time::ZERO, leaf, token(0)).unwrap();
    let broken = Both::new(inputs).run(Time::MAX, &mut ());
    let rule = Rule::NoSuchEdge(OutEdge(0));
    let time = Time::ZERO;
    let node = leaf;
    assert_eq!(broken, Err(Violation { time, node, rule }));
}

/// each part writes down when it is given something
#[derive(Clone)]
struct Parts;

impl Node for Parts {
    type Message = ();
    type Body = Infallible;
    /// the part it is for, or none
    type Input = Option<u32>;
    type Record = u32;

    fn visit(&mut self, inbox: &mut InboxOf<Self>, out: &mut OutboxOf<Self>) -> Time {
        let part = inbox.part();
        while let Some((now, _)) = inbox.input() {
            out.record(now, part, || part);
        }
        Time::MAX
    }

    fn part(&self, part: &Option<u32>) -> Option<u32> {
        *part
    }
}

#[test]
fn an_input_is_for_one_part_or_for_all() {
    let at = |ps| Time::ZERO + Duration::from_ps(ps);
    let mut inputs = Inputs::new();
    let node = inputs.node(Parts).unwrap();
    inputs.divide(node, 3).unwrap();
    inputs.event(at(1), node, Some(1)).unwrap();
    inputs.event(at(2), node, None).unwrap();
    let part = Part { node, number: 3 };
    let refused = Err(InputError::NoSuchPart(part));
    assert_eq!(inputs.event(at(2), node, Some(3)), refused);
    let (mut run, mut trace) = (Both::with_checksum(inputs), Vec::new());
    run.run(at(2), &mut trace).unwrap();
    assert_eq!(run.event(at(4), node, Some(3)), refused);
    run.event(at(3), node, None).unwrap();
    run.event(at(4), node, Some(2)).unwrap();
    run.run(Time::MAX, &mut trace).unwrap();
    let heard: Vec<_> = trace
        .iter()
        .map(|(time, _, part)| (time.as_ps(), *part))
        .collect();
    let all = [
        (1, 1),
        (2, 0),
        (2, 1),
        (2, 2),
        (3, 0),
        (3, 1),
        (3, 2),
        (4, 2),
    ];
    assert_eq!((heard, run.events()), (all.to_vec(), 8));
}

/// sends what it gets on over its only edge, all of a visit at once where it can. the last of
/// them writes it down
#[derive(Clone)]
struct Line {
    is_last: bool,
    /// it says another time at which this message left
    lies_of: Option<(u64, Lie)>,
}

type Lie = fn(Time) -> Time;

/// with any delay it is an early time in 64 bits
const LAST: Time = Time::from_ps(u64::MAX);

impl Line {
    fn left(&self, nth: u64, now: Time) -> Time {
        match self.lies_of {
            Some((of, lie)) if of == nth => lie(now),
            _ => now,
        }
    }
}

impl Node for Line {
    /// its number, and how long the next node is to let it take
    type Message = (u64, Duration);
    type Body = Infallible;
    /// how long each message takes, and how long from the next node on
    type Input = Vec<[Duration; 2]>;
    type Record = u64;

    fn visit(&mut self, inbox: &mut InboxOf<Self>, out: &mut OutboxOf<Self>) -> Time {
        let edge = OutEdge(0);
        while let Some((now, messages)) = inbox.input() {
            for (nth, [here, there]) in (0..).zip(messages) {
                out.send((now, here), edge, &(nth, there), None);
            }
        }
        if !self.is_last && inbox.can_group() {
            inbox.group_by(1, |_, _, _| {
                Some(Bucket {
                    group: 0,
                    kind: 0,
                    size: 1,
                })
            });
            if let Some((_, messages)) = inbox.next_group() {
                out.send_line(
                    edge,
                    &messages,
                    messages.keys(0),
                    |(came, _), (nth, takes)| Some((self.left(*nth, came), *takes)),
                );
            }
            return Time::MAX;
        }
        inbox.sort();
        while let Some(Delivery {
            time,
            message: (nth, takes),
            ..
        }) = inbox.message()
        {
            if self.is_last {
                out.record(time, 0, || nth);
            } else {
                let left = self.left(nth, time);
                out.send((left, takes), edge, &(nth, takes), None);
            }
        }
        Time::MAX
    }
}

/// over one pass and many, and where one of them breaks a rule
#[test]
fn messages_sent_on_at_once_are_the_same_as_one_by_one() {
    let mut broken = 0;
    for seed in 0..400 {
        let mut inputs = Inputs::new();
        let lies_of = None;
        let node = |is_last| inputs.node(Line { is_last, lies_of }).unwrap();
        let [a, b, c] = [false, false, true].map(node);
        for (from, to) in [(a, b), (b, c), (c, a)] {
            inputs.edge(from, to, LEAST).unwrap();
        }
        let (mut random, mut now) = (seed, 0);
        // arrival of the last message at the next node, and at the last
        let (mut there, mut end) = (0u64, 0u64);
        let mut below = |most: u64| {
            random = mix(random, 1);
            (random >> 20) % most
        };
        for _ in 0..12 {
            now += below(400_000);
            let messages = (0..below(60)).map(|_| {
                there = there.max(now + LEAST.as_ps()) + below(20_000);
                let (least, most) = (there + LEAST.as_ps(), if below(50) == 0 { 90 } else { 0 });
                end = match below(900) {
                    0 => least - 1,
                    1 => end.max(least + 1) - 1,
                    _ => end.max(least) + below(20_000) + most * 1_000_000,
                };
                [there - now, end - there].map(Duration::from_ps)
            });
            let messages = messages.collect();
            inputs.event(Time::from_ps(now), a, messages).unwrap();
        }
        let mut run = Both::with_checksum(inputs);
        broken += u32::from(run.run(Time::MAX, &mut Vec::new()).is_err());
    }
    assert!((50..350).contains(&broken), "{broken} broke a rule");
}

/// of 8 messages that come 1 ns apart from 60 ns on, within a pass, the second node lies about
/// one
fn with_a_lie(nth: u64, lie: Lie) -> (Both<Line>, NodeId) {
    let mut inputs = Inputs::new();
    let node = |(is_last, lies_of)| inputs.node(Line { is_last, lies_of }).unwrap();
    let [a, b, c] = [(false, None), (false, Some((nth, lie))), (true, None)].map(node);
    for (from, to) in [(a, b), (b, c), (c, a)] {
        inputs.edge(from, to, LEAST).unwrap();
    }
    let messages = (60..68).map(|ns| [Duration::from_ns(ns), LEAST]);
    inputs.event(Time::ZERO, a, messages.collect()).unwrap();
    (Both::with_checksum(inputs), b)
}

/// what is written down before a violation that says it is the last depends on how far each
/// executor is
#[test]
fn no_message_leaves_after_the_end_of_time() {
    for nth in 0..8 {
        let (mut run, node) = with_a_lie(nth, |_| LAST);
        let violation = Violation {
            time: LAST,
            node,
            rule: Rule::TimeOverflow,
        };
        assert_eq!(run.run(Time::MAX, &mut ()), Err(violation));
    }
}

#[test]
fn no_message_leaves_before_it_came() {
    let lies: [Lie; 2] = [|came| Time::from_ps(came.as_ps() - 1), |_| Time::ZERO];
    for (nth, lie) in (0..8).flat_map(|nth| lies.map(|lie| (nth, lie))) {
        let (mut run, node) = with_a_lie(nth, lie);
        let time = Time::from_ps(60_000 + 1_000 * nth);
        let violation = Violation {
            time,
            node,
            rule: Rule::Past(lie(time)),
        };
        assert_eq!(run.run(Time::MAX, &mut Vec::new()), Err(violation));
    }
}

/// has a deadline, which all that comes puts off, as an ACK does an RTO
#[derive(Clone)]
struct Patient(Time);

const PATIENCE: Duration = Duration::from_ns(900);

impl Node for Patient {
    type Message = ();
    type Body = Infallible;
    type Input = ();
    type Record = &'static str;

    fn visit(&mut self, inbox: &mut InboxOf<Self>, out: &mut OutboxOf<Self>) -> Time {
        inbox.sort();
        let least = inbox.next_input().min(inbox.next_message()).min(self.0);
        assert!(least <= inbox.until(), "visited for nothing");
        loop {
            let (input, message) = (inbox.next_input(), inbox.next_message());
            let now = input.min(message).min(self.0);
            if now > inbox.until() {
                return self.0;
            }
            if now == self.0 {
                out.count_event(now);
                out.record(now, 0, || "too late");
                self.0 = Time::MAX;
                continue;
            }
            if now == input {
                inbox.input();
                out.send((now, LEAST), OutEdge(0), &(), None);
            } else {
                inbox.message();
                out.record(now, 0, || "in time");
            }
            self.0 = now + PATIENCE;
        }
    }
}

#[test]
fn a_deadline_that_moves_is_kept_wherever_a_run_stops() {
    let mut inputs = Inputs::new();
    let [a, b] = [(); 2].map(|()| inputs.node(Patient(Time::MAX)).unwrap());
    inputs.edge(a, b, LEAST).unwrap();
    inputs.edge(b, a, LEAST).unwrap();
    let mut at = Time::ZERO;
    for nth in 0..200 {
        at = at + Duration::from_ps(mix(nth, 1) % 1_200_000);
        inputs.event(at, a, ()).unwrap();
    }
    for step in [Duration::from_ps(7_001), Duration::from_us(300)] {
        let mut run = Both::new(inputs.clone());
        let (mut stop, mut trace) = (Time::ZERO, Vec::new());
        while run.next_event().is_some() {
            stop = stop + step;
            run.run(stop, &mut trace).unwrap();
        }
        let late = trace.iter().filter(|(.., what)| *what == "too late");
        assert!(late.count() > 20);
    }
}
