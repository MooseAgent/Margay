//! the packet buffer of a switch, shared by the queues of its ports, and priority flow
//! control from what each port has put into it. a packet counts for the port and the class that
//! it came in with, also where a program sends it on in another class. for the classes of
//! `Cbfc` each port has room of its own.
//! simplified: a packet counts from its last bit in until its transmission begins

use super::NO_PORT;
use super::cbfc::Cbfc;
use super::checks::check_range;
use super::classes::Classes;
use super::packet::{Control, Frame};
use super::port::{ClassFlowControl, FlowControl, Port, Serialization, Was};
use super::port_set::PortSet;
use crate::kernel::{Delivery, Duration, Group, Key, Time, sort};
use std::cmp::Ordering;
use std::collections::VecDeque;

/// bytes: 1 TiB, as good as no limit. times an `Alpha` they fit in 64 bits
pub(super) const MOST: u64 = 1 << 40;

/// the buffer every switch has
#[derive(Clone, Copy, Debug)]
pub struct Buffer {
    /// with an `Alpha` up to 2^40
    pub size: u64,
    /// dynamic thresholds (Choudhury and Hahne, 1998): a queue may hold this many times
    /// the bytes that are free. without it a queue is held to its own size alone
    pub alpha: Option<Alpha>,
    pub pfc: Option<Pfc>,
    /// for other classes than PFC. each port has room of its own for the packets its credits
    /// stand for, and the rest of `size` is shared
    pub cbfc: Option<Cbfc>,
    /// the switch keeps the most bytes that it has held, for `Switch::buffer_watermark`. a run is
    /// slower with it
    pub watermark: bool,
}

impl Buffer {
    /// shared up to the size of each queue, and nothing else
    pub const fn new(size: u64) -> Buffer {
        Buffer {
            size,
            alpha: None,
            pfc: None,
            cbfc: None,
            watermark: false,
        }
    }

    #[track_caller]
    pub(super) fn check(&self) {
        let is_shared = |pfc: Pfc| matches!(pfc.xoff, Xoff::Free(_));
        if self.alpha.is_some() || self.pfc.is_some_and(is_shared) {
            check_range("size", self.size, ..=MOST);
        }
        if let Some(pfc) = self.pfc {
            check_range("pfc.xon_offset", pfc.xon_offset, ..=MOST);
        }
        if let Some(cbfc) = &self.cbfc {
            cbfc.check();
        }
        let both = self.paused() & self.credited();
        assert!(
            both == Classes::default(),
            "pfc.classes and cbfc.classes both have {both:?}, and a class is lossless by one of them"
        );
    }

    /// the classes of PFC
    pub(super) fn paused(&self) -> Classes {
        self.pfc.map(|pfc| pfc.classes).unwrap_or_default()
    }

    /// and those with credits
    #[inline(always)]
    pub(super) fn credited(&self) -> Classes {
        self.cbfc.map_or(Classes::default(), |cbfc| cbfc.classes)
    }

    /// bytes set aside at a switch of this many ports
    pub(super) fn reserved(&self, ports: usize) -> u64 {
        let port = self.cbfc.map_or(0, |cbfc| cbfc.reserved());
        port.saturating_mul(ports as u64)
    }
}

/// a ratio, `Alpha::new(1, 8)` for one eighth
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Alpha {
    numerator: u16,
    denominator: u16,
}

impl Alpha {
    #[track_caller]
    pub const fn new(numerator: u16, denominator: u16) -> Alpha {
        assert!(denominator > 0, "the denominator of an alpha is 0");
        Alpha {
            numerator,
            denominator,
        }
    }

    /// of `MOST` bytes at most
    pub(super) fn of(self, bytes: u64) -> u64 {
        bytes * u64::from(self.numerator) / u64::from(self.denominator)
    }

    /// 1 at most
    pub(super) fn is_share(self) -> bool {
        self.numerator <= self.denominator
    }
}

