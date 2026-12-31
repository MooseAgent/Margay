//! a node that handles one event at a time, so that where a visit ends makes no difference

use super::inbox::{Delivery, Inbox};
use super::node::{InboxOf, Node, OutEdge, Outbox, OutboxOf};
use super::store::{Slot, Store};
use super::time::{Duration, Time};
use super::timers::Timers;
use std::hash::Hash;

/// what happens at one time comes in the order: inputs, messages, timers. so what comes in as
/// something ends still finds it. each method must depend on `self` and its arguments alone
pub trait Handler {
    type Message: Copy + Hash;
    type Body: Hash;
    /// what it sets for itself
    type Timer;
    type Input: Hash + Clone;
    type Record;

    fn message(&mut self, delivery: &Delivery<Self::Message>, out: &mut EffectsOf<Self>);

    fn timer(&mut self, now: Time, timer: Self::Timer, out: &mut EffectsOf<Self>);

    fn input(&mut self, now: Time, input: Self::Input, out: &mut EffectsOf<Self>);
}

pub type EffectsOf<'a, H> = Effects<
    'a,
    <H as Handler>::Message,
    <H as Handler>::Body,
    <H as Handler>::Timer,
    <H as Handler>::Record,
>;

/// what can be done at one event
pub struct Effects<'a, M, B, T, R> {
    now: Time,
    timers: &'a mut Timers<T>,
    out: &'a mut Outbox<M, B, R>,
}

impl<'a, M: Copy, B, T, R> Effects<'a, M, B, T, R> {
    /// of an event at `now`, for a node that goes through its events itself
    #[inline(always)]
    pub fn new(now: Time, timers: &'a mut Timers<T>, out: &'a mut Outbox<M, B, R>) -> Self {
        Effects { now, timers, out }
    }

    #[inline(always)]
    pub(crate) fn now(&self) -> Time {
        self.now
    }

    /// `delay` at least the edge's minimum, arrival no earlier than the edge's last
    #[inline(always)]
    pub fn send(&mut self, edge: OutEdge, delay: Duration, message: M, body: Option<Slot>) {
        self.out.send((self.now, delay), edge, &message, body);
    }

    /// `delay` at least 1 ps. cannot be cancelled
    #[inline(always)]
    pub fn timer(&mut self, delay: Duration, timer: T) {
        let time = self.now.as_ps().saturating_add(delay.as_ps());
        if self.out.may_wait(self.now.as_ps(), time) {
            self.timers.set(Time::from_ps(time), timer);
        }
    }

    /// `record` runs only if the run keeps a trace
    #[inline(always)]
    pub fn record(&mut self, record: impl Fn() -> R) {
        self.out.record(self.now, 0, record);
    }

    pub fn bodies(&mut self) -> &mut Store<B> {
        &mut self.out.bodies
    }

    /// it takes any time of the visit, where a handler has only that of the event
    #[inline(always)]
    pub(crate) fn outbox(&mut self) -> &mut Outbox<M, B, R> {
        self.out
    }
}

/// a handler as a node
#[derive(Clone)]
pub struct HandlerNode<H: Handler> {
    pub handler: H,
    timers: Timers<H::Timer>,
}

impl<H: Handler> HandlerNode<H> {
    pub fn new(handler: H) -> HandlerNode<H> {
        HandlerNode {
            handler,
            timers: Timers::default(),
        }
    }
}

impl<H: Handler> Node for HandlerNode<H> {
    type Message = H::Message;
    type Body = H::Body;
    type Input = H::Input;
    type Record = H::Record;

    #[inline]
    fn visit(&mut self, inbox: &mut InboxOf<Self>, out: &mut OutboxOf<Self>) -> Time {
        handle(&mut self.handler, &mut self.timers, inbox, out)
    }
}

/// gives a handler all that is due in a visit. returns when its next timer goes off
#[inline(always)]
pub fn handle<H: Handler>(
    handler: &mut H,
    timers: &mut Timers<H::Timer>,
    inbox: &mut Inbox<H::Message, H::Input>,
    out: &mut Outbox<H::Message, H::Body, H::Record>,
) -> Time {
    let until = inbox.until();
    inbox.sort();
    while !out.has_violation() {
        let (input, timer, message) = (inbox.next_input(), timers.next(), inbox.next_message());
        let now = input.min(timer).min(message);
        if now > until {
            break;
        }
        if now == input {
            if let Some((_, input)) = inbox.input() {
                handler.input(now, input, &mut Effects { now, timers, out });
            }
        } else if now == message {
            if let Some(delivery) = inbox.message() {
                handler.message(&delivery, &mut Effects { now, timers, out });
            }
        } else {
            out.count_event(now);
            if let Some(timer) = timers.pop() {
                handler.timer(now, timer, &mut Effects { now, timers, out });
            }
        }
    }
    timers.next()
}
