//! what the test files share. each uses a part of it
#![allow(dead_code)]

use margay::kernel::{
    Checksum, Delivery, Duration, EffectsOf, Handler, HandlerNode, InEdge, InputError, Inputs,
    Node, NodeId, OutEdge, Parallel, Sequential, Sink, Time, Violation,
};
use std::fmt::Debug;

/// where an event came from. simultaneous events of a node arrive in this order
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Source {
    Input,
    Edge(InEdge),
    Timer,
}

/// one run on every executor. `Sequential` answers; the others must agree
pub struct Both<N: Node> {
    one: Sequential<N>,
    many: Vec<Parallel<N>>,
    /// calls of `run`
    runs: u32,
}

impl<N: Node + Clone> Clone for Both<N>
where
    N::Body: Clone,
    N::Input: Clone,
{
    fn clone(&self) -> Both<N> {
        Both {
            one: self.one.clone(),
            many: self.many.clone(),
            runs: self.runs,
        }
    }
}

impl<N> Both<N>
where
    N: Node + Clone + Send,
    N::Message: Send,
    N::Body: Clone + Send,
    N::Input: Clone + Send,
    N::Record: Clone + Send + PartialEq + Debug,
{
    pub fn new(inputs: Inputs<N>) -> Both<N> {
        Both::on(inputs, &[1, 2, 3])
    }

    pub fn with_checksum(inputs: Inputs<N>) -> Both<N> {
        Both {
            many: [1, 2, 3]
                .map(|threads| Parallel::with_checksum(inputs.clone(), threads))
                .into(),
            one: Sequential::with_checksum(inputs),
            runs: 0,
        }
    }

    /// `Parallel` on each of these numbers of threads
    pub fn on(inputs: Inputs<N>, threads: &[usize]) -> Both<N> {
        let parallel = |threads: &usize| Parallel::with_checksum(inputs.clone(), *threads);
        Both {
            many: threads.iter().map(parallel).collect(),
            one: Sequential::with_checksum(inputs),
            runs: 0,
        }
    }

    pub fn run(&mut self, until: Time, sink: &mut impl Sink<N::Record>) -> Result<(), Violation> {
        self.runs += 1;
        let keeps = sink.keeps();
        let mut trace = Vec::new();
        let outcome = match keeps {
            true => self.one.run(until, &mut trace),
            false => self.one.run(until, &mut ()),
        };
        for other in &mut self.many {
            let mut same = Vec::new();
            let got = match keeps {
                true => other.run(until, &mut same),
                false => other.run(until, &mut ()),
            };
            let threads = other.threads();
            assert_eq!(got, outcome, "outcome on {threads} threads");
            if same != trace {
                let records = same.len().max(trace.len());
                let at = (0..records).find(|at| same.get(*at) != trace.get(*at));
                let [got, right] = [&same, &trace].map(|all| all.get(at.unwrap()));
                panic!("on {threads} threads record {at:?} is {got:?}, not {right:?}");
            }
            // a broken run answers for nothing but its violation and its trace
            if outcome.is_ok() {
                assert_eq!(
                    (other.now(), other.next_event(), other.events()),
                    (self.one.now(), self.one.next_event(), self.one.events()),
                    "on {threads} threads"
                );
                assert_eq!(
                    other.checksum(),
                    self.one.checksum(),
                    "on {threads} threads"
                );
            }
            // from every second stop on the copy runs
            if self.runs.is_multiple_of(2) {
                *other = other.clone();
            }
        }
        for (time, node, record) in trace {
            sink.record(time, node, record);
        }
        outcome
    }

    pub fn event(&mut self, time: Time, node: NodeId, input: N::Input) -> Result<(), InputError> {
        let outcome = self.one.event(time, node, input.clone());
        for other in &mut self.many {
            assert_eq!(other.event(time, node, input.clone()), outcome);
        }
        outcome
    }

    pub fn now(&self) -> Time {
        self.one.now()
    }

    pub fn next_event(&self) -> Option<Time> {
        self.one.next_event()
    }

    pub fn events(&self) -> u64 {
        self.one.events()
    }

    pub fn checksum(&self) -> Option<Checksum> {
        self.one.checksum()
    }

    pub fn node(&self, id: NodeId) -> &N {
        self.one.node(id)
    }

    pub fn nodes(&self) -> impl Iterator<Item = &N> {
        self.one.nodes()
    }

    /// what `of` says of each node, by every executor the same
    pub fn each<T: PartialEq + Debug>(&self, of: impl Fn(&N) -> T) -> Vec<T> {
        let each: Vec<T> = self.one.nodes().map(&of).collect();
        for other in &self.many {
            let same: Vec<T> = other.nodes().map(&of).collect();
            assert_eq!(same, each, "on {} threads", other.threads());
        }
        each
    }

    /// phases of a pass of `Parallel`, and how far it goes
    pub fn pass(&self) -> (usize, Duration) {
        (self.many[0].phases(), self.many[0].lookahead())
    }
}