/// priority flow control: an ingress port whose packets of one class hold more of the
/// buffer than `xoff` pauses that class at the far end of its link
#[derive(Clone, Copy, Debug)]
pub struct Pfc {
    /// that are lossless. their queues take what the buffer has room for, are FIFO, and have no
    /// part in trimming
    pub classes: Classes,
    pub xoff: Xoff,
    /// the pause is lifted once the port holds this many bytes less than `xoff`, or none
    pub xon_offset: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Xoff {
    Bytes(u64),
    /// this many times the bytes that are free
    Free(Alpha),
}

/// what one ingress port holds of one class
#[derive(Clone, Default)]
struct Ingress {
    bytes: u64,
    paused: bool,
    /// it may reach a threshold in this visit: what changes it is noted
    is_noted: bool,
}

/// what a port that is run by itself has done to the buffer
#[derive(Clone, Copy, PartialEq, Eq)]
struct Change {
    /// `Shared::key` of when it did
    key: u64,
    /// in `Shared::ingress`
    slot: u32,
    /// how many more it holds
    bytes: i32,
}

impl Ord for Change {
    #[inline(always)]
    fn cmp(&self, other: &Change) -> Ordering {
        self.key.cmp(&other.key)
    }
}

impl PartialOrd for Change {
    #[inline(always)]
    fn partial_cmp(&self, other: &Change) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// the buffer during a run
#[derive(Clone)]
pub(super) struct Shared {
    buffer: Buffer,
    classes: usize,
    /// what is not set aside, and how much of that is used
    size: u64,
    used: u64,
    /// used of what is set aside. counted for `peak` alone
    credited: u64,
    /// most it ever held, if `Buffer::watermark` asks for it
    peak: u64,
    /// ports that PFC has paused, each class for itself
    paused: u32,
    /// bytes of the longest packet so far
    pub(super) longest: u32,
    /// of a visit that runs ports by themselves: ports that may have an effect on another, or
    /// another on them. they go in order, after the rest, and with what those have noted
    pub(super) coupled: PortSet,
    /// of these, what comes in: where, and the port it leaves at
    pub(super) arrivals: Vec<(Key, u32)>,
    /// all that changes the buffer is noted, as what it holds at a time matters
    by_time: bool,
    /// places in `ingress` with `Ingress::is_noted`
    noted: Vec<u32>,
    changes: Vec<Change>,
    /// the first time of the visit
    since: Time,
    /// so many of them are applied
    applied: usize,
    /// the sum of the most that each port has held in it, above what was there before
    above: u64,
    /// for `couple`, by place in `ingress`: bytes that come in, and those that may leave
    came: Vec<u64>,
    left: Vec<u64>,
    /// per port and lossless class
    ingress: Vec<Ingress>,
    /// per port and lossless class, the packets queued: place in `ingress`, bytes
    queued: Vec<VecDeque<(u32, u32)>>,
}

/// which ports have an effect on each other in a visit
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Coupling {
    None,
    /// those in `Shared::coupled`
    Some,
    /// no port can be told from the others
    All,
}

/// place among all of its time of what port 0 sends as its wire is free: after all that comes at
/// that time. that of a message is `Key::rank`
pub(super) const SENT: u64 = 1 << u32::BITS;

/// a visit has to be shorter for `Shared::key`
const TOO_LONG: Duration = Duration::from_ps(1 << (u64::BITS - 33));

/// no place in `Shared::ingress`, for a packet that came in at no port or without PFC
pub(super) const NOWHERE: u32 = u32::MAX;

impl Shared {
    pub(super) fn new<G: Copy>(buffer: Buffer, ports: &[Port<G>]) -> Shared {
        let classes = ports.iter().map(Port::classes).max().unwrap_or(0);
        let slots = buffer.pfc.map_or(0, |_| ports.len() * classes);
        Shared {
            buffer,
            classes,
            size: buffer.size - buffer.reserved(ports.len()),
            used: 0,
            credited: 0,
            peak: 0,
            paused: 0,
            longest: 0,
            coupled: PortSet::new(ports.len()),
            arrivals: Vec::new(),
            by_time: buffer.watermark,
            noted: Vec::new(),
            changes: Vec::new(),
            since: Time::ZERO,
            applied: 0,
            above: 0,
            came: vec![0; slots],
            left: vec![0; slots],
            ingress: vec![Ingress::default(); slots],
            queued: vec![VecDeque::new(); slots],
        }
    }

    pub(super) fn watermark(&self) -> Option<u64> {
        self.buffer.watermark.then_some(self.peak)
    }

