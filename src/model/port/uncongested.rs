//! a visit in which few bytes are in a port: with the packet on the wire they are no more than any
//! class has room for. so none is cut or dropped, and most never enter a queue. what comes is in
//! order for each class, and the port goes by strict priority between these, or they take turns. if
//! the bytes are also no more than any class may have without marks, how long a queue is does not
//! matter at all

use super::batch::Serialization;
use super::{CLASSES, ClassQueue, Port, Profile};
use crate::bits::ones;
use crate::kernel::{Duration, Group, Key, OutEdge, Outbox, Slot, Store, Time};
use crate::model::drr::Drr;
use crate::model::packet::{Fields, Frame, Queued};
use crate::model::program::EgressMetadata;
use crate::model::random::Random;
use crate::model::scheduler::Scheduler;
use std::cell::Cell;
use std::collections::VecDeque;

/// with more classes in one visit a port goes through its queues
const MOST: usize = 8;

/// what a program does with each packet as it leaves. it may change its size: the queue that it was
/// in counts what it came with
pub(in crate::model) trait EgressHandler<G, B> {
    /// it does nothing
    const IS_EMPTY: bool;
    fn apply(
        &mut self,
        metadata: EgressMetadata,
        queue_length: impl FnMut() -> u64,
        packet: (&mut Fields<G>, Slot),
        store: &mut Store<B>,
    );
}

/// credit-based flow control, or a buffer that counts what each port holds, as the loops need it. a
/// port without them has `()`. times are in ps from the start of the run, and a packet is known by
/// its class and bytes
pub(in crate::model) trait FlowControl {
    /// it does nothing
    const IS_EMPTY: bool;
    /// a packet may have to wait for it
    const HAS_CREDITS: bool;
    type OneClass<'a>: ClassFlowControl
    where
        Self: 'a;
    /// all that the port sends in the visit is of one class
    fn one_class<'a>(&'a mut self, class: usize, wire: &'a Serialization) -> Self::OneClass<'a>;
    /// it is of several, and the loop asks for one packet after the other
    fn goes_by_event(&mut self);
    /// credits that are back before this can be used
    fn knows(&mut self, before: Key);
    /// of a port that lacks credits, when it has more. `Key::NEVER`: not in this visit
    fn next(&self) -> Key;
    /// by what is known there are credits for this packet
    fn suffices(&mut self, packet: (usize, u32)) -> bool;
    /// one begins. `times`: when it does, and how long the wire has been free. returns how long
    /// something else goes ahead of it
    fn sends(
        &mut self,
        times: (u64, u64),
        packet: (usize, u32),
        was: Was,
        wire: &Serialization,
    ) -> u64;
    /// one that has come is queued
    fn queues(&mut self, packet: (usize, u32), came: Key);
}

/// a packet before it leaves
#[derive(Clone, Copy)]
pub(in crate::model) struct Was {
    /// it has come in this visit, and was not queued before
    pub came: Option<Key>,
    /// it did not leave at once
    pub waited: bool,
    /// before a program changed it
    pub bytes: u32,
}

/// the same for a loop that sends one class
pub(in crate::model) trait ClassFlowControl {
    /// `times`: from when on the wire is free, and when the next packet could begin. returns when
    /// it does, if that is by `until`, and how long something else goes ahead of it. `came`:
    /// `Was::came`
    fn begins(
        &mut self,
        bytes: u32,
        came: Option<Key>,
        times: (u64, u64),
        until: u64,
    ) -> Option<(u64, u64)>;
    /// no more do
    fn end(self);
}

impl FlowControl for () {
    const IS_EMPTY: bool = true;
    const HAS_CREDITS: bool = false;
    type OneClass<'a> = ();

    #[inline(always)]
    fn one_class<'a>(&'a mut self, _: usize, _: &'a Serialization) {}

    #[inline(always)]
    fn goes_by_event(&mut self) {}

    #[inline(always)]
    fn knows(&mut self, _: Key) {}

    #[inline(always)]
    fn next(&self) -> Key {
        Key::NEVER
    }

    #[inline(always)]
    fn suffices(&mut self, _: (usize, u32)) -> bool {
        true
    }

    #[inline(always)]
    fn sends(&mut self, _: (u64, u64), _: (usize, u32), _: Was, _: &Serialization) -> u64 {
        0
    }

    #[inline(always)]
    fn queues(&mut self, _: (usize, u32), _: Key) {}
}

