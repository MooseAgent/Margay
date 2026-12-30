//! a visit in which few bytes are in a port: with the packet on the wire they are no more than any
//! class has room for. so none is cut or dropped, and most never enter a queue. what comes is in
//! order for each class, and the port goes by strict priority between these. if the bytes are also
//! no more than any class may have without marks, how long a queue is does not matter at all

use super::sweep::{Serialization, ones};
use super::{Class, Port, Profile, Queued};
use crate::kernel::{Due, Group, OutEdge, Outbox, Time};
use crate::model::packet::Frame;
use crate::model::random::Random;

/// with more classes in one visit a port goes through its queues
const MOST: usize = 8;

/// what the loops need. times are in ps after `base`
#[derive(Clone, Copy)]
struct Visit<'a> {
    /// `Port::waiting`. in a large network the queues are out of the cache, and most are empty
    waiting: u32,
    arrivals: &'a Group<'a, Frame>,
    base: u64,
    until: u64,
    profile: &'a Profile,
    wire: &'a Serialization,
    edge: OutEdge,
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
    marked: &'a mut u64,
    random: &'a mut Random,
}

/// a class that marks a packet by what it leaves behind
#[derive(Clone, Copy, Default)]
struct Behind<'a> {
    /// what comes after the last packet has left
    later: &'a [Due],
    /// of what came before
    bytes: u64,
}

impl Port {
    /// all that a plain port does up to `until`, if it is such a visit. else it does nothing, and
    /// returns false
    #[inline(never)]
    pub(in crate::model) fn calm<B, R>(
        &mut self,
        arrivals: &Group<Frame>,
        until: Time,
        out: &mut Outbox<Frame, B, R>,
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
        if here >> profile.classes.len() != 0 || all > profile.room {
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
        };
        let mut sent = Sent {
            free_at: tx.free_at.as_ps().saturating_sub(base),
            packets: 0,
            last: (0, 0),
            stay: 0,
            marked: &mut tx.marked,
            random: &mut tx.random,
        };
        // those that may send, without the first and the second
        let open = here & !u64::from(*held);
        let others = open & open.wrapping_sub(1);
        let more = others & others.wrapping_sub(1);
        match (others == 0, more == 0, all > profile.quiet) {
            (true, _, _) if open == 0 => {}
            (true, _, false) => visit.one_class(queues, open, &mut sent, out),
            (true, _, true) => visit.by_priority::<1, true, _, _>(queues, open, &mut sent, out),
            (_, true, false) => visit.by_priority::<2, false, _, _>(queues, open, &mut sent, out),
            (_, true, true) => visit.by_priority::<2, true, _, _>(queues, open, &mut sent, out),
            _ if open.count_ones() as usize > MOST => return false,
            (.., false) => visit.by_priority::<MOST, false, _, _>(queues, open, &mut sent, out),
            (.., true) => visit.by_priority::<MOST, true, _, _>(queues, open, &mut sent, out),
        }
        for class in ones(arrivals.kinds() & !open) {
            sent.stay += visit.stay(&mut queues[class], arrivals.dues(class));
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
            ..
        } = sent;
        if packets > 0 {
            (tx.free_at, tx.until) = profile.wire.ends(base + free_at);
            (tx.on_wire, tx.class) = (last.0 as u16, last.1);
            tx.packets += packets as u64;
        }
        tx.bytes = (tx.bytes + arrivals.size()).wrapping_sub(stay);
        *queued = queued.wrapping_add(stay);
        tx.armed = *waiting & !*held != 0;
        true
    }
}

impl Behind<'_> {
    /// a packet of so many bytes leaves at `now`. returns the bytes behind it, those of a packet
    /// that comes at that time as well
    #[inline(always)]
    fn leaves(&mut self, now: u64, bytes: u32, visit: &Visit) -> u64 {
        while let Some((next, later)) = self.later.split_first()
            && next.after() <= now
        {
            self.bytes += u64::from(visit.packet(*next).packet.bytes());
            self.later = later;
        }
        self.bytes -= u64::from(bytes);
        self.bytes
    }
}

