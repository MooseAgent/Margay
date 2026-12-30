//! credit-based flow control (CBFC) of UE 1.1, section 5.2. a port sends a packet of a lossless
//! class once it has credits for it, so the far end has room for every packet that comes. the
//! far end frees them as the packet leaves its buffer, and returns them by CF_Update, a control
//! ordered set that may go in the middle of a packet.
//! simplified: credits are there from the start, without link negotiation. a CF_Update is never
//! lost, so there is no CF_max_timer, and a CC_Update is sent only after a corrupted packet.
//! a packet that a program holds back takes no room

use super::Wire;
use super::packet::{Control, Descriptor, Frame};
use super::port::{Admission, Port};
use crate::kernel::{Duration, OutEdge, Slot, Time};
use std::collections::VecDeque;

/// the same at every port of a network
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Cbfc {
    /// bit `c`: class `c` is lossless, and a virtual channel (VC) of its own. its queues are
    /// FIFO, and have no part in trimming
    pub classes: u32,
    /// CreditSize, in bytes: the cell of the buffers
    pub credit_size: u32,
    /// PktOvhd, in bytes: what a packet takes in a buffer besides its own
    pub overhead: i32,
    pub limit: CreditLimit,
    /// CF_min_timer: from one CF_Update to the next, in bytes on the wire
    pub cf_min_timer: u32,
    /// CC_msg_timer: how often a port tells what it has consumed, which brings back the credits
    /// of corrupted packets
    pub cc_msg_timer: Duration,
}

/// credits a port has at the far end of its link
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum CreditLimit {
    /// VC_CreditLimit: for each lossless class
    PerClass(u32),
    /// TotalCredits: for all of them together, so that one can block the others
    Port(u32),
}

impl CreditLimit {
    /// the most that one class can use
    fn credits(self) -> u32 {
        match self {
            CreditLimit::PerClass(credits) | CreditLimit::Port(credits) => credits,
        }
    }
}

impl Cbfc {
    /// credits that a packet of `bytes` takes
    pub fn credits(&self, bytes: u32) -> u32 {
        (bytes.saturating_add_signed(self.overhead)).div_ceil(self.credit_size)
    }

    pub(super) fn is_lossless(&self, class: u8) -> bool {
        self.classes >> class & 1 != 0
    }

    /// bytes of buffer that the credits of one port stand for
    pub(super) fn reserved(&self) -> u64 {
        let credits = match self.limit {
            CreditLimit::PerClass(credits) => {
                u64::from(credits) * u64::from(self.classes.count_ones())
            }
            CreditLimit::Port(credits) => credits.into(),
        };
        credits * u64::from(self.credit_size)
    }
}

/// what an update counts, from the start of the run
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum CreditUpdate {
    /// CF_Update, from the receiver of a link
    Freed,
    /// CC_Update, from its sender
    Consumed,
}

/// credits of the two classes that one CF_Update has room for. the same one twice where there
/// is one
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct CreditCounts {
    pub classes: [u8; 2],
    pub credits: [u32; 2],
}

impl CreditCounts {
    fn new(classes: [u8; 2], credits: impl FnMut(u8) -> u32) -> CreditCounts {
        CreditCounts {
            classes,
            credits: classes.map(credits),
        }
    }

    fn by_class(self) -> impl Iterator<Item = (u8, u32)> {
        self.classes.into_iter().zip(self.credits)
    }
}

/// bytes of a control ordered set
pub(super) const SET: u32 = 8;
/// no control ordered set within these first bytes of a packet (5.2.11.2)
const AHEAD: u32 = 256;

/// port, class and credits of a packet as it came in. a program may send it on in another
/// class. no credits: it came in without, or from a program
pub(super) type Held = (u32, u8, u32);

/// the credits at the ports of one node
#[derive(Clone)]
pub(super) struct Credits {
    cbfc: Cbfc,
    links: Box<[LinkCredits]>,
    /// the packet being handled, while nothing has queued it
    arriving: Option<Held>,
}

#[derive(Clone)]
struct LinkCredits {
    /// of a control ordered set to the far end
    delay: Duration,
    /// by class
    vcs: Box<[Vc]>,
    /// bytes of control ordered sets that the next packet waits for
    owed: u32,
    /// packets of the port that its link has corrupted
    corrupted: u64,
    /// when the last CF_Update left
    last: Option<Time>,
    /// the class after those it told of, which has the next turn
    turn: u8,
    /// the next CF_Update goes behind the packet on the wire, and the packet after that waits
    placed: bool,
    /// a timer is pending, for each `CreditUpdate`
    pending: [bool; 2],
}

/// counts wrap
#[derive(Clone, Default)]
struct Vc {
    /// at the far end: S_VC_CC, and S_VC_CF
    consumed: u32,
    returned: u32,
    /// here: R_VC_CC, R_VC_CF, and R_VC_CF as last sent
    received: u32,
    freed: u32,
    reported: u32,
    /// of each packet queued here to send: what is free once it leaves
    queued: VecDeque<Held>,
}