    /// whether it holds what `ports` have queued, and knows of each lossless packet there
    pub(super) fn counts<G: Copy>(&self, ports: &[Port<G>]) -> bool {
        let queued = |classes| {
            ports
                .iter()
                .map(|port| port.queued_in(classes))
                .sum::<u64>()
        };
        let credited = match self.buffer.watermark {
            true => queued(self.credited()),
            false => 0,
        };
        let knows = |(number, port): (u32, &Port<G>)| {
            let mut lossless =
                (0..port.classes() as u8).filter(|class| self.lossless(*class).is_some());
            lossless.all(|class| {
                let queued = &self.queued[self.slot(number, class)];
                let bytes = queued.iter().map(|(_, bytes)| u64::from(*bytes)).sum();
                (queued.len(), bytes) == (port.packets(class), port.class_queue_length(class))
            })
        };
        (self.used, self.credited) == (queued(!self.credited()), credited)
            && (0..).zip(ports).all(knows)
    }

    fn lossless(&self, class: u8) -> Option<Pfc> {
        let pfc = self.buffer.pfc?;
        pfc.classes.has(class).then_some(pfc)
    }

    /// the classes for which room is set aside, a bit each
    #[inline(always)]
    pub(super) fn credited(&self) -> u32 {
        self.buffer.credited().bits()
    }

    /// room for `class` is set aside
    #[inline(always)]
    fn is_credited(&self, class: u8) -> bool {
        self.credited() >> class & 1 != 0
    }

    /// bytes that no queue has, of what they share
    pub(super) fn free(&self) -> u64 {
        self.size - self.used
    }

    /// bytes a queue of `class` that holds `held` may hold now
    pub(super) fn limit(&self, class: u8, held: u64) -> u64 {
        if self.is_credited(class) {
            return u64::MAX;
        }
        let free = self.free();
        let share = match (self.lossless(class), self.buffer.alpha) {
            (None, Some(alpha)) => alpha.of(free),
            _ => u64::MAX,
        };
        share.min(held + free)
    }

    fn slot(&self, port: u32, class: u8) -> usize {
        port as usize * self.classes + usize::from(class)
    }

    /// a queue of `class` went from `before` to `after` bytes
    pub(super) fn changed(&mut self, class: u8, before: u64, after: u64) {
        if !self.is_credited(class) {
            self.used = self.used + after - before;
        } else if self.buffer.watermark {
            self.credited = self.credited + after - before;
        }
        self.peak = self.peak.max(self.used + self.credited);
    }

    /// whether no port has an effect on another while so many bytes come in: all that the buffer
    /// can hold then is within what one queue may hold, and what one port may bring
    pub(super) fn leaves_ports_apart(&self, bytes: u64) -> bool {
        // a queue counts the packet on its wire too
        let most = self.used + bytes + u64::from(self.longest);
        let within = |alpha: Alpha| most <= alpha.of(self.size.saturating_sub(most));
        let xoff = |pfc: Pfc| match pfc.xoff {
            Xoff::Bytes(bytes) => most <= bytes,
            Xoff::Free(alpha) => within(alpha),
        };
        // what a port with credits does is not counted by its time
        let is_counted = self.buffer.cbfc.is_none() || !self.buffer.watermark;
        is_counted
            && self.paused == 0
            && most <= self.size
            && self.buffer.alpha.is_none_or(within)
            && self.buffer.pfc.is_none_or(xoff)
    }

