//! what a model implements, and all a node can do

use super::bounds::{END, is_from};
use super::edges::Edges;
use super::error::Rule;
use super::inbox::{Delivery, Inbox, Item};
use super::mailboxes::{EventQueue, Mailboxes, PassSlot};
use super::store::{Slot, Store};
use super::time::{Duration, Time};
use std::hash::Hash;

/// in the order nodes were added
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct NodeId(pub u32);

/// of a node, which `Inputs::divide` can give several. what changes in one must not matter to
/// another
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Part {
    pub node: NodeId,
    pub number: u32,
}

/// the first part, for most nodes the only one
impl From<NodeId> for Part {
    fn from(node: NodeId) -> Part {
        Part { node, number: 0 }
    }
}

/// in the order the node's incoming edges were added
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct InEdge(pub u32);

/// in the order the node's outgoing edges were added
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct OutEdge(pub u32);

/// unit of state. a run visits it whenever something is due at it, and it then does all that
/// is due, in order of time. what it does must not depend on where the visits end: two that
/// follow each other do what one does that goes as far. nor on anything but `self` and what
/// the visit gives. `HandlerNode` is a node that keeps to this
pub trait Node {
    /// what crosses an edge. the kernel never reads it, the checksum hashes it
    type Message: Copy + Hash;
    /// the part of a message that stays in one place while it moves from node to node
    type Body: Hash;
    /// what a run is given before it starts, or between two calls of `run`
    type Input: Hash + Clone;
    /// entry of the trace
    type Record;

    /// does all that is due at one part (`inbox.part()`) up to and including `inbox.until()`.
    /// returns when it next has something to do if nothing comes in, a later time, and
    /// `Time::MAX` for never
    fn visit(&mut self, inbox: &mut InboxOf<Self>, out: &mut OutboxOf<Self>) -> Time;

    /// the part that an input is for. with none each part gets a copy, which is an event
    fn part(&self, _input: &Self::Input) -> Option<u32> {
        Some(0)
    }

    /// whether it can be given that. a run refuses other inputs. it asks ahead of time, so the
    /// answer cannot depend on what events change
    fn accepts(&self, _input: &Self::Input) -> bool {
        true
    }
}

pub type InboxOf<'a, N> = Inbox<'a, <N as Node>::Message, <N as Node>::Input>;
pub type OutboxOf<N> = Outbox<<N as Node>::Message, <N as Node>::Body, <N as Node>::Record>;

/// where the effects of a visit go. an effect that breaks a rule ends the run, and what the
/// node does after it has no effect
pub struct Outbox<M, B, R> {
    pub bodies: Store<B>,
    /// no message that leaves before this is one of the visit. `OVER` once a rule is broken
    pub(super) from: u64,
    pub(super) edges: Edges,
    /// what is to come, of `Parallel`, and of `Sequential`
    pub(super) mailboxes: Mailboxes<M, B>,
    pub(super) queue: Option<EventQueue<M>>,
    pub(super) records: Vec<Entry<R>>,
    pub(super) recording: bool,
    pub(super) violation: Option<(u64, Rule)>,
    /// time of the last event, and how many there were
    pub(super) last: u64,
    pub(super) events: u64,
    /// what is being visited, and the first time that it has not run to before
    pub(super) at: At,
    began: u64,
}

/// what an executor knows of a part
#[derive(Clone, Copy)]
pub(super) struct At {
    pub(super) part: Part,
    /// its place among those of its thread, and that of the next part of the node, if any
    pub(super) place: u32,
    pub(super) next: Option<u32>,
    /// where the edges of its node begin (`Edges::node`)
    pub(super) edges: u32,
}

/// with its time, its part, and its lane there
pub(super) type Entry<R> = (u64, Part, u32, R);

/// `Outbox::from` when nothing counts any more
const OVER: u64 = END - 1;

impl<M: Copy, B, R> Outbox<M, B, R> {
    pub(super) fn new(
        edges: Edges,
        mailboxes: Mailboxes<M, B>,
        queue: Option<EventQueue<M>>,
    ) -> Outbox<M, B, R> {
        Outbox {
            bodies: Store::default(),
            edges,
            mailboxes,
            queue,
            records: Vec::new(),
            recording: false,
            violation: None,
            last: 0,
            events: 0,
            at: At {
                part: NodeId(0).into(),
                place: 0,
                next: None,
                edges: 0,
            },
            began: 0,
            from: 0,
        }
    }

    pub(super) fn begin_pass(&mut self, pass: u64) {
        self.mailboxes.begin_pass(pass, &mut self.edges);
    }

    #[inline(always)]
    pub(super) fn begin(&mut self, from: u64, at: At) {
        (self.from, self.began, self.at) = (from, from, at);
    }

    /// `message` leaves at `now`, a time of this visit, and arrives after `delay`: that is the
    /// edge's minimum or more, and no earlier than the last over this edge
    #[inline(always)]
    pub fn send(
        &mut self,
        (now, delay): (Time, Duration),
        edge: OutEdge,
        message: &M,
        body: Option<Slot>,
    ) {
        let times = (now.as_ps(), delay.as_ps());
        if self.allows(times.0)
            && let Some(edge) = self.edges.send_near(&self.at, edge, times)
            && let Some(next) = self.mailboxes.next(edge.slot)
        {
            *next = Item {
                time: edge.last as u32,
                code: edge.code,
                body,
                message: *message,
            };
            return;
        }
        self.send_first((now, delay), edge, message, body);
    }