impl ClassFlowControl for () {
    #[inline(always)]
    fn begins(
        &mut self,
        _: u32,
        _: Option<Key>,
        (_, ready): (u64, u64),
        until: u64,
    ) -> Option<(u64, u64)> {
        (ready <= until).then_some((ready, 0))
    }

    #[inline(always)]
    fn end(self) {}
}

/// what the loops need. times are in ps after `base`
struct Visit<'a, G> {
    /// `Port::waiting`. in a large network the queues are out of the cache, and most are empty
    waiting: u32,
    arrivals: &'a Group<'a, Frame<G>>,
    /// `Group::kinds` of the packets in it
    kinds: u64,
    base: u64,
    until: u64,
    profile: &'a Profile,
    wire: &'a Serialization,
    edge: OutEdge,
    /// since when the wire is free, or when it will be: from the start of the run
    free_at: u64,
    /// bytes queued, and sent before
    queued: u64,
    tx_bytes: u64,
}

/// what a port has sent
struct Sent<'a> {
    /// when the next may begin
    free_at: u64,
    packets: usize,
    /// bytes and class of the last
    last: (u32, u8),
    /// bytes that have come and stay, without those that were there and have left
    stay: u64,
    /// bytes that `egress` of a program has added
    added: u64,
    marked: &'a mut u64,
    random: &'a mut Random,
}

/// a class that marks a packet by what it leaves behind
#[derive(Clone, Copy, Default)]
struct Behind<'a> {
    /// what comes after the last packet has left
    later: &'a [Key],
    /// of what came before
    bytes: u64,
}

/// bytes in all queues of the port, for a program that asks. `ONE`: all that comes is of one class,
/// which may send
struct Backlog<'a, const ONE: bool> {
    /// that have come to a queue, and that have left one
    came: u64,
    left: u64,
    /// that `egress` of a program has added to those
    added: u64,
    /// of the one class, those that are not counted yet, and what the others have, which stays
    later: &'a [Key],
    others: u64,
    /// else by class, how many of those that come in the visit are counted
    counted: [u32; CLASSES],
}

/// what no loop has to look at: the classes that someone holds, a bit each. those that have credits
/// are in `Port::held` too
#[inline(always)]
fn held<C: FlowControl>(held: u32, holders: &[u32; 2]) -> u32 {
    match C::HAS_CREDITS {
        false => held,
        true => holders[0] | holders[1],
    }
}

/// a packet that comes in. all do that a loop asks for
#[inline(always)]
fn packet<G: Copy>(arrivals: &Group<Frame<G>>, key: Key) -> Queued<G> {
    match arrivals.message(key.place()) {
        (Frame::Packet(packet), Some(headers)) => Queued {
            fields: *packet,
            headers,
        },
        _ => unreachable!("a packet"),
    }
}

/// queues packets of a class. returns their bytes
fn stay<G: Copy>(
    arrivals: &Group<Frame<G>>,
    queue: &mut ClassQueue<G>,
    line: &[Key],
    credits: &mut impl FlowControl,
) -> u64 {
    let before = queue.bytes;
    queue.packets.extend(line.iter().map(|key| {
        let queued = packet(arrivals, *key);
        credits.queues((queued.class().into(), queued.bytes()), *key);
        queue.bytes += u64::from(queued.bytes());
        queued
    }));
    queue.bytes - before
}