    /// where that bound says nothing: finds the ports that are `coupled` in a visit up to `until`
    #[inline(never)]
    pub(super) fn couple<G: Copy>(
        &mut self,
        until: Time,
        ports: &[Port<G>],
        arrivals: impl Iterator<Item = Delivery<Frame<G>>>,
    ) -> Coupling {
        if until - self.since >= TOO_LONG {
            return Coupling::All;
        }
        self.came.fill(0);
        let (mut all, mut lossy) = (0, 0);
        for delivery in arrivals {
            let packet = match &delivery.message {
                Frame::Packet(packet) => packet,
                // a port that drops all it has queued gives that back in order alone
                Frame::Control(Control::LossOfSignal { .. } | Control::Connect(_)) => {
                    return Coupling::All;
                }
                Frame::Control(_) => continue,
            };
            let (class, bytes) = (packet.class(), u64::from(packet.bytes()));
            all += bytes;
            match self.lossless(class) {
                Some(_) => {
                    let slot = self.slot(delivery.from.0, class);
                    self.came[slot] += bytes;
                }
                None => lossy += bytes,
            }
        }
        // a queue counts the packet on its wire too
        let longest = u64::from(self.longest);
        let most = self.used + all + longest;
        if most > self.size {
            return Coupling::All;
        }
        if let Some(pfc) = self.buffer.pfc {
            let left = match self.paused {
                0 => 0,
                _ => self.find_left(until, ports),
            };
            let least = self.used.saturating_sub(left);
            let (lowest, highest) = (self.xoff_with(pfc, most), self.xoff_with(pfc, least));
            let classes = pfc
                .classes
                .iter()
                .take_while(|class| usize::from(*class) < self.classes);
            for (class, port) in
                classes.flat_map(|class| (0..ports.len() as u32).map(move |port| (class, port)))
            {
                let slot = self.slot(port, class);
                let ingress = &mut self.ingress[slot];
                let stays = match ingress.paused {
                    true => {
                        let bytes = ingress.bytes - self.left[slot];
                        bytes > 0 && bytes + pfc.xon_offset > highest
                    }
                    false => ingress.bytes + self.came[slot] <= lowest,
                };
                if !stays {
                    ingress.is_noted = true;
                    self.noted.push(slot as u32);
                    self.coupled.insert(port);
                    self.by_time |= matches!(pfc.xoff, Xoff::Free(_));
                }
            }
        }
        if let Some(alpha) = self.buffer.alpha
            && lossy > 0
        {
            let limit = alpha.of(self.size - most);
            for (number, port) in (0..).zip(ports) {
                if self.lossy_queue_length(port) + lossy + longest > limit {
                    self.coupled.insert(number);
                    self.by_time = true;
                }
            }
        }
        match self.coupled.is_empty() {
            true => Coupling::None,
            false => Coupling::Some,
        }
    }

    /// of the longest queue of a port that is not lossless
    fn lossy_queue_length<G: Copy>(&self, port: &Port<G>) -> u64 {
        let lossy = (0..port.classes() as u8).filter(|class| self.lossless(*class).is_none());
        let queues = lossy.map(|class| port.class_queue_length(class));
        queues.max().unwrap_or(0)
    }

    /// `left`, for classes that are paused. returns how much may leave all queues. packets leave
    /// no sooner than one after the other at link speed
    fn find_left<G: Copy>(&mut self, until: Time, ports: &[Port<G>]) -> u64 {
        let Some(pfc) = self.buffer.pfc else {
            return 0;
        };
        self.left.fill(0);
        let mut all = 0;
        for (number, port) in (0..).zip(ports) {
            if let Xoff::Free(_) = pfc.xoff {
                let sent = port.speed().bytes(until - self.since) + u64::from(self.longest);
                all += sent.min(port.queue_length());
            }
            let classes = pfc.classes.iter();
            for class in classes.take_while(|class| usize::from(*class) < port.classes()) {
                let mut at = self.since.max(port.free_at()).as_ps();
                for &(from, bytes) in &self.queued[self.slot(number, class)] {
                    if at > until.as_ps() {
                        break;
                    }
                    if let Some(left) = self.left.get_mut(from as usize) {
                        *left += u64::from(bytes);
                    }
                    at += port.takes(bytes);
                }
            }
        }
        all
    }

    /// whether ports that are run by themselves note what they change
    #[inline(always)]
    pub(super) fn takes_notes(&self) -> bool {
        self.by_time || !self.noted.is_empty()
    }

    /// it does of what counts for this place in `ingress`
    #[inline(always)]
    fn is_noted(&self, slot: u32) -> bool {
        let ingress = self.ingress.get(slot as usize);
        self.by_time || ingress.is_some_and(|ingress| ingress.is_noted)
    }

