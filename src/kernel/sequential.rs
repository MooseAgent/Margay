//! the definition of a run: what is due first happens first, one node and one time after the
//! other. what `Parallel` is tested against, and slower

use super::checksum::{Checksum, Checksums};
use super::edges::Edges;
use super::error::{InputError, Violation};
use super::inbox::{Inbox, Item, Order};
use super::inputs::{Inputs, Settled, meant, own_parts};
use super::mailboxes::{EventQueue, Mailboxes, NEVER};
use super::node::{At, Node, NodeId, Outbox, OutboxOf};
use super::ties::Codes;
use super::time::Time;
use super::trace::Sink;
use std::collections::VecDeque;

/// visits a node for each time at which something is due there, in order of time and node, and
/// each of its parts by itself
pub struct Sequential<N: Node> {
    nodes: Vec<N>,
    out: OutboxOf<N>,
    /// all parts, those of a node next to each other. and by node, its first
    parts: Vec<At>,
    first: Vec<u32>,
    /// by node, how many edges lead to it
    fan_in: Vec<u32>,
    /// by part, those not yet given
    inputs: Vec<VecDeque<(u64, N::Input)>>,
    /// by part: when it has something to do though no message comes
    next: Vec<u64>,
    checksums: Option<Checksums>,
    /// of a visit, for their memory
    items: Vec<Item<N::Message>>,
    order: Order,
    settled: Settled,
    stopped: Option<Violation>,
}

impl<N: Node> Sequential<N> {
    pub fn new(inputs: Inputs<N>) -> Sequential<N> {
        Sequential::start(inputs, false)
    }

    /// the same run, hashing all that the nodes are given
    pub fn with_checksum(inputs: Inputs<N>) -> Sequential<N> {
        Sequential::start(inputs, true)
    }

    fn start(inputs: Inputs<N>, checksum: bool) -> Sequential<N> {
        let sealed = inputs.seal();
        let count = sealed.parts.len();
        let (mut edges, mut first, mut parts) = (Edges::default(), Vec::new(), Vec::new());
        for (place, part) in (0..).zip(&sealed.parts) {
            if part.number == 0 {
                let own = edges.node(sealed.edges(part.node), |part| part);
                first.push((place, own));
            }
            parts.push(At {
                part: *part,
                place,
                next: sealed.next(place),
                edges: first.last().map_or(0, |(_, own)| *own),
            });
        }
        let mut run = Sequential {
            checksums: checksum.then(|| Checksums::new(count)),
            nodes: sealed.nodes,
            out: Outbox::new(edges, Mailboxes::none(), Some(EventQueue::new())),
            parts,
            first: first.into_iter().map(|(place, _)| place).collect(),
            fan_in: sealed.fan_in,
            inputs: (0..count).map(|_| VecDeque::new()).collect(),
            next: vec![NEVER; count],
            items: Vec::new(),
            order: Order::default(),
            settled: Settled::NOTHING,
            stopped: None,
        };
        for (time, part, input) in sealed.events {
            run.inputs[part as usize].push_back((time, input));
            run.wake(part, time.min(run.next[part as usize]));
        }
        run
    }

    /// the part has something to do at `time`, and at no other time that was said before
    fn wake(&mut self, part: u32, time: u64) {
        let before = std::mem::replace(&mut self.next[part as usize], time);
        if let Some(queue) = &mut self.out.queue {
            if time != before && time < NEVER {
                queue.schedule(part, time);
            }
            queue.drop_stale(&self.next);
        }
    }

    fn least(&self) -> Option<(u64, u32)> {
        self.out.queue.as_ref()?.peek()
    }

    /// does all that is due up to and including `until`, and that is settled then: `now` is
    /// `until`, and an input has to come later. with `Time::MAX` it goes on until nothing is left,
    /// and `now` is the time of the last event
    pub fn run(&mut self, until: Time, sink: &mut impl Sink<N::Record>) -> Result<(), Violation> {
        self.out.recording = sink.keeps();
        while self.stopped.is_none() {
            let Some((time, part)) = self.least().filter(|least| least.0 <= until.as_ps()) else {
                break;
            };
            self.visit(time, part);
            self.out.records.sort_by_key(|(.., lane, _)| *lane);
            for (time, part, _, record) in self.out.records.drain(..) {
                sink.record(Time::from_ps(time), part.node, record);
            }
        }
        if let Some(violation) = self.stopped {
            return Err(violation);
        }
        let last = (self.events() > 0).then_some(self.out.last);
        self.settled.reach(until, last);
        Ok(())
    }