impl<G: Copy> Port<G> {
    /// `run_uncongested` for few packets of one class, which has little to do besides them
    #[inline(always)]
    pub(in crate::model) fn run_few<B, R, C: FlowControl>(
        &mut self,
        arrivals: &Group<Frame<G>>,
        until: Time,
        out: &mut Outbox<Frame<G>, B, R>,
        credits: &mut C,
    ) -> bool {
        let Port {
            waiting,
            held,
            queued,
            tx,
            queues,
            holders,
            ..
        } = self;
        let held = self::held::<C>(*held, holders);
        let profile = &*tx.profile;
        let kinds = arrivals.kinds();
        let here = kinds | u64::from(*waiting);
        if here == 0 {
            return true;
        }
        let class = here.trailing_zeros() as usize;
        let all = *queued + arrivals.size() + u64::from(tx.on_wire);
        if here & (here - 1) != 0
            || class >= profile.classes.len()
            || held >> class & 1 != 0
            || all > profile.mark_free
        {
            return false;
        }
        let edge = OutEdge(tx.number.into());
        let mut own = credits.one_class(class, &profile.wire);
        let (mut free_at, mut last, mut sent) = (tx.free_at.as_ps(), 0, 0);
        let packets = tx.packets;
        let mut line = match kinds {
            0 => &[][..],
            _ => arrivals.keys(class),
        };
        if *waiting != 0 {
            let queue = &mut queues[class];
            while let Some(first) = queue.packets.front() {
                let bytes = first.bytes();
                let times = (free_at, free_at);
                let Some((now, sets)) = own.begins(bytes, None, times, until.as_ps()) else {
                    break;
                };
                let (takes, delay) = profile.wire.of(bytes);
                free_at = now + sets + takes;
                let times = (Time::from_ps(now), delay + Duration::from_ps(sets));
                out.send(
                    times,
                    edge,
                    &Frame::Packet(first.fields),
                    Some(first.headers),
                );
                queue.packets.pop_front();
                (last, sent) = (bytes, sent + u64::from(bytes));
                tx.packets += 1;
            }
            queue.bytes -= sent;
            *queued -= sent;
            *waiting = u32::from(!queue.packets.is_empty()) << class;
        }
        while *waiting == 0
            && let Some((next, later)) = line.split_first()
        {
            let (message, headers) = arrivals.message(next.place());
            let bytes = packet(arrivals, *next).bytes();
            let ready = free_at.max(arrivals.time(*next).as_ps());
            let times = (free_at, ready);
            let came = Some(*next);
            let Some((now, sets)) = own.begins(bytes, came, times, until.as_ps()) else {
                break;
            };
            let (takes, delay) = profile.wire.of(bytes);
            free_at = now + sets + takes;
            let times = (Time::from_ps(now), delay + Duration::from_ps(sets));
            out.send(times, edge, message, headers);
            (last, sent, line) = (bytes, sent + u64::from(bytes), later);
            tx.packets += 1;
        }
        own.end();
        if tx.packets != packets {
            (tx.free_at, tx.until) = profile.wire.ends(free_at);
            (tx.on_wire, tx.class) = (last as u16, class as u8);
            tx.bytes += sent;
        }
        if !line.is_empty() {
            *queued += stay(arrivals, &mut queues[class], line, credits);
            *waiting = 1 << class;
        }
        // what waits for credits alone does not wait for the wire
        tx.armed = *waiting & !held != 0 && (!C::HAS_CREDITS || tx.free_at > until);
        true
    }