    /// `changed`, by a port that is run by itself: it holds so many bytes more. `slot`: what
    /// `holds` and `lets_go` say
    #[inline(always)]
    pub(super) fn count(&mut self, when: (Time, u64), slot: u32, more: i64) {
        if !self.by_time {
            self.used = self.used.wrapping_add_signed(more);
        }
        match self.is_noted(slot) {
            true => self.note(when, slot, more),
            false => self.shifts(slot, more),
        }
    }

    #[inline(always)]
    fn note(&mut self, when: (Time, u64), slot: u32, more: i64) {
        self.changes.push(Change {
            key: self.key(when),
            slot,
            bytes: more as i32,
        });
    }

    /// orders the changes of a visit by time, and then by their place among all of that time
    #[inline(always)]
    fn key(&self, (time, place): (Time, u64)) -> u64 {
        (time - self.since).as_ps() << 33 | place
    }

    /// a visit begins, and no port is `coupled`. false: it is too long to run ports by themselves
    #[inline(always)]
    pub(super) fn begin(&mut self, since: Time, until: Time) -> bool {
        for slot in self.noted.drain(..) {
            self.ingress[slot as usize].is_noted = false;
        }
        self.coupled.clear();
        self.by_time = self.buffer.watermark;
        self.since = since;
        until - since < TOO_LONG
    }

    /// puts the changes in order, for `apply`
    pub(super) fn sort_changes(&mut self) {
        sort(&mut self.changes);
        self.applied = 0;
    }

    /// makes those before `end`, up to the first with which PFC pauses a class or lets it go on.
    /// returns when that is, its port and class, and whether it is paused
    #[inline(always)]
    pub(super) fn apply(&mut self, end: (Time, u64)) -> Option<(Time, (u32, u8), bool)> {
        let end = match end.0 < self.since + TOO_LONG {
            true => self.key(end),
            false => u64::MAX,
        };
        while let Some(&change) = self.changes.get(self.applied)
            && change.key < end
        {
            self.applied += 1;
            if self.by_time {
                self.used = self.used.wrapping_add_signed(change.bytes.into());
                self.peak = self.peak.max(self.used + self.credited);
            }
            if let Some(paused) = self.moves(change.slot, change.bytes.into()) {
                let now = self.since + Duration::from_ps(change.key >> 33);
                return Some((now, self.place(change.slot), paused));
            }
        }
        None
    }

    /// ends a visit with ports that are coupled
    pub(super) fn end_changes(&mut self) {
        self.changes.clear();
        self.above = 0;
    }

    /// `count`, `holds` and `lets_go` for all that port `number` has done in such a visit. all of
    /// `arrivals` came, and what it held went from `before` to `after`, without classes that have
    /// credits. not if it takes notes
    #[inline(always)]
    pub(super) fn count_all<G: Copy>(
        &mut self,
        (number, port): (u32, &Port<G>),
        (before, after): (u64, u64),
        arrivals: &Group<Frame<G>>,
    ) {
        self.used = self.used + after - before;
        let Some(pfc) = self.buffer.pfc else {
            return;
        };
        let classes = self.classes;
        for class in pfc
            .classes
            .iter()
            .map(usize::from)
            .take_while(|class| *class < classes)
        {
            let came = match arrivals.kinds() >> class & 1 {
                0 => &[][..],
                _ => arrivals.keys(class),
            };
            let (slot, class) = (self.slot(number, class as u8), class as u8);
            let (there, after) = (self.queued[slot].len(), port.packets(class));
            if there + after == 0 {
                continue;
            }
            // first in, first out
            let left = (there + came.len() - after).min(there);
            for _ in 0..left {
                if let Some((slot, bytes)) = self.lets_go(number, class) {
                    self.shifts(slot, -i64::from(bytes));
                }
            }
            let stay = after - (there - left);
            for key in &came[came.len() - stay..] {
                let from = arrivals.from(key.place()).0;
                let (frame, _) = arrivals.message(key.place());
                let slot = self.holds((from, class), (number, class), frame.bytes());
                self.shifts(slot, frame.bytes().into());
            }
        }
    }

    /// `changed`, over the turn of one port: at most so many bytes above what it held before
    #[inline(always)]
    pub(super) fn rose(&mut self, bytes: u64) {
        self.above += bytes;
    }