impl Credits {
    /// `delays`: by port, that of a control ordered set to the far end
    pub(super) fn new(cbfc: Cbfc, delays: Vec<Duration>, ports: &[Port]) -> Credits {
        let classes = ports.iter().map(Port::classes).max().unwrap_or(0);
        let beyond = cbfc.classes.checked_shr(classes as u32).unwrap_or(0);
        assert!(beyond == 0, "a lossless class that no port has a queue for");
        let link = |delay| LinkCredits {
            delay,
            vcs: vec![Vc::default(); classes].into(),
            owed: 0,
            corrupted: 0,
            last: None,
            turn: 0,
            placed: false,
            pending: [false; 2],
        };
        Credits {
            cbfc,
            links: delays.into_iter().map(link).collect(),
            arriving: None,
        }
    }

    /// what port `at` has used of `class`. none if that has no credits
    pub(super) fn used(&self, at: u32, class: u8) -> Option<u32> {
        let vc = self.links.get(at as usize)?.vcs.get(usize::from(class))?;
        let used = vc.consumed.wrapping_sub(vc.returned);
        self.cbfc.is_lossless(class).then_some(used)
    }

    fn lossless(&self) -> impl Iterator<Item = u8> + use<> {
        let classes = self.cbfc.classes;
        (0..32u8).filter(move |class| classes >> class & 1 != 0)
    }

    /// port `at` has the credits for a packet of `bytes`
    fn allows(&self, at: u32, class: u8, bytes: u32) -> bool {
        let vcs = &self.links[at as usize].vcs;
        let used = |vc: &Vc| vc.consumed.wrapping_sub(vc.returned);
        let (used, limit) = match self.cbfc.limit {
            CreditLimit::PerClass(limit) => (used(&vcs[usize::from(class)]), limit),
            CreditLimit::Port(limit) => (vcs.iter().map(used).sum(), limit),
        };
        used + self.cbfc.credits(bytes) <= limit
    }

    /// holds each class whose next packet has no credits, and lets the others go
    fn review(&self, at: u32, port: &mut Port) {
        for class in self.lossless() {
            let next = port.next_bytes(class);
            port.hold(
                class,
                next.is_some_and(|bytes| !self.allows(at, class, bytes)),
            );
        }
    }

    /// `Port::admit` at port `to`
    pub(super) fn admit(
        &mut self,
        now: Time,
        to: u32,
        port: &mut Port,
        (packet, headers): (&Descriptor, Slot),
        limit: impl Fn(u8, u64) -> u64,
        out: &mut impl Wire,
    ) -> Admission {
        let (class, bytes) = (packet.class(), packet.bytes());
        let lossless = self.cbfc.is_lossless(class);
        assert!(
            !lossless || self.cbfc.credits(bytes) <= self.cbfc.limit.credits(),
            "a packet that takes more credits than a port has"
        );
        if lossless && port.next_bytes(class).is_none() {
            port.hold(class, !self.allows(to, class, bytes));
        }
        let before = port.counters().packets;
        let admission = port.admit(now, class, (packet, headers), limit, out);
        if port.counters().packets > before {
            self.sent(now, to, port, out);
        } else if lossless && admission == Admission::Accepted {
            let held = self.arriving.take().unwrap_or_default();
            let vc = &mut self.links[to as usize].vcs[usize::from(class)];
            vc.queued.push_back(held);
        }
        admission
    }

    /// port `at` has begun to send a packet
    fn sent(&mut self, now: Time, at: u32, port: &mut Port, out: &mut impl Wire) {
        let link = &mut self.links[at as usize];
        port.delay_next(-(std::mem::take(&mut link.owed) as i32));
        let corrupted = std::mem::replace(&mut link.corrupted, port.corrupted_for_good());
        let (class, bytes) = port.last_sent();
        if self.cbfc.is_lossless(class) {
            let vc = &mut link.vcs[usize::from(class)];
            vc.consumed = vc.consumed.wrapping_add(self.cbfc.credits(bytes));
            if link.corrupted > corrupted {
                self.resynchronize(now, at, out);
            }
        }
        self.review(at, port);
    }

    /// asks for the time of the next CC_Update of port `at`
    fn resynchronize(&mut self, now: Time, at: u32, out: &mut impl Wire) {
        let pending = &mut self.links[at as usize].pending[CreditUpdate::Consumed as usize];
        if !std::mem::replace(pending, true) {
            let period = self.cbfc.cc_msg_timer.as_ps().max(1);
            let next = Duration::from_ps(period - now.as_ps() % period);
            out.credit_update(next, at, CreditUpdate::Consumed);
        }
    }

    /// port `at` has sent the oldest packet it had queued of a class. what that held, for
    /// `free`
    pub(super) fn dequeued(
        &mut self,
        now: Time,
        at: u32,
        port: &mut Port,
        out: &mut impl Wire,
    ) -> Option<Held> {
        let (class, _) = port.last_sent();
        let vc = self.links[at as usize].vcs.get_mut(usize::from(class))?;
        let held = vc.queued.pop_front();
        self.sent(now, at, port, out);
        held.filter(|(.., credits)| *credits > 0)
    }