    /// all that a plain port does up to `until`, if it is such a visit. else it does nothing, and
    /// returns false
    #[inline(never)]
    pub(in crate::model) fn run_uncongested<B, R, E: EgressHandler<G, B>, C: FlowControl>(
        &mut self,
        arrivals: &Group<Frame<G>>,
        until: Time,
        out: &mut Outbox<Frame<G>, B, R>,
        handler: &mut E,
        credits: &mut C,
    ) -> bool {
        let Port {
            waiting,
            held,
            queued,
            tx,
            queues,
            holders,
            slow_path,
            ..
        } = self;
        let profile = &*tx.profile;
        let held = self::held::<C>(*held, holders);
        let scheduler = match tx.slow {
            0 => None,
            _ => slow_path.as_mut().and_then(|path| path.scheduler.as_mut()),
        };
        let mut turns = scheduler.and_then(Scheduler::turns);
        let kinds = arrivals.kinds();
        let here = kinds | u64::from(*waiting);
        let all = *queued + arrivals.size() + u64::from(tx.on_wire);
        // the first says that one is no packet, or has no queue
        if here >> profile.classes.len() != 0 || all > profile.loss_free {
            return false;
        }
        let base = arrivals.base().as_ps();
        let visit = Visit {
            waiting: *waiting,
            arrivals,
            kinds,
            base,
            until: until.as_ps() - base,
            profile,
            wire: &profile.wire,
            edge: OutEdge(tx.number.into()),
            free_at: tx.free_at.as_ps(),
            queued: *queued,
            tx_bytes: tx.bytes,
        };
        let mut sent = Sent {
            free_at: tx.free_at.as_ps().saturating_sub(base),
            packets: 0,
            last: (0, 0),
            stay: 0,
            added: 0,
            marked: &mut tx.marked,
            random: &mut tx.random,
        };
        // those that may send, without the first and the second
        let open = here & !u64::from(held);
        let others = open & open.wrapping_sub(1);
        let more = others & others.wrapping_sub(1);
        match (others == 0, more == 0, all > profile.mark_free) {
            (true, _, _) if open == 0 => {}
            (true, _, false) if E::IS_EMPTY && turns.is_none() => {
                visit.one_class(queues, open, &mut sent, out, credits)
            }
            (true, _, false) if C::IS_EMPTY && turns.is_none() && kinds & !open == 0 => {
                visit.one_class_handled(queues, open, &mut sent, out, handler);
            }
            _ if open.count_ones() as usize > MOST => return false,
            (one, two, marks) => {
                let run = match (one, two, marks) {
                    (_, _, false) if turns.is_some() => {
                        Visit::by_priority::<MOST, false, true, B, R, E, C>
                    }
                    _ if turns.is_some() => Visit::by_priority::<MOST, true, true, B, R, E, C>,
                    (true, _, false) => Visit::by_priority::<1, false, false, B, R, E, C>,
                    (true, _, true) => Visit::by_priority::<1, true, false, B, R, E, C>,
                    (_, true, false) => Visit::by_priority::<2, false, false, B, R, E, C>,
                    (_, true, true) => Visit::by_priority::<2, true, false, B, R, E, C>,
                    (.., false) => Visit::by_priority::<MOST, false, false, B, R, E, C>,
                    (.., true) => Visit::by_priority::<MOST, true, false, B, R, E, C>,
                };
                let by = (handler, &mut *credits, &mut turns);
                run(&visit, queues, open, &mut sent, out, by);
            }
        }
        for class in ones(kinds & !open) {
            let stay = stay(arrivals, &mut queues[class], arrivals.keys(class), credits);
            sent.stay = sent.stay.wrapping_add(stay);
        }
        if *waiting != 0 || sent.packets < arrivals.len() {
            for class in ones(here) {
                let waits = !queues[class].packets.is_empty();
                *waiting = *waiting & !(1 << class) | u32::from(waits) << class;
            }
        }
        let Sent {
            free_at,
            packets,
            last,
            stay,
            added,
            ..
        } = sent;
        if packets > 0 {
            (tx.free_at, tx.until) = profile.wire.ends(base + free_at);
            (tx.on_wire, tx.class) = (last.0 as u16, last.1);
            tx.packets += packets as u64;
        }
        let bytes = tx.bytes.wrapping_add(added) + arrivals.size();
        tx.bytes = bytes.wrapping_sub(stay);
        *queued = queued.wrapping_add(stay);
        // what waits for credits alone does not wait for the wire
        tx.armed = *waiting & !held != 0 && (!C::HAS_CREDITS || tx.free_at > until);
        true
    }
}

impl Behind<'_> {
    /// a packet of so many bytes leaves, and what comes before `then` is there. returns the bytes
    /// behind it
    #[inline(always)]
    fn leaves<G: Copy>(&mut self, then: Key, bytes: u32, visit: &Visit<G>) -> u64 {
        while let Some((next, later)) = self.later.split_first()
            && *next < then
        {
            self.bytes += u64::from(packet(visit.arrivals, *next).bytes());
            self.later = later;
        }
        self.bytes -= u64::from(bytes);
        self.bytes
    }
}

impl<const ONE: bool> Backlog<'_, ONE> {
    #[inline(always)]
    fn new<'a, G>(visit: &Visit<G>, (later, others): (&'a [Key], u64)) -> Backlog<'a, ONE> {
        Backlog {
            others,
            came: visit.queued,
            left: 0,
            added: 0,
            later,
            counted: [0; CLASSES],
        }
    }

    /// bytes there as a packet leaves, which `left` has, and what comes before `then` is there.
    /// `waited`: or it has just come
    #[inline(always)]
    fn behind<G: Copy>(&mut self, (then, waited): (Key, bool), visit: &Visit<G>) -> u64 {
        if !ONE {
            return self.behind_all(then, visit);
        }
        if !waited {
            return self.others;
        }
        while let Some((key, later)) = self.later.split_first()
            && *key < then
        {
            self.came += u64::from(packet(visit.arrivals, *key).bytes());
            self.later = later;
        }
        self.came - self.left
    }

    #[inline(never)]
    fn behind_all<G: Copy>(&mut self, then: Key, visit: &Visit<G>) -> u64 {
        for class in ones(visit.kinds) {
            let keys = visit.arrivals.keys(class);
            let counted = &mut self.counted[class];
            while let Some(key) = keys.get(*counted as usize).filter(|key| **key < then) {
                self.came += u64::from(packet(visit.arrivals, *key).bytes());
                *counted += 1;
            }
        }
        self.came - self.left
    }
}