/// sends at random and checks what it receives
#[derive(Clone)]
pub struct Chatty {
    random: u64,
    /// per outgoing edge: minimum delay, last arrival, sends so far
    out: Vec<(Duration, Time, u64)>,
    /// per incoming edge: sends seen so far
    seen: Vec<u64>,
    pub sent: u64,
    /// after this many sends, breaks a rule
    breaks: Option<(u64, Break)>,
}

/// a rule of the kernel to break
#[derive(Clone, Copy, Debug)]
pub enum Break {
    NoSuchEdge,
    ShortDelay,
    OutOfOrder,
    ZeroTimer,
    TimeOverflow,
}

#[derive(Clone, Copy, Hash)]
pub struct Word {
    sent: Time,
    delay: Duration,
    /// place among the sends of its edge, or zero for a timer
    count: u64,
    hops_left: u32,
}

impl Word {
    /// an input event of this time
    pub fn at(sent: Time) -> Word {
        Word {
            sent,
            delay: Duration::ZERO,
            count: 0,
            hops_left: 40,
        }
    }
}

impl Chatty {
    fn random(&mut self, below: u64) -> u64 {
        self.random = self.random.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut x = self.random;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (x ^ (x >> 31)) % below
    }

    fn misbehave(&mut self, now: Time, rule: Break, out: &mut EffectsOf<Chatty>) {
        let word = |delay| Word {
            sent: now,
            delay,
            count: 0,
            hops_left: 0,
        };
        let (minimum, last, _) = self.out[0];
        let late = (now + minimum + Duration::from_ps(700)).max(last) - now;
        let ps = Duration::from_ps;
        match rule {
            Break::NoSuchEdge => {
                let edge = OutEdge(self.out.len() as u32);
                out.send(edge, minimum, word(minimum), None);
            }
            Break::ShortDelay => out.send(OutEdge(0), minimum - ps(1), word(minimum), None),
            Break::OutOfOrder => {
                out.send(OutEdge(0), late, word(late), None);
                out.send(OutEdge(0), late - ps(1), word(late), None);
            }
            Break::ZeroTimer => out.timer(Duration::ZERO, word(minimum)),
            Break::TimeOverflow => out.timer(ps(u64::MAX), word(minimum)),
        }
    }
}

impl Handler for Chatty {
    type Message = Word;
    /// of every second message, how many there were before it
    type Body = u64;
    type Timer = Word;
    type Input = Word;
    type Record = Source;

    fn message(&mut self, delivery: &Delivery<Word>, out: &mut EffectsOf<Chatty>) {
        let body = delivery.body.map(|slot| out.bodies().take(slot));
        let count = delivery.message.count;
        assert_eq!(
            body,
            count.is_multiple_of(2).then_some(count),
            "its own body"
        );
        self.heard(
            delivery.time,
            Source::Edge(delivery.from),
            delivery.message,
            out,
        )
    }

    fn timer(&mut self, now: Time, word: Word, out: &mut EffectsOf<Chatty>) {
        self.heard(now, Source::Timer, word, out)
    }