    fn visit(&mut self, time: u64, part: u32) {
        let at = part as usize;
        if self.next[at] <= time {
            self.next[at] = NEVER;
        }
        let Sequential {
            nodes,
            out,
            parts,
            fan_in,
            inputs,
            checksums,
            items,
            order,
            ..
        } = self;
        let node = parts[at].part.node;
        if let Some(queue) = &mut out.queue {
            queue.pop_messages((time, part), items);
        }
        // in order, as from one edge
        let given = (time, &mut items[..], 1);
        let input = inputs[at].front().map_or(NEVER, |(time, _)| *time);
        let inputs = &mut inputs[at];
        let (this, times) = (parts[at], (time, time));
        let order = (Codes::new(fan_in[node.0 as usize]), order);
        let mut inbox = Inbox::new(this.part.number, times, (inputs, input), given, order);
        if let Some(checksums) = checksums {
            inbox.hash(checksums, at, &out.bodies);
        }
        out.begin(time, this);
        let next = nodes[node.0 as usize].visit(&mut inbox, out).as_ps();
        out.came(inbox.came());
        if let Some((now, rule)) = out.violation {
            out.records.clear();
            self.stopped = Some(Violation {
                time: Time::from_ps(now),
                node,
                rule,
            });
            return;
        }
        assert!(
            inbox.is_empty() && next > time,
            "a node does all that is due"
        );
        let input = inputs.front().map_or(NEVER, |(time, _)| *time);
        self.wake(part, next.min(input));
    }

    /// one more input, later than `now`. the same as if it had been given at the start, after the
    /// others of its node at that time
    pub fn event(&mut self, time: Time, node: NodeId, input: N::Input) -> Result<(), InputError> {
        let parts = own_parts(&self.first, self.parts.len(), node)?;
        let parts = meant(parts, (node, &self.nodes[node.0 as usize]), &input)?;
        let time = self.settled.instant(time)?;
        for part in parts {
            let inputs = &mut self.inputs[part];
            let at = inputs.partition_point(|(other, _)| *other <= time);
            inputs.insert(at, (time, input.clone()));
            self.wake(part as u32, time.min(self.next[part]));
        }
        Ok(())
    }

    /// all up to and including this has happened
    pub fn now(&self) -> Time {
        self.settled.now()
    }

    /// nothing happens before this, and nothing at all without one
    pub fn next_event(&self) -> Option<Time> {
        self.least().map(|(time, _)| Time::from_ps(time))
    }

    /// inputs and messages that nodes were given, and what they did beside that
    pub fn events(&self) -> u64 {
        self.out.events
    }

    pub fn node(&self, id: NodeId) -> &N {
        &self.nodes[id.0 as usize]
    }

    /// in the order added
    pub fn nodes(&self) -> impl Iterator<Item = &N> {
        self.nodes.iter()
    }

    /// `None` unless made by `with_checksum`
    pub fn checksum(&self) -> Option<Checksum> {
        let checksums = self.checksums.as_ref()?;
        Some(Checksums::total(checksums.chains().iter().copied()))
    }
}

/// a copy goes on as the run would
impl<N: Node + Clone> Clone for Sequential<N>
where
    N::Body: Clone,
    N::Input: Clone,
{
    fn clone(&self) -> Sequential<N> {
        Sequential {
            nodes: self.nodes.clone(),
            out: self.out.copy(),
            parts: self.parts.clone(),
            first: self.first.clone(),
            fan_in: self.fan_in.clone(),
            inputs: self.inputs.clone(),
            next: self.next.clone(),
            checksums: self.checksums.clone(),
            items: Vec::new(),
            order: Order::default(),
            settled: self.settled,
            stopped: self.stopped,
        }
    }
}
