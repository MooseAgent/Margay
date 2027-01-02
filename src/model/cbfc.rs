//! credit-based flow control (CBFC) of UE 1.1, section 5.2. a port sends a packet of a lossless
//! class once it has credits for it, so the far end has room for every packet that comes. the
//! far end frees them as the packet leaves its buffer, and returns them by CF_Update, a control
//! ordered set that may go in the middle of a packet.
//! simplified: credits are there from the start, without link negotiation. an update says what is
//! new and not what there was since the start, since none is lost: so there is no CF_max_timer
//! either. a CC_Update is sent only after the link has lost a packet, and not about one that a cut
//! hits after that. it is about 2 classes instead of 16. a CF_Update does not wait for the first
//! 256 bytes of a packet on the wire (5.2.11.2), 2.6 ns at 800 Gb/s. its 8 bytes are taken from a
//! packet that begins a little later (`Sets`), which at 800 Gb/s is off by 0.1 ns. a packet that a
//! program holds back takes no room

use super::checks::{check_range, check_span, check_wait};
use super::classes::Classes;
use super::packet::Frame;
use super::port::Port;
use super::port_set::PortSet;
use crate::kernel::{Duration, InEdge, Notes, Origin, Outbox, Time};
use link::{Costs, Credits, Held, Releases};
pub(super) use link::{LinkCredits, LinkTimes, SET};
pub(super) use port::PortCredits;

mod link;
mod port;

/// the same at every port of a network
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Cbfc {
    /// that are lossless, each a virtual channel (VC) of its own. their queues are FIFO, and have
    /// no part in trimming
    pub classes: Classes,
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
    /// what each end takes for its part: the receiver from when a packet begins to leave the buffer
    /// until a CF_Update can say so, and the sender from when that comes in until it can use the
    /// credits. a run takes longer the less it is, since the passes are shorter
    pub latency: Duration,
}

/// credits a port has at the far end of its link
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum CreditLimit {
    /// VC_CreditLimit: for each lossless class
    PerClass(u32),
    /// TotalCredits: for all of them together, so that one can block the others
    PerPort(u32),
}

impl CreditLimit {
    /// the most that one class can use
    fn credits(self) -> u32 {
        match self {
            CreditLimit::PerClass(credits) | CreditLimit::PerPort(credits) => credits,
        }
    }
}

impl Cbfc {
    #[track_caller]
    pub(super) fn check(&self) {
        let packet = i32::from(u16::MAX);
        check_range("cbfc.credit_size", self.credit_size, 1..=u16::MAX.into());
        check_range("cbfc.overhead", self.overhead, -packet..=packet);
        check_range("cbfc.limit", self.limit.credits(), 1..=1 << 26);
        check_range("cbfc.cf_min_timer", self.cf_min_timer, ..=1 << 24);
        check_wait("cbfc.cc_msg_timer", self.cc_msg_timer);
        check_span("cbfc.latency", self.latency);
    }

    /// how long it is until the next CC_Update may leave, at a multiple of CC_msg_timer
    fn until_cc_update(&self, now: Time) -> Duration {
        let period = self.cc_msg_timer.as_ps().max(1);
        Duration::from_ps(period - now.as_ps() % period)
    }

    /// credits that a packet of `bytes` takes
    pub fn credits(&self, bytes: u32) -> u32 {
        (bytes.saturating_add_signed(self.overhead)).div_ceil(self.credit_size)
    }

    /// the same. with more than `limit` it could never leave
    fn credits_within_limit(&self, bytes: u32) -> u32 {
        let (credits, limit) = (self.credits(bytes), self.limit.credits());
        assert!(
            credits <= limit,
            "a packet of {bytes} bytes takes {credits} credits, and cbfc.limit is {limit}"
        );
        credits
    }

    /// bytes of buffer that the credits of one port stand for
    pub(super) fn reserved(&self) -> u64 {
        let credits = match self.limit {
            CreditLimit::PerClass(credits) => {
                u64::from(credits) * self.classes.iter().count() as u64
            }
            CreditLimit::PerPort(credits) => credits.into(),
        };
        credits * u64::from(self.credit_size)
    }
}

/// what an update is about
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum CreditUpdate {
    /// CF_Update: the receiver of a link has freed credits
    Freed,
    /// CC_Update: the link has lost packets with credits
    Lost,
}

/// credits of two classes, for which one update has room. 0 of one that it says nothing of
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct CreditCounts {
    pub classes: [u8; 2],
    pub credits: [u32; 2],
}

impl CreditCounts {
    fn by_class(self) -> impl Iterator<Item = (u8, u32)> {
        let all = self.classes.into_iter().zip(self.credits);
        all.filter(|(_, credits)| *credits > 0)
    }

    /// what it says of `class`, if it is about that
    #[inline(always)]
    fn of(&mut self, class: u8) -> Option<&mut u32> {
        let [first, second] = &mut self.credits;
        match self.classes {
            [own, _] if own == class => Some(first),
            [_, own] if own == class => Some(second),
            _ => None,
        }
    }

    /// false: it is about two others
    #[inline(always)]
    fn add(&mut self, class: u8, credits: u32) -> bool {
        if let Some(own) = self.of(class) {
            *own += credits;
            return true;
        }
        let has_room = self.credits[1] == 0;
        if has_room {
            (self.classes[1], self.credits[1]) = (class, credits);
        }
        has_room
    }