    fn input(&mut self, now: Time, word: Word, out: &mut EffectsOf<Chatty>) {
        self.heard(now, Source::Input, word, out)
    }
}

impl Chatty {
    fn heard(&mut self, now: Time, from: Source, word: Word, out: &mut EffectsOf<Chatty>) {
        assert_eq!(now, word.sent + word.delay, "arrived when promised");
        if let Source::Edge(edge) = from {
            let seen = &mut self.seen[edge.0 as usize];
            *seen += 1;
            assert_eq!(
                word.count, *seen,
                "once each, in the order sent: edge {} at {now}, sent {}",
                edge.0, word.sent
            );
        }
        out.record(|| from);
        if let Some((_, rule)) = self.breaks.filter(|(after, _)| self.sent >= *after) {
            return self.misbehave(now, rule, out);
        }
        if word.hops_left == 0 {
            return;
        }
        for _ in 0..self.random(3) {
            let hops_left = word.hops_left - 1;
            self.sent += 1;
            let choice = self.random(self.out.len() as u64 + 1) as usize;
            // a third of the sends tie with the one before
            let jitter = Duration::from_ps(self.random(3) / 2 * 700);
            let Some((minimum, last, count)) = self.out.get_mut(choice) else {
                let delay = Duration::from_ps(1 + self.random(50_000));
                out.timer(
                    delay,
                    Word {
                        sent: now,
                        delay,
                        count: 0,
                        hops_left,
                    },
                );
                continue;
            };
            let arrival = (now + *minimum + jitter).max(*last);
            (*last, *count) = (arrival, *count + 1);
            let (delay, count) = (arrival - now, *count);
            let word = Word {
                sent: now,
                delay,
                count,
                hops_left,
            };
            let body = (count % 2 == 0).then(|| out.bodies().put(count));
            out.send(OutEdge(choice as u32), delay, word, body);
        }
    }
}

/// a random graph of `nodes` nodes, each with `degree` outgoing edges and one input event
pub fn chatter(seed: u64, nodes: u32, degree: u32) -> Inputs<HandlerNode<Chatty>> {
    let delay = |_, _, drawn| Duration::from_ps(1 + drawn);
    chatter_with(seed, nodes, degree, delay, |_| None)
}

/// the same, with the minimum delay of each edge from its ends and a number
/// drawn below 2000, and nodes that break a rule after some sends
pub fn chatter_with(
    seed: u64,
    nodes: u32,
    degree: u32,
    delay: impl Fn(u32, u32, u64) -> Duration,
    breaks: impl Fn(u32) -> Option<(u64, Break)>,
) -> Inputs<HandlerNode<Chatty>> {
    let mut dice = Chatty {
        random: seed,
        out: vec![],
        seen: vec![],
        sent: 0,
        breaks: None,
    };
    let mut inputs = Inputs::new();
    let edges: Vec<Vec<(u32, Duration)>> = (0..nodes)
        .map(|from| {
            (0..degree)
                .map(|_| {
                    let to = dice.random(nodes.into()) as u32;
                    (to, delay(from, to, dice.random(2_000)))
                })
                .collect()
        })
        .collect();
    let mut fan_in = vec![0; nodes as usize];
    edges
        .iter()
        .flatten()
        .for_each(|(to, _)| fan_in[*to as usize] += 1);
    for (node, edges) in edges.iter().enumerate() {
        let chatty = Chatty {
            random: dice.random(u64::MAX),
            out: edges
                .iter()
                .map(|(_, minimum)| (*minimum, Time::ZERO, 0))
                .collect(),
            seen: vec![0; fan_in[node]],
            sent: 0,
            breaks: breaks(node as u32),
        };
        inputs.node(HandlerNode::new(chatty)).unwrap();
    }
    for (from, edges) in (0..).zip(&edges) {
        for (to, minimum) in edges {
            inputs.edge(NodeId(from), NodeId(*to), *minimum).unwrap();
        }
        // many nodes start in the same picosecond
        let sent = Time::from_ps(dice.random(4) * 1_000);
        inputs.event(sent, NodeId(from), Word::at(sent)).unwrap();
    }
    inputs
}
