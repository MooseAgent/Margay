//! a visit in which few bytes are in a port: with the packet on the wire they are no more than any
//! class has room for. so none is cut or dropped, and most never enter a queue. what comes is in
//! order for each class, and the port goes by strict priority between these. if the bytes are also
//! no more than any class may have without marks, how long a queue is does not matter at all

use super::batch::Serialization;
use super::{CLASSES, ClassQueue, Port, Profile};
use crate::bits::ones;
use crate::kernel::{Group, Key, OutEdge, Outbox, Slot, Store, Time};
use crate::model::packet::{Fields, Frame, Queued};
use crate::model::program::EgressMetadata;
use crate::model::random::Random;
use std::cell::Cell;

/// with more classes in one visit a port goes through its queues
const MOST: usize = 8;

/// what a program does with each packet as it leaves. it may change its size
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

/// what the loops need. times are in ps after `base`
struct Visit<'a, G> {
    /// `Port::waiting`. in a large network the queues are out of the cache, and most are empty
    waiting: u32,
    arrivals: &'a Group<'a, Frame<G>>,
    base: u64,
    until: u64,
    profile: &'a Profile,
    wire: &'a Serialization,
    edge: OutEdge,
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

impl<G: Copy> Port<G> {
    /// all that a plain port does up to `until`, if it is such a visit. else it does nothing, and
    /// returns false
    #[inline(never)]
    pub(in crate::model) fn run_uncongested<B, R, E: EgressHandler<G, B>>(
        &mut self,
        arrivals: &Group<Frame<G>>,
        until: Time,
        out: &mut Outbox<Frame<G>, B, R>,
        handler: &mut E,
    ) -> bool {
        let Port {
            waiting,
            held,
            queued,
            tx,
            queues,
            ..
        } = self;
        let profile = &*tx.profile;
        let here = arrivals.kinds() | u64::from(*waiting);
        let all = *queued + arrivals.size() + u64::from(tx.on_wire);
        // the first says that one is no packet, or has no queue
        if here >> profile.classes.len() != 0 || all > profile.loss_free {
            return false;
        }
        let base = arrivals.base().as_ps();
        let visit = Visit {
            waiting: *waiting,
            arrivals,
            base,
            until: until.as_ps() - base,
            profile,
            wire: &profile.wire,
            edge: OutEdge(tx.number.into()),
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
        let open = here & !u64::from(*held);
        let others = open & open.wrapping_sub(1);
        let more = others & others.wrapping_sub(1);
        match (others == 0, more == 0, all > profile.mark_free) {
            (true, _, _) if open == 0 => {}
            (true, _, false) if E::IS_EMPTY => visit.one_class(queues, open, &mut sent, out),
            (true, _, false) if arrivals.kinds() & !open == 0 => {
                visit.one_class_handled(queues, open, &mut sent, out, handler);
            }
            (true, _, false) => {
                visit.by_priority::<1, false, _, _, _>(queues, open, &mut sent, out, handler)
            }
            (true, _, true) => {
                visit.by_priority::<1, true, _, _, _>(queues, open, &mut sent, out, handler)
            }
            (_, true, false) => {
                visit.by_priority::<2, false, _, _, _>(queues, open, &mut sent, out, handler);
            }
            (_, true, true) => {
                visit.by_priority::<2, true, _, _, _>(queues, open, &mut sent, out, handler);
            }
            _ if open.count_ones() as usize > MOST => return false,
            (.., false) => {
                visit.by_priority::<MOST, false, _, _, _>(queues, open, &mut sent, out, handler);
            }
            (.., true) => {
                visit.by_priority::<MOST, true, _, _, _>(queues, open, &mut sent, out, handler);
            }
        }
        for class in ones(arrivals.kinds() & !open) {
            let stay = visit.stay(&mut queues[class], arrivals.keys(class));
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
        tx.armed = *waiting & !*held != 0;
        true
    }
}

impl Behind<'_> {
    /// a packet of so many bytes leaves at `now`. returns the bytes behind it, those of a packet
    /// that comes at that time as well
    #[inline(always)]
    fn leaves<G: Copy>(&mut self, now: u64, bytes: u32, visit: &Visit<G>) -> u64 {
        while let Some((next, later)) = self.later.split_first()
            && next.after() <= now
        {
            self.bytes += u64::from(visit.packet(*next).bytes());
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

    /// bytes there as a packet leaves at `now`, which `left` has. `at_once`: it came then, and has
    /// not waited
    #[inline(always)]
    fn behind<G: Copy>(&mut self, now: u64, at_once: Option<Key>, visit: &Visit<G>) -> u64 {
        if !ONE {
            return self.behind_all(now, at_once, visit);
        }
        if at_once.is_some() {
            return self.others;
        }
        while let Some((key, later)) = self.later.split_first()
            && key.after() <= now
        {
            self.came += u64::from(visit.packet(*key).bytes());
            self.later = later;
        }
        self.came - self.left
    }

    #[inline(never)]
    fn behind_all<G: Copy>(&mut self, now: u64, at_once: Option<Key>, visit: &Visit<G>) -> u64 {
        let has_come = |key: &Key| match at_once {
            Some(own) => *key <= own,
            None => key.after() <= now,
        };
        for class in ones(visit.arrivals.kinds()) {
            let keys = visit.arrivals.keys(class);
            let counted = &mut self.counted[class];
            while let Some(key) = keys.get(*counted as usize).filter(|key| has_come(key)) {
                self.came += u64::from(visit.packet(*key).bytes());
                *counted += 1;
            }
        }
        self.came - self.left
    }
}

/// the class that sends next and when, and whether that packet has waited. `heads`: when the first
/// packet of each comes
#[inline(always)]
fn pick<const K: usize>(heads: &[Key; K], free_at: u64) -> Option<(usize, u64, bool)> {
    let (mut at, mut next) = (0, heads[0]);
    for (other, head) in heads.iter().enumerate().skip(1) {
        if *head < next {
            (at, next) = (other, *head);
        }
    }
    match next.after() >= free_at {
        true => Some((at, next.after(), false)),
        // some wait by then
        false => {
            let at = heads.iter().position(|head| head.after() <= free_at)?;
            Some((at, free_at, true))
        }
    }
}

impl<G: Copy> Visit<'_, G> {
    /// packets of `class` were there before
    #[inline(always)]
    fn waits(&self, class: usize) -> bool {
        self.waiting >> class & 1 != 0
    }

    /// a packet that comes. all do that are here
    #[inline(always)]
    fn packet(&self, key: Key) -> Queued<G> {
        match self.arrivals.message(key.place()) {
            (Frame::Packet(packet), Some(headers)) => Queued {
                fields: *packet,
                headers,
            },
            _ => unreachable!("a packet"),
        }
    }

    /// queues packets of a class. returns their bytes
    fn stay(&self, queue: &mut ClassQueue<G>, line: &[Key]) -> u64 {
        let before = queue.bytes;
        queue.packets.extend(line.iter().map(|key| {
            let queued = self.packet(*key);
            queue.bytes += u64::from(queued.bytes());
            queued
        }));
        queue.bytes - before
    }

    /// a packet leaves at `now`, in ps after `base`. `at_once`: `Backlog::behind`
    #[inline(always)]
    fn egress<const ONE: bool, B>(
        &self,
        (now, at_once): (u64, Option<Key>),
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
        let queue_length = || backlog.behind(now, at_once, self);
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
    ) {
        let class = open.trailing_zeros() as usize;
        let queue = &mut queues[class];
        let line = self.arrivals.keys(class);
        let mut free_at = self.base + sent.free_at;
        let until = self.base + self.until;
        let mut is_empty = true;
        if self.waits(class) {
            let before = queue.bytes;
            let first = queue.packets.iter().map_while(|packet| {
                let now = free_at;
                if now > until {
                    return None;
                }
                let (takes, delay) = self.wire.of(packet.bytes());
                free_at = now + takes;
                queue.bytes -= u64::from(packet.bytes());
                let frame = Frame::Packet(packet.fields);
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
            passed = out.send_line(self.edge, self.arrivals, line, |came, message| {
                let now = free_at.max(came.as_ps());
                let Frame::Packet(packet) = message else {
                    return None;
                };
                if now > until {
                    return None;
                }
                let (takes, delay) = self.wire.of(packet.bytes());
                free_at = now + takes;
                Some((Time::from_ps(now), delay))
            });
            if let Some(last) = passed.checked_sub(1) {
                sent.last = (self.packet(line[last]).bytes(), class as u8);
                sent.packets += passed;
            }
        }
        sent.free_at = free_at - self.base;
        if passed < line.len() {
            let stay = self.stay(queue, &line[passed..]);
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
        let mut send = |now, at_once, (packet, headers): (&mut Fields<G>, Slot)| {
            let handler = (&mut *handler, &mut store);
            self.egress(
                (now, at_once),
                (&mut *packet, headers),
                &mut backlog,
                handler,
            );
            last = packet.bytes();
            let (takes, delay) = self.wire.of(last);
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
                let delay = send(now, None, (&mut fields, packet.headers));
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
            let (mut nth, waited) = (0, Cell::new(false));
            let when = |came: Time, _: &Frame<G>| {
                let came = came.as_ps() - self.base;
                waited.set(came < free_at.get());
                let now = came.max(free_at.get());
                (now <= self.until).then(|| Time::from_ps(self.base + now))
            };
            let change = |now: Time, frame: &mut Frame<G>, headers: Option<Slot>| {
                let (Frame::Packet(packet), Some(headers)) = (frame, headers) else {
                    unreachable!("a packet");
                };
                let at_once = (!waited.get()).then(|| line[nth]);
                nth += 1;
                send(now.as_ps() - self.base, at_once, (packet, headers))
            };
            passed = out.send_line_changed(self.edge, self.arrivals, line, when, change);
            sent.packets += passed;
        }
        out.bodies = store;
        (sent.last, sent.added) = ((last, class as u8), backlog.added);
        sent.free_at = free_at.get();
        if passed < line.len() {
            let stay = self.stay(queue, &line[passed..]);
            sent.stay = sent.stay.wrapping_add(stay);
        }
    }

    /// it is of `K` classes at most: `open` has a bit for each. `MARKS`: some may be marked
    #[inline(never)]
    fn by_priority<const K: usize, const MARKS: bool, B, R, E: EgressHandler<G, B>>(
        &self,
        queues: &mut [ClassQueue<G>],
        open: u64,
        sent: &mut Sent,
        out: &mut Outbox<Frame<G>, B, R>,
        handler: &mut E,
    ) {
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
        let (mut free_at, mut last) = (sent.free_at, sent.last);
        let is_changed = MARKS || !E::IS_EMPTY;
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
                let (at, now, waited) = match left {
                    0 if is_changed => pick(&heads, free_at)?,
                    0 => return None,
                    _ => {
                        let is_there = |at: &usize| {
                            let queue = &queues[classes[*at]].packets;
                            !queue.is_empty() || heads[*at].after() <= free_at
                        };
                        ((0..K).find(is_there)?, free_at, true)
                    }
                };
                // `Key::NEVER` is later than any
                if now > self.until {
                    return None;
                }
                let at_once = (!waited).then_some(heads[at]);
                let queued = match left {
                    0 => None,
                    _ => queues[classes[at]].packets.pop_front(),
                };
                let next = match queued {
                    Some(queued) => {
                        let bytes = u64::from(queued.bytes());
                        queues[classes[at]].bytes -= bytes;
                        *stay = stay.wrapping_sub(bytes);
                        left -= 1;
                        queued
                    }
                    None => {
                        let next = self.packet(heads[at]);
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
                if MARKS {
                    let behind = behind[at].leaves(now, last.0, self);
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
                        (now, at_once),
                        (&mut packet, headers),
                        &mut backlog,
                        handler,
                    );
                    last.0 = packet.bytes();
                }
                let (takes, delay) = self.wire.of(last.0);
                free_at = now + takes;
                let now = Time::from_ps(self.base + now);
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
                let (at, now, _) = pick(&heads, free_at)?;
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
                let stay = self.stay(&mut queues[class], line);
                sent.stay = sent.stay.wrapping_add(stay);
            }
        }
    }
}