    /// that were added
    fn take_back(&mut self, class: u8, credits: u32) {
        if let Some(own) = self.of(class) {
            *own -= credits;
        }
        if self.credits[0] == 0 {
            (self.classes[0], self.credits) = (self.classes[1], [self.credits[1], 0]);
        }
    }
}

/// of a switch: what packets hold of the room behind the ports that they came in at. nothing that a
/// port does in a visit depends on the CF_Updates that it sends there, so they are sent as the
/// visit ends (`tell`)
#[derive(Clone)]
pub(super) struct SwitchCredits {
    costs: Costs,
    /// by port: of what came in there and has left in this visit
    releases: Box<[Releases]>,
    /// the ports that `tell` has to look at
    waiting: PortSet,
    /// the ports that CF_Updates come for, in the order of the edges that bring them
    told: Box<[u32]>,
    /// the packet being handled, while nothing has queued it
    arriving: Option<Held>,
    /// when the visit has begun
    since: Time,
}

impl SwitchCredits {
    /// `times`: of the link of each port. the edges for CF_Updates come after those for packets
    pub(super) fn new(cbfc: Cbfc, times: &[LinkTimes]) -> SwitchCredits {
        let told = (0..).zip(times).filter(|(_, times)| times.back.is_none());
        SwitchCredits {
            costs: Costs::new(cbfc),
            releases: times.iter().map(|_| Releases::default()).collect(),
            waiting: PortSet::new(times.len()),
            told: told.map(|(port, _)| port).collect(),
            arriving: None,
            since: Time::ZERO,
        }
    }

    /// a visit does
    #[inline(always)]
    pub(super) fn begin(&mut self, since: Time) {
        self.since = since;
    }

    /// a bit for each class that has credits
    pub(super) fn classes(&self) -> u32 {
        self.costs.classes()
    }

    /// the port that a CF_Update is for, by the edge that brings it
    #[inline(always)]
    pub(super) fn told(&self, edge: InEdge) -> u32 {
        self.told[edge.0 as usize - self.releases.len()]
    }

    /// a CF_Update has come, in a visit that runs each port by itself: the port finds this in its
    /// group (`PortCredits`)
    #[inline(always)]
    pub(super) fn keep(&self, origin: Origin, counts: CreditCounts, notes: &mut Notes) {
        let port = self.told(origin.edge());
        let [first, second] = counts.credits;
        notes.add(port, origin, Credits::new(counts.classes[0], first).bits());
        if second > 0 {
            notes.add(port, origin, Credits::new(counts.classes[1], second).bits());
        }
    }

    /// the visit up to `until` ends: the CF_Updates of all ports are sent that are due in it.
    /// returns when the next one is
    #[inline(never)]
    pub(super) fn tell<G: Copy, B, R>(
        &mut self,
        until: Time,
        ports: &mut [Port<G>],
        out: &mut Outbox<Frame<G>, B, R>,
    ) -> Time {
        let SwitchCredits {
            releases,
            waiting,
            since,
            ..
        } = self;
        waiting.first_due(|at| match ports[at as usize].credits_mut() {
            Some(link) => link.tell((*since, until), &mut releases[at as usize], out),
            None => Time::MAX,
        })
    }

    /// a packet has come in at port `from`
    #[inline(always)]
    pub(super) fn arrives(&mut self, from: u32, class: u8, bytes: u32) {
        self.arriving = Held::new(from, class, self.costs.of(class, bytes));
    }

    /// that packet is queued at `port`. if the class has no credits, `passes` frees those that it
    /// came with
    #[inline(always)]
    pub(super) fn queues<G: Copy>(&mut self, port: &mut Port<G>, class: u8) {
        if self.classes() >> class & 1 != 0
            && let Some(link) = port.credits_mut()
        {
            link.queues(class, self.arriving.take());
        }
    }

    /// it is not, and leaves at once if it is still here
    #[inline(always)]
    pub(super) fn passes(&mut self, now: Time) {
        if let Some(held) = self.arriving.take() {
            self.leaves(now, held);
        }
    }

    /// the first packet of a class has left the queues of `port`
    #[inline(always)]
    pub(super) fn unqueues<G: Copy>(&mut self, now: Time, port: &mut Port<G>, class: u8) {
        if let Some(held) = port.credits_mut().and_then(|link| link.unqueues(class)) {
            self.leaves(now, held);
        }
    }

    /// `port` drops all that it has queued
    pub(super) fn empties<G: Copy>(&mut self, now: Time, port: &mut Port<G>) {
        let link = port.credits_mut();
        for held in link.map_or(Vec::new(), LinkCredits::empties) {
            self.leaves(now, held);
        }
    }

    /// what a packet held is free
    #[inline(always)]
    fn leaves(&mut self, at: Time, held: Held) {
        let from = held.from();
        let releases = &mut self.releases[from as usize];
        if releases.is_empty() {
            self.waiting.insert(from);
        }
        releases.push(at.since(self.since).as_ps(), held);
    }

    /// a CC_Update has come in at port `from`: what the link has lost takes no room
    pub(super) fn synchronized(&mut self, at: Time, from: u32, lost: CreditCounts) {
        for (class, credits) in lost.by_class() {
            if let Some(held) = Held::new(from, class, credits) {
                self.leaves(at, held);
            }
        }
    }
}