/// the class that sends next and when, and whether that packet has waited. `heads`: when the first
/// packet of each comes
#[inline(always)]
fn pick<const K: usize>(heads: &[Due; K], free_at: u64) -> Option<(usize, u64, bool)> {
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

impl Visit<'_> {
    /// packets of `class` were there before
    #[inline(always)]
    fn waits(&self, class: usize) -> bool {
        self.waiting >> class & 1 != 0
    }

    /// a packet that comes. all do that are here
    #[inline(always)]
    fn packet(&self, due: Due) -> Queued {
        match self.arrivals.message(due.place()) {
            (Frame::Packet(packet), Some(headers)) => Queued {
                packet: *packet,
                headers,
            },
            _ => unreachable!("a packet"),
        }
    }

    /// queues packets of a class. returns their bytes
    fn stay(&self, queue: &mut Class, line: &[Due]) -> u64 {
        let before = queue.bytes;
        queue.packets.extend(line.iter().map(|due| {
            let queued = self.packet(*due);
            queue.bytes += u64::from(queued.packet.bytes());
            queued
        }));
        queue.bytes - before
    }

    /// all that may be sent is of one class, and none is marked
    // a function for itself: the loop needs all registers
    #[inline(never)]
    fn one_class<B, R>(
        &self,
        queues: &mut [Class],
        open: u64,
        sent: &mut Sent,
        out: &mut Outbox<Frame, B, R>,
    ) {
        let class = open.trailing_zeros() as usize;
        let queue = &mut queues[class];
        let line = self.arrivals.dues(class);
        let mut free_at = self.base + sent.free_at;
        let until = self.base + self.until;
        let mut is_empty = true;
        if self.waits(class) {
            let before = queue.bytes;
            let first = queue
                .packets
                .iter()
                .map_while(|Queued { packet, headers }| {
                    let now = free_at;
                    if now > until {
                        return None;
                    }
                    let (takes, delay) = self.wire.of(packet.bytes());
                    free_at = now + takes;
                    queue.bytes -= u64::from(packet.bytes());
                    let frame = Frame::Packet(*packet);
                    Some((Time::from_ps(now), delay, frame, Some(*headers)))
                });
            let drained = out.send_all(self.edge, first);
            if let Some(last) = drained.checked_sub(1) {
                sent.last = (queue.packets[last].packet.bytes(), class as u8);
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
                sent.last = (self.packet(line[last]).packet.bytes(), class as u8);
                sent.packets += passed;
            }
        }
        sent.free_at = free_at - self.base;
        if passed < line.len() {
            let stay = self.stay(queue, &line[passed..]);
            sent.stay = sent.stay.wrapping_add(stay);
        }
    }

    /// it is of `K` classes at most: `open` has a bit for each. `MARKS`: some may be marked
    #[inline(never)]
    fn by_priority<const K: usize, const MARKS: bool, B, R>(
        &self,
        queues: &mut [Class],
        open: u64,
        sent: &mut Sent,
        out: &mut Outbox<Frame, B, R>,
    ) {
        let first = |line: &[Due]| line.first().copied().unwrap_or(Due::NEVER);
        let (mut classes, mut lines) = ([0; K], [&[][..]; K]);
        let (mut behind, mut left) = ([Behind::default(); K], 0);
        for (at, class) in (0..K).zip(ones(open)) {
            (classes[at], lines[at]) = (class, self.arrivals.dues(class));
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
        // as long as one waits from before, so does the port not wait for one that comes
        if left > 0 || MARKS {
            let Sent {
                stay,
                marked,
                random,
                ..
            } = sent;
            let next = std::iter::from_fn(|| {
                let (at, now, waited) = match left {
                    0 if MARKS => pick(&heads, free_at)?,
                    0 => return None,
                    _ => {
                        let is_there = |at: &usize| {
                            let queue = &queues[classes[*at]].packets;
                            !queue.is_empty() || heads[*at].after() <= free_at
                        };
                        ((0..K).find(is_there)?, free_at, true)
                    }
                };
                // `Due::NEVER` is later than any
                if now > self.until {
                    return None;
                }
                let queued = match left {
                    0 => None,
                    _ => queues[classes[at]].packets.pop_front(),
                };
                let next = match queued {
                    Some(queued) => {
                        let bytes = u64::from(queued.packet.bytes());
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
                    mut packet,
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
                let (takes, delay) = self.wire.of(last.0);
                free_at = now + takes;
                let now = Time::from_ps(self.base + now);
                Some((now, delay, Frame::Packet(packet), Some(headers)))
            });
            sent.packets = out.send_all(self.edge, next);
        }
        if left == 0 && !MARKS {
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