    /// port `at` has dropped all it had queued. call until it gives nothing
    pub(super) fn emptied(&mut self, at: u32) -> Option<Held> {
        let queued = self.links[at as usize].vcs.iter_mut();
        let mut queued = queued.flat_map(|vc| std::iter::from_fn(|| vc.queued.pop_front()));
        queued.find(|(.., credits)| *credits > 0)
    }

    /// a packet has come in at port `from`
    pub(super) fn arrives(&mut self, from: u32, class: u8, bytes: u32) {
        if self.cbfc.is_lossless(class) {
            let credits = self.cbfc.credits(bytes);
            let vc = &mut self.links[from as usize].vcs[usize::from(class)];
            vc.received = vc.received.wrapping_add(credits);
            self.arriving = Some((from, class, credits));
        }
    }

    /// what came in and was not queued, for `free`
    pub(super) fn passed(&mut self) -> Option<Held> {
        self.arriving.take()
    }

    /// `credits` of what came in at port `from` are free. `port` is that port
    pub(super) fn free(
        &mut self,
        now: Time,
        (from, class, credits): Held,
        port: &mut Port,
        out: &mut impl Wire,
    ) {
        let vc = &mut self.links[from as usize].vcs[usize::from(class)];
        vc.freed = vc.freed.wrapping_add(credits);
        self.report(now, from, port, out);
    }

    /// sends a CF_Update from port `at`, or asks for the time at which it may leave
    fn report(&mut self, now: Time, at: u32, port: &mut Port, out: &mut impl Wire) {
        let edge = OutEdge(self.links.len() as u32 + at);
        let link = &mut self.links[at as usize];
        if link.pending[CreditUpdate::Freed as usize] {
            return;
        }
        let news = |class: &u8| {
            let vc = &link.vcs[usize::from(*class)];
            vc.freed != vc.reported
        };
        let turns = (link.turn..link.vcs.len() as u8).chain(0..link.turn);
        let mut classes = turns.filter(news);
        let Some(one) = classes.next() else {
            return;
        };
        let other = classes.next().unwrap_or(one);
        let gap = port.speed().time(self.cbfc.cf_min_timer.into());
        let spaced = link.last.map_or(now, |last| last + gap);
        if !std::mem::take(&mut link.placed) {
            let leaves = spaced.max(port.past_head(now, AHEAD));
            link.placed = leaves > now && leaves == port.past_head(now, u32::MAX);
            if (leaves == now || link.placed) && port.takes(now, SET) {
                link.owed += SET;
            }
            if leaves > now {
                link.pending[CreditUpdate::Freed as usize] = true;
                return out.credit_update(leaves - now, at, CreditUpdate::Freed);
            }
        }
        let counts = CreditCounts::new([one, other], |class| {
            let vc = &mut link.vcs[usize::from(class)];
            vc.reported = vc.freed;
            vc.freed
        });
        (link.last, link.turn) = (Some(now), other + 1);
        let frame = Frame::Control(Control::Credits(CreditUpdate::Freed, counts));
        out.send((now, link.delay), edge, &frame, None);
        // more than two classes had news
        self.report(now, at, port, out);
    }

    /// on `Timer::Credits`
    pub(super) fn due(
        &mut self,
        now: Time,
        at: u32,
        update: CreditUpdate,
        port: &mut Port,
        out: &mut impl Wire,
    ) {
        self.links[at as usize].pending[update as usize] = false;
        if update == CreditUpdate::Freed {
            return self.report(now, at, port, out);
        }
        if !port.is_up(now) {
            return self.resynchronize(now, at, out);
        }
        let link = &self.links[at as usize];
        let classes: Vec<u8> = self.lossless().collect();
        for two in classes.chunks(2) {
            let two = [two[0], two[two.len() - 1]];
            let counts = CreditCounts::new(two, |class| link.vcs[usize::from(class)].consumed);
            let update = Control::Credits(CreditUpdate::Consumed, counts);
            port.control(now, update, None, out);
        }
    }

    /// a CF_Update has come to port `at`. `Port::resume` follows
    pub(super) fn returned(&mut self, at: u32, port: &mut Port, counts: CreditCounts) {
        for (class, freed) in counts.by_class() {
            self.links[at as usize].vcs[usize::from(class)].returned = freed;
        }
        self.review(at, port);
    }

    /// a CC_Update has come in at port `from`: the credits of what was corrupted on the way are
    /// free
    pub(super) fn synchronized(
        &mut self,
        now: Time,
        from: u32,
        port: &mut Port,
        counts: CreditCounts,
        out: &mut impl Wire,
    ) {
        for (class, consumed) in counts.by_class() {
            let vc = &mut self.links[from as usize].vcs[usize::from(class)];
            let lost = consumed.wrapping_sub(vc.received);
            vc.received = consumed;
            vc.freed = vc.freed.wrapping_add(lost);
        }
        self.report(now, from, port, out);
    }
}