    /// ends a visit in which no port was coupled
    pub(super) fn settle(&mut self) {
        // the order of all changes matters only if they can add up to a new peak
        let may_peak = self.used + std::mem::take(&mut self.above) > self.peak;
        if may_peak {
            self.sort_changes();
        }
        for at in 0..self.changes.len() {
            let Change { slot, bytes, .. } = self.changes[at];
            self.used = self.used.wrapping_add_signed(bytes.into());
            if may_peak {
                self.peak = self.peak.max(self.used);
            }
            self.shifts(slot, bytes.into());
        }
        self.changes.clear();
    }

    /// a packet of `bytes` that came in at one port and class was queued at another. whether
    /// that pauses the class it came in with, at the far end of the port it came in at
    pub(super) fn stored(&mut self, from: (u32, u8), to: (u32, u8), bytes: u32) -> bool {
        let slot = self.holds(from, to, bytes);
        self.moves(slot, bytes.into()) == Some(true)
    }

    /// the oldest packet of `class` at `port` left. the port and class it came in with, if that
    /// lifts the pause there
    pub(super) fn released(&mut self, port: u32, class: u8) -> Option<(u32, u8)> {
        let (slot, bytes) = self.lets_go(port, class)?;
        let resumes = self.moves(slot, -i64::from(bytes)) == Some(false);
        resumes.then(|| self.place(slot))
    }

    /// a packet that came in at one port and class is queued at another. the place in `ingress`
    /// that it counts for
    #[inline(always)]
    pub(super) fn holds(
        &mut self,
        (from, came): (u32, u8),
        (to, class): (u32, u8),
        bytes: u32,
    ) -> u32 {
        if self.lossless(class).is_none() {
            return NOWHERE;
        }
        let slot = self.counts_for(from, came);
        let to = self.slot(to, class);
        self.queued[to].push_back((slot, bytes));
        slot
    }

    /// the place in `ingress` of what comes in there, if PFC counts it
    #[inline(always)]
    fn counts_for(&self, from: u32, came: u8) -> u32 {
        match from != NO_PORT && self.lossless(came).is_some() {
            true => self.slot(from, came) as u32,
            false => NOWHERE,
        }
    }

    /// the oldest packet of `class` at `port` leaves. the place in `ingress` that it counted for,
    /// and its bytes
    #[inline(always)]
    pub(super) fn lets_go(&mut self, port: u32, class: u8) -> Option<(u32, u32)> {
        self.lossless(class)?;
        let slot = self.slot(port, class);
        self.queued[slot].pop_front()
    }

    /// port and class of a place in `ingress`
    fn place(&self, slot: u32) -> (u32, u8) {
        let classes = self.classes as u32;
        (slot / classes, (slot % classes) as u8)
    }

    /// a place in `ingress` has so many bytes more. whether PFC pauses the class there from now on,
    /// or lets it go on
    #[inline(always)]
    fn moves(&mut self, slot: u32, more: i64) -> Option<bool> {
        let pfc = self.buffer.pfc?;
        let xoff = self.xoff(pfc);
        let ingress = self.ingress.get_mut(slot as usize)?;
        ingress.bytes = ingress.bytes.wrapping_add_signed(more);
        let changes = match (ingress.paused, more > 0) {
            (false, true) => ingress.bytes > xoff,
            (true, false) => ingress.bytes == 0 || ingress.bytes + pfc.xon_offset <= xoff,
            _ => false,
        };
        if !changes {
            return None;
        }
        ingress.paused ^= true;
        match ingress.paused {
            true => self.paused += 1,
            false => self.paused -= 1,
        }
        Some(ingress.paused)
    }

    /// the same where no threshold is reached
    #[inline(always)]
    fn shifts(&mut self, slot: u32, more: i64) {
        if cfg!(debug_assertions) {
            assert_eq!(
                self.moves(slot, more),
                None,
                "a port has an effect on another"
            );
        } else if let Some(ingress) = self.ingress.get_mut(slot as usize) {
            ingress.bytes = ingress.bytes.wrapping_add_signed(more);
        }
    }

    /// PFC has paused `class` at the far end of `port`
    pub(super) fn pauses(&self, port: u32, class: u8) -> bool {
        let ingress = self.ingress.get(self.slot(port, class));
        self.lossless(class).is_some() && ingress.is_some_and(|ingress| ingress.paused)
    }