/// what the classes of a port have at some moment, each by its place among those that may send
struct Found {
    /// a bit for each that has a packet and credits for it. strict priority needs no more than the
    /// first
    ready: u32,
    /// one has a packet, but no credits
    lacks: bool,
    /// when the first packet comes to one that has none
    next: (Key, usize),
}

/// the packet that leaves next
struct Next {
    /// the place of its class among those that may send
    at: usize,
    now: u64,
    /// or it has just come
    waited: bool,
    /// what comes before this is there as it leaves
    then: Key,
}

impl Next {
    /// it has waited for the wire. what comes at that time comes first
    #[inline(always)]
    fn after_the_wire(at: usize, free_at: u64) -> Next {
        Next {
            at,
            now: free_at,
            waited: true,
            then: Key::at(free_at + 1),
        }
    }

    #[inline(always)]
    fn at_once(at: usize, head: Key) -> Next {
        Next {
            at,
            now: head.after(),
            waited: false,
            then: head.next(),
        }
    }
}

/// `heads`: when the first packet of each class comes
#[inline(always)]
fn pick<const K: usize>(heads: &[Key; K], free_at: u64) -> Option<Next> {
    let (mut at, mut next) = (0, heads[0]);
    for (other, head) in heads.iter().enumerate().skip(1) {
        if *head < next {
            (at, next) = (other, *head);
        }
    }
    match next.after() >= free_at {
        true => Some(Next::at_once(at, next)),
        // some wait by then
        false => {
            let at = heads.iter().position(|head| head.after() <= free_at)?;
            Some(Next::after_the_wire(at, free_at))
        }
    }
}

