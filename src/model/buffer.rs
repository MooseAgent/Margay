//! the packet buffer of a switch, shared by the queues of its ports, and priority flow
//! control from what each port has put into it. a packet counts for the port and the class that
//! it came in with, also where a program sends it on in another class. for the classes of
//! `Cbfc` each port has room of its own.
//! simplified: a packet counts from its last bit in until its transmission begins

use super::NO_PORT;
use super::cbfc::Cbfc;
use super::checks::check_range;
use super::classes::Classes;
use super::packet::Frame;
use super::port::Port;
use crate::kernel::{Group, Time};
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
    /// of a visit that serves ports one after the other: when what the buffer holds changed,
    /// the place of that among all of its time, and the change
    changes: Vec<(Time, u64, i64)>,
    /// the sum of the most that each port has held in it, above what was there before
    above: u64,
    /// per port and lossless class
    ingress: Vec<Ingress>,
    /// per port and lossless class, the packets queued: place in `ingress`, bytes
    queued: Vec<VecDeque<(u32, u32)>>,
}

/// the place in `Shared::changes` of what a port sends as its wire is free: after all that comes
/// at that time
pub(super) const SENT: u64 = u64::MAX;

/// no place in `Shared::ingress`, for a packet that came in at no port or without PFC
const NOWHERE: u32 = u32::MAX;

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
            changes: Vec::new(),
            above: 0,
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

    /// `changed`, in such a visit
    #[inline(always)]
    pub(super) fn count(&mut self, (now, place): (Time, u64), before: u64, after: u64) {
        self.used = self.used + after - before;
        if self.buffer.watermark && after != before {
            self.changes
                .push((now, place, after as i64 - before as i64));
        }
    }

    /// `count`, `stored` and `released` for all that port `number` has done in such a visit. all of
    /// `arrivals` came, and what it held went from `before` to `after`, without classes that have
    /// credits. not for a buffer with a watermark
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
                self.released(number, class);
            }
            let stay = after - (there - left);
            for key in &came[came.len() - stay..] {
                let from = arrivals.from(key.place()).0;
                let (frame, _) = arrivals.message(key.place());
                self.stored((from, class), (number, class), frame.bytes());
            }
        }
    }

    /// `changed`, over the turn of one port: at most so many bytes above what it held before
    #[inline(always)]
    pub(super) fn rose(&mut self, bytes: u64) {
        self.above += bytes;
    }

    /// ends such a visit
    pub(super) fn settle(&mut self) {
        let more: i64 = self.changes.iter().map(|(.., change)| change).sum();
        let mut held = self.used as i64 - more;
        // the order of all changes matters only if they can add up to a new peak
        if held as u64 + std::mem::take(&mut self.above) > self.peak {
            self.changes
                .sort_unstable_by_key(|(now, place, _)| (*now, *place));
            for (.., change) in &self.changes {
                held += change;
                self.peak = self.peak.max(held as u64);
            }
        }
        self.changes.clear();
    }

    /// a packet of `bytes` that came in at one port and class was queued at another. whether
    /// that pauses the class it came in with, at the far end of the port it came in at
    pub(super) fn stored(
        &mut self,
        (from, came): (u32, u8),
        (to, class): (u32, u8),
        bytes: u32,
    ) -> bool {
        let Some(pfc) = self.lossless(class) else {
            return false;
        };
        let to_slot = self.slot(to, class);
        if from == NO_PORT || self.lossless(came).is_none() {
            self.queued[to_slot].push_back((NOWHERE, bytes));
            return false;
        }
        let from_slot = self.slot(from, came);
        self.queued[to_slot].push_back((from_slot as u32, bytes));
        let ingress = &mut self.ingress[from_slot];
        ingress.bytes += u64::from(bytes);
        let (held, paused) = (ingress.bytes, ingress.paused);
        let pause = !paused && held > self.xoff(pfc);
        self.ingress[from_slot].paused |= pause;
        self.paused += u32::from(pause);
        pause
    }

    /// the oldest packet of `class` at `port` left. the port and class it came in with, if that
    /// lifts the pause there
    pub(super) fn released(&mut self, port: u32, class: u8) -> Option<(u32, u8)> {
        let pfc = self.lossless(class)?;
        let slot = self.slot(port, class);
        let (from, bytes) = self.queued[slot].pop_front()?;
        let xoff = self.xoff(pfc);
        let ingress = self.ingress.get_mut(from as usize)?;
        ingress.bytes -= u64::from(bytes);
        let resume =
            ingress.paused && (ingress.bytes == 0 || ingress.bytes + pfc.xon_offset <= xoff);
        ingress.paused &= !resume;
        self.paused -= u32::from(resume);
        let classes = self.classes as u32;
        resume.then_some((from / classes, (from % classes) as u8))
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
        match pfc.xoff {
            Xoff::Bytes(bytes) => bytes,
            Xoff::Free(alpha) => alpha.of(self.free()),
        }
    }
}