    /// `port` dropped all it had queued. call until it gives nothing: the pauses that lifts
    pub(super) fn emptied(&mut self, port: u32) -> Option<(u32, u8)> {
        let classes = if self.queued.is_empty() {
            0
        } else {
            self.classes
        };
        (0..classes as u8).find_map(|class| {
            while !self.queued[self.slot(port, class)].is_empty() {
                let lifted = self.released(port, class);
                if lifted.is_some() {
                    return lifted;
                }
            }
            None
        })
    }

    fn xoff(&self, pfc: Pfc) -> u64 {
        self.xoff_with(pfc, self.used)
    }

    /// with so many bytes used
    #[inline(always)]
    fn xoff_with(&self, pfc: Pfc, used: u64) -> u64 {
        match pfc.xoff {
            Xoff::Bytes(bytes) => bytes,
            Xoff::Free(alpha) => alpha.of(self.size - used),
        }
    }
}

/// what a port changes in the buffer while it is run by itself, for a loop that says when each
/// packet leaves
pub(super) struct Changes<'a, 'g, G> {
    pub shared: &'a mut Shared,
    pub port: u32,
    pub arrivals: &'a Group<'g, Frame<G>>,
}

impl<G: Copy> Changes<'_, '_, G> {
    /// a packet begins at `now`, in ps
    #[inline(always)]
    fn leaves(&mut self, now: u64, class: u8, was: Was) {
        let Changes {
            shared,
            port,
            arrivals,
        } = self;
        let now = (Time::from_ps(now), SENT | u64::from(*port));
        let bytes = i64::from(was.bytes);
        let Some(came) = was.came else {
            let slot = shared
                .lets_go(*port, class)
                .map_or(NOWHERE, |(slot, _)| slot);
            return shared.count(now, slot, -bytes);
        };
        if was.waited {
            let slot = shared.counts_for(arrivals.from(came.place()).0, class);
            if shared.is_noted(slot) {
                shared.note((arrivals.time(came), came.rank().into()), slot, bytes);
                shared.note(now, slot, -bytes);
            }
        }
    }
}

impl<'g, G: Copy> FlowControl for Changes<'_, 'g, G> {
    const IS_EMPTY: bool = false;
    const HAS_CREDITS: bool = false;

    type OneClass<'a>
        = ClassChanges<'a, 'g, G>
    where
        Self: 'a;

    #[inline(always)]
    fn one_class<'a>(&'a mut self, class: usize, _: &'a Serialization) -> ClassChanges<'a, 'g, G> {
        let Changes {
            shared,
            port,
            arrivals,
        } = self;
        ClassChanges {
            class: class as u8,
            base: arrivals.base().as_ps(),
            changes: Changes {
                shared,
                port: *port,
                arrivals,
            },
        }
    }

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
    fn sends(
        &mut self,
        (now, _): (u64, u64),
        (class, _): (usize, u32),
        was: Was,
        _: &Serialization,
    ) -> u64 {
        self.leaves(now, class as u8, was);
        0
    }

    #[inline(always)]
    fn queues(&mut self, (class, bytes): (usize, u32), came: Key) {
        let (from, class) = (self.arrivals.from(came.place()).0, class as u8);
        let slot = self.shared.holds((from, class), (self.port, class), bytes);
        let when = (self.arrivals.time(came), came.rank().into());
        self.shared.count(when, slot, bytes.into());
    }
}

/// the same for a loop that sends one class
pub(super) struct ClassChanges<'a, 'g, G> {
    changes: Changes<'a, 'g, G>,
    class: u8,
    base: u64,
}

impl<G: Copy> ClassFlowControl for ClassChanges<'_, '_, G> {
    #[inline(always)]
    fn begins(
        &mut self,
        bytes: u32,
        came: Option<Key>,
        (_, ready): (u64, u64),
        until: u64,
    ) -> Option<(u64, u64)> {
        if ready > until {
            return None;
        }
        let was = Was {
            came,
            waited: came.is_none_or(|came| self.base + came.after() < ready),
            bytes,
        };
        self.changes.leaves(ready, self.class, was);
        Some((ready, 0))
    }

    #[inline(always)]
    fn end(self) {}
}