    /// whether what the node does at `now` counts
    #[inline(always)]
    pub(super) fn allows(&self, now: u64) -> bool {
        is_from(self.from, now)
    }

    /// a message that does not go where the last one over its edge went, or not at all
    #[inline(never)]
    pub(super) fn send_first(
        &mut self,
        (now, delay): (Time, Duration),
        edge: OutEdge,
        message: &M,
        body: Option<Slot>,
    ) {
        let times = (now.as_ps(), delay.as_ps());
        if !self.allows(times.0) {
            return self.refuse(times, edge);
        }
        let edge = match self.edges.send(&self.at, edge, times) {
            Ok(edge) => edge,
            Err(rule) => return self.breaks(times.0, rule),
        };
        let (to, time, code) = (edge.to, edge.last, edge.code);
        let item = || Item {
            time: time as u32,
            code,
            body,
            message: *message,
        };
        let near = match self.queue {
            None => self.mailboxes.slot_for(to, time),
            Some(_) => None,
        };
        if let Some(PassSlot { pass, slot, until }) = near {
            (edge.slot, edge.until) = (slot, until);
            match self.mailboxes.next(slot) {
                Some(next) => *next = item(),
                None => self.mailboxes.add_first((to, pass, slot), &item()),
            }
        } else if let Some(queue) = &mut self.queue {
            queue.push(to, time, item());
        } else {
            self.mailboxes.push_far((to, time, item()));
        }
    }

    /// hands a message to the next part of the node, which gets it as if it had come there
    #[inline(never)]
    pub fn pass_on(&mut self, delivery: &Delivery<M>) {
        let now = delivery.time.as_ps();
        let Some(next) = self.at.next else {
            return self.breaks(now, Rule::NoNextPart);
        };
        if now < self.began {
            self.breaks(self.began, Rule::Past(delivery.time));
        }
        if now < self.from {
            return;
        }
        // it counts once
        self.events = self.events.wrapping_sub(1);
        let item = Item {
            time: now as u32,
            code: delivery.code,
            body: delivery.body,
            message: delivery.message,
        };
        match &mut self.queue {
            Some(queue) => queue.push(next, now, item),
            None => self.mailboxes.push((next, now, item)),
        }
    }

    /// the message is of a time before the visit, or a rule was broken before. it may break
    /// one at an earlier time
    #[cold]
    fn refuse(&mut self, times: (u64, u64), edge: OutEdge) {
        if times.0 < self.began {
            self.breaks(self.began, Rule::Past(Time::from_ps(times.0)));
        } else if let Err(rule) = self.edges.send(&self.at, edge, times) {
            self.breaks(times.0, rule);
        }
    }

    /// for `now()` and `events()` of the run: something that did not come in, as a timer that
    /// has gone off. what comes in is counted without this
    #[inline(always)]
    pub fn count_event(&mut self, now: Time) {
        if self.violation.is_none() {
            self.came((1, now.as_ps()));
        }
    }

    /// so many events, the last of them at `last`
    #[inline(always)]
    pub(super) fn came(&mut self, (events, last): (u64, u64)) {
        self.last = self.last.max(last);
        self.events = self.events.wrapping_add(events);
    }

    /// for a copy of a run, between two calls of `run`: no records wait
    pub(super) fn copy(&self) -> Outbox<M, B, R>
    where
        B: Clone,
    {
        Outbox {
            bodies: self.bodies.clone(),
            violation: self.violation,
            last: self.last,
            events: self.events,
            ..Outbox::new(
                self.edges.clone(),
                self.mailboxes.clone(),
                self.queue.clone(),
            )
        }
    }

    /// the node breaks a rule at `now`. the first counts, by time
    #[cold]
    pub(super) fn breaks(&mut self, now: u64, rule: Rule) {
        if self.violation.is_none_or(|(before, _)| now < before) {
            self.violation = Some((now, rule));
        }
        self.from = OVER;
    }

    /// the node has broken a rule: nothing it does later counts
    pub fn has_violation(&self) -> bool {
        self.violation.is_some()
    }

    /// a timer for `delay` after `now` must have one, and be before the end of time
    pub(super) fn may_wait(&mut self, now: u64, time: u64) -> bool {
        match time {
            END.. => self.breaks(now, Rule::TimeOverflow),
            _ if time == now => self.breaks(now, Rule::ZeroTimer),
            _ => return true,
        }
        false
    }

    /// `record` runs only if the run keeps a trace. records of one time are in the order of
    /// their lanes, and in one lane as written. a node that does what is due at one time in an
    /// order that depends on where its visits end has a lane for each part
    #[inline(always)]
    pub fn record(&mut self, now: Time, lane: u32, record: impl Fn() -> R) {
        if self.recording && self.violation.is_none() {
            self.records
                .push((now.as_ps(), self.at.part, lane, record()));
        }
    }
}