impl<G: Copy> Visit<'_, G> {
    /// `pick` where a class may have to wait for credits, or for its turn. `queued`: of each class,
    /// the bytes of the first packet that was there before
    #[inline(always)]
    fn pick_in_turn<const K: usize>(
        &self,
        (classes, heads, queued): (&[usize], &[Key; K], &[Option<u32>; K]),
        free_at: u64,
        (credits, turns): (&mut impl FlowControl, &mut Option<&mut Drr>),
    ) -> Option<Next> {
        let bytes = |at: usize| match queued[at] {
            Some(bytes) => bytes,
            None => packet(self.arrivals, heads[at]).bytes(),
        };
        let is_strict = turns.is_none();
        let is_there = |at: usize, before: Key| queued[at].is_some() || heads[at] < before;
        let look = |before: Key, credits: &mut _| {
            FlowControl::knows(credits, before);
            let mut found = Found {
                ready: 0,
                lacks: false,
                next: (Key::NEVER, 0),
            };
            for (at, class) in classes.iter().enumerate() {
                if !is_there(at, before) {
                    found.next = found.next.min((heads[at], at));
                } else if FlowControl::suffices(credits, (*class, bytes(at))) {
                    found.ready |= 1 << at;
                    if is_strict {
                        break;
                    }
                } else {
                    found.lacks = true;
                }
            }
            found
        };
        let mut choose = |ready: u32| match turns {
            None => ready.trailing_zeros() as usize,
            Some(drr) => {
                let of = |class: usize| classes.iter().position(|other| *other == class);
                let all = ones(ready.into()).fold(0, |all, at| all | 1 << classes[at]);
                let class = drr.pick(all, |class| of(class).map_or(0, bytes));
                of(class).unwrap_or(0)
            }
        };
        let mut before = Key::at(free_at);
        if (0..classes.len()).any(|at| is_there(at, before)) {
            // it waits until the port is free, and what comes at that time may go ahead of it
            if free_at > self.until {
                return None;
            }
            before = Key::at(free_at + 1);
        }
        let mut found = look(before, credits);
        if found.ready != 0 {
            return Some(Next::after_the_wire(choose(found.ready), free_at));
        }
        loop {
            let (head, at) = found.next;
            let update = match found.lacks {
                true => credits.next(),
                false => Key::NEVER,
            };
            if update < head {
                let then = update.next();
                found = look(then, credits);
                if found.ready != 0 {
                    return Some(Next {
                        at: choose(found.ready),
                        now: update.after(),
                        waited: true,
                        then,
                    });
                }
                continue;
            }
            if head == Key::NEVER {
                return None;
            }
            credits.knows(head);
            if credits.suffices((classes[at], bytes(at))) {
                return Some(Next::at_once(at, head));
            }
            found = look(head.next(), credits);
        }
    }

    /// packets of `class` were there before
    #[inline(always)]
    fn waits(&self, class: usize) -> bool {
        self.waiting >> class & 1 != 0
    }

    /// a packet leaves at `now`, in ps after `base`. `then`: `Backlog::behind`
    #[inline(always)]
    fn egress<const ONE: bool, B>(
        &self,
        (now, then): (u64, (Key, bool)),
        (packet, headers): (&mut Fields<G>, Slot),
        backlog: &mut Backlog<ONE>,
        (handler, store): (&mut impl EgressHandler<G, B>, &mut Store<B>),
    ) {
        let metadata = EgressMetadata {
            now: Time::from_ps(self.base + now),
            port: self.edge.0,
            speed: self.profile.link.speed,
            tx_bytes: self.tx_bytes + backlog.left.wrapping_add(backlog.added),
        };
        let bytes = u64::from(packet.bytes());
        backlog.left += bytes;
        let queue_length = || backlog.behind(then, self);
        handler.apply(metadata, queue_length, (&mut *packet, headers), store);
        let added = u64::from(packet.bytes()).wrapping_sub(bytes);
        backlog.added = backlog.added.wrapping_add(added);
    }

    /// all that may be sent is of one class, none is marked, and no program changes any
    // a function for itself: the loop needs all registers
    #[inline(never)]
    fn one_class<B, R>(
        &self,
        queues: &mut [ClassQueue<G>],
        open: u64,
        sent: &mut Sent,
        out: &mut Outbox<Frame<G>, B, R>,
        credits: &mut impl FlowControl,
    ) {
        let class = open.trailing_zeros() as usize;
        let queue = &mut queues[class];
        let line = self.arrivals.keys(class);
        let mut free_at = self.free_at;
        let until = self.base + self.until;
        let mut own = credits.one_class(class, self.wire);
        let mut is_empty = true;
        if self.waits(class) {
            let before = queue.bytes;
            let first = queue.packets.iter().map_while(|packet| {
                let bytes = packet.bytes();
                let (now, sets) = own.begins(bytes, None, (free_at, free_at), until)?;
                let (takes, delay) = self.wire.of(bytes);
                free_at = now + sets + takes;
                queue.bytes -= u64::from(bytes);
                let frame = Frame::Packet(packet.fields);
                let delay = delay + Duration::from_ps(sets);
                Some((Time::from_ps(now), delay, frame, Some(packet.headers)))
            });
            let drained = out.send_all(self.edge, first);
            if let Some(last) = drained.checked_sub(1) {
                sent.last = (queue.packets[last].bytes(), class as u8);
                sent.packets = drained;
                sent.stay = queue.bytes.wrapping_sub(before);
                queue.packets.drain(..drained);
            }
            is_empty = queue.packets.is_empty();
        }
        let mut passed = 0;
        if is_empty {
            passed = out.send_line(self.edge, self.arrivals, line, |(came, key), message| {
                let ready = free_at.max(came.as_ps());
                let Frame::Packet(packet) = message else {
                    return None;
                };
                let times = (free_at, ready);
                let (now, sets) = own.begins(packet.bytes(), Some(key), times, until)?;
                let (takes, delay) = self.wire.of(packet.bytes());
                free_at = now + sets + takes;
                Some((Time::from_ps(now), delay + Duration::from_ps(sets)))
            });
            if let Some(last) = passed.checked_sub(1) {
                sent.last = (packet(self.arrivals, line[last]).bytes(), class as u8);
                sent.packets += passed;
            }
        }
        // if a packet has left, it is not before `base`
        sent.free_at = free_at.wrapping_sub(self.base);
        own.end();
        if passed < line.len() {
            let stay = stay(self.arrivals, queue, &line[passed..], credits);
            sent.stay = sent.stay.wrapping_add(stay);
        }
    }

    /// the same with an egress handler. written by itself, for what that needs takes registers
    #[inline(never)]
    fn one_class_handled<B, R, E: EgressHandler<G, B>>(
        &self,
        queues: &mut [ClassQueue<G>],
        open: u64,
        sent: &mut Sent,
        out: &mut Outbox<Frame<G>, B, R>,
        handler: &mut E,
    ) {
        let class = open.trailing_zeros() as usize;
        let queue = &mut queues[class];
        let line = self.arrivals.keys(class);
        let free_at = Cell::new(sent.free_at);
        let mut last = 0;
        let own = if self.waits(class) { queue.bytes } else { 0 };
        let mut backlog = Backlog::<true>::new(self, (line, self.queued - own));
        let mut store = std::mem::take(&mut out.bodies);
        // sends a packet at `now`, and returns how long it takes
        let mut send = |now, waited, (packet, headers): (&mut Fields<G>, Slot)| {
            let handler = (&mut *handler, &mut store);
            last = packet.bytes();
            self.egress(
                (now, (Key::at(now + 1), waited)),
                (&mut *packet, headers),
                &mut backlog,
                handler,
            );
            let (takes, delay) = self.wire.of(packet.bytes());
            free_at.set(now + takes);
            delay
        };
        if self.waits(class) {
            let before = queue.bytes;
            let first = queue.packets.iter().map_while(|packet| {
                let now = free_at.get();
                if now > self.until {
                    return None;
                }
                queue.bytes -= u64::from(packet.bytes());
                let mut fields = packet.fields;
                let delay = send(now, true, (&mut fields, packet.headers));
                let now = Time::from_ps(self.base + now);
                Some((now, delay, Frame::Packet(fields), Some(packet.headers)))
            });
            let drained = out.send_all(self.edge, first);
            sent.packets = drained;
            sent.stay = queue.bytes.wrapping_sub(before);
            queue.packets.drain(..drained);
        }
        let mut passed = 0;
        if queue.packets.is_empty() {
            let waited = Cell::new(false);
            let when = |(came, _): (Time, Key), _: &Frame<G>| {
                let came = came.as_ps() - self.base;
                waited.set(came < free_at.get());
                let now = came.max(free_at.get());
                (now <= self.until).then(|| Time::from_ps(self.base + now))
            };
            let change = |now: Time, frame: &mut Frame<G>, headers: Option<Slot>| {
                let (Frame::Packet(packet), Some(headers)) = (frame, headers) else {
                    unreachable!("a packet");
                };
                send(now.as_ps() - self.base, waited.get(), (packet, headers))
            };
            passed = out.send_line_changed(self.edge, self.arrivals, line, when, change);
            sent.packets += passed;
        }
        out.bodies = store;
        (sent.last, sent.added) = ((last, class as u8), backlog.added);
        sent.free_at = free_at.get();
        if passed < line.len() {
            let stay = stay(self.arrivals, queue, &line[passed..], &mut ());
            sent.stay = sent.stay.wrapping_add(stay);
        }
    }

    /// it is of `K` classes at most: `open` has a bit for each. `MARKS`: some may be marked.
    /// `TURNS`: some take turns, and else the priority is strict
    #[inline(never)]
    fn by_priority<const K: usize, const MARKS: bool, const TURNS: bool, B, R, E, C>(
        &self,
        queues: &mut [ClassQueue<G>],
        open: u64,
        sent: &mut Sent,
        out: &mut Outbox<Frame<G>, B, R>,
        (handler, credits, turns): (&mut E, &mut C, &mut Option<&mut Drr>),
    ) where
        E: EgressHandler<G, B>,
        C: FlowControl,
    {
        credits.goes_by_event();
        let first = |line: &[Key]| line.first().copied().unwrap_or(Key::NEVER);
        let (mut classes, mut lines) = ([0; K], [&[][..]; K]);
        let (mut behind, mut left) = ([Behind::default(); K], 0);
        for (at, class) in (0..K).zip(ones(open)) {
            (classes[at], lines[at]) = (class, self.arrivals.keys(class));
            let mut bytes = 0;
            if self.waits(class) {
                left += queues[class].packets.len();
                bytes = queues[class].bytes;
            }
            if MARKS {
                let later = lines[at];
                behind[at] = Behind { later, bytes };
            }
        }
        let mut heads = lines.map(first);
        let count = (open.count_ones() as usize).min(K);
        // of the first packet of each class that was there before
        let bytes = |packets: &VecDeque<Queued<G>>| packets.front().map(|first| first.bytes());
        let mut queued = [None; K];
        if TURNS || C::HAS_CREDITS {
            for at in 0..count {
                if self.waits(classes[at]) {
                    queued[at] = bytes(&queues[classes[at]].packets);
                }
            }
        }
        let (mut free_at, mut last) = (sent.free_at, sent.last);
        // the wire has been free for so long as the visit begins
        let mut before = self.base.saturating_sub(self.free_at);
        let is_changed = MARKS || !E::IS_EMPTY || !C::IS_EMPTY || TURNS;
        // as long as one waits from before, so does the port not wait for one that comes
        if left > 0 || is_changed {
            let Sent {
                stay,
                added,
                marked,
                random,
                ..
            } = sent;
            let mut backlog = Backlog::<false>::new(self, (&[], 0));
            let mut store = match E::IS_EMPTY {
                true => Store::default(),
                false => std::mem::take(&mut out.bodies),
            };
            let next = std::iter::from_fn(|| {
                let Next {
                    at,
                    now,
                    waited,
                    then,
                } = match left {
                    _ if TURNS || C::HAS_CREDITS => {
                        let firsts = (&classes[..count], &heads, &queued);
                        self.pick_in_turn(firsts, free_at, (credits, turns))?
                    }
                    0 if is_changed => pick(&heads, free_at)?,
                    0 => return None,
                    _ => {
                        let is_there = |at: &usize| {
                            let queue = &queues[classes[*at]].packets;
                            !queue.is_empty() || heads[*at].after() <= free_at
                        };
                        Next::after_the_wire((0..K).find(is_there)?, free_at)
                    }
                };
                // `Key::NEVER` is later than any
                if now > self.until {
                    return None;
                }
                let was_queued = match left {
                    0 => None,
                    _ => queues[classes[at]].packets.pop_front(),
                };
                let mut came = None;
                let next = match was_queued {
                    Some(packet) => {
                        let size = u64::from(packet.bytes());
                        queues[classes[at]].bytes -= size;
                        *stay = stay.wrapping_sub(size);
                        left -= 1;
                        if TURNS || C::HAS_CREDITS {
                            queued[at] = bytes(&queues[classes[at]].packets);
                        }
                        packet
                    }
                    None => {
                        let next = packet(self.arrivals, heads[at]);
                        came = Some(heads[at]);
                        lines[at] = &lines[at][1..];
                        heads[at] = first(lines[at]);
                        next
                    }
                };
                let Queued {
                    fields: mut packet,
                    headers,
                } = next;
                last = (packet.bytes(), packet.class());
                let was = Was {
                    came,
                    waited,
                    bytes: last.0,
                };
                if MARKS {
                    let behind = behind[at].leaves(then, last.0, self);
                    let limits = &self.profile.classes[classes[at]];
                    if waited
                        && behind >= limits.unmarked.1
                        && let Some(marking) = &limits.config.marking
                    {
                        let is_marked = marking.mark(behind, &mut packet, self.profile, random);
                        **marked += u64::from(is_marked);
                    }
                }
                if !E::IS_EMPTY {
                    let handler = (&mut *handler, &mut store);
                    self.egress(
                        (now, (then, waited)),
                        (&mut packet, headers),
                        &mut backlog,
                        handler,
                    );
                }
                let sent = (classes[at], packet.bytes());
                let idle = now - free_at + std::mem::take(&mut before);
                let sets = credits.sends((self.base + now, idle), sent, was, self.wire);
                let (takes, delay) = self.wire.of(packet.bytes());
                free_at = now + sets + takes;
                let now = Time::from_ps(self.base + now);
                let delay = delay + Duration::from_ps(sets);
                Some((now, delay, Frame::Packet(packet), Some(headers)))
            });
            let packets = out.send_all(self.edge, next);
            *added = backlog.added;
            sent.packets = packets;
            if !E::IS_EMPTY {
                out.bodies = store;
            }
        }
        if left == 0 && !is_changed {
            let come = std::iter::from_fn(|| {
                let Next { at, now, .. } = pick(&heads, free_at)?;
                if now > self.until {
                    return None;
                }
                let place = heads[at].place();
                let Frame::Packet(packet) = self.arrivals.message(place).0 else {
                    return None;
                };
                lines[at] = &lines[at][1..];
                heads[at] = first(lines[at]);
                last = (packet.bytes(), packet.class());
                let (takes, delay) = self.wire.of(packet.bytes());
                free_at = now + takes;
                Some((Time::from_ps(self.base + now), delay, place))
            });
            sent.packets += out.send_on(self.edge, self.arrivals, come);
        }
        (sent.free_at, sent.last) = (free_at, last);
        for (class, line) in classes.into_iter().zip(lines) {
            if !line.is_empty() {
                let stay = stay(self.arrivals, &mut queues[class], line, credits);
                sent.stay = sent.stay.wrapping_add(stay);
            }
        }
    }
}
