//! credit-based flow control (CBFC) of UE 1.1, section 5.2. a port sends a packet of a lossless
//! class once it has credits for it, so the far end has room for every packet that comes. the
//! far end frees them as the packet leaves its buffer, and returns them by CF_Update, a control
//! ordered set that may go in the middle of a packet.
//! simplified: credits are there from the start, without link negotiation. a CF_Update is never
//! lost, so there is no CF_max_timer, and a CC_Update is sent only after a corrupted packet.
//! a packet that a program holds back takes no room. the 8 bytes of a CF_Update are taken from a
//! packet that begins a little later (`Sets`), and not from the one that they go through. at
//! 800 Gb/s a packet can so be off by 0.1 ns for each

use super::Wire;
use super::checks::{check_range, check_span, check_wait};
use super::classes::Classes;
use super::packet::{Fields, Frame};
use super::port::{HeldBy, Port, PortCounters};
use super::port_set::PortSet;
use crate::bits::ones;
use crate::kernel::{Duration, OutEdge, Outbox, Time};
use link::{Held, LinkCredits, Release, Releases};

mod link;
mod port;

/// the same at every port of a network
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Cbfc {
    /// that are lossless, each a virtual channel (VC) of its own. their queues are FIFO, and have no
    /// part in trimming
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
        // both ends tell by a difference below 2^31 which count is ahead
        check_range("cbfc.limit", self.limit.credits(), 1..=1 << 30);
        check_range("cbfc.cf_min_timer", self.cf_min_timer, 0..=1 << 24);
        check_wait("cbfc.cc_msg_timer", self.cc_msg_timer);
        check_span("cbfc.latency", self.latency);
    }

    /// credits that a packet of `bytes` takes
    pub fn credits(&self, bytes: u32) -> u32 {
        (bytes.saturating_add_signed(self.overhead)).div_ceil(self.credit_size)
    }

    pub(super) fn is_lossless(&self, class: u8) -> bool {
        self.classes.has(class)
    }

    /// bytes of buffer that the credits of one port stand for
    pub(super) fn reserved(&self) -> u64 {
        let credits = match self.limit {
            CreditLimit::PerClass(credits) => {
                u64::from(credits) * u64::from(self.classes.bits().count_ones())
            }
            CreditLimit::PerPort(credits) => credits.into(),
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
/// `Bucket::kind` of a CF_Update. those of packets are their classes
pub(super) const CF_UPDATE: u32 = 62;
/// no control ordered set within these first bytes of a packet (5.2.11.2)
const AHEAD: u32 = 256;

/// where a node has its ports
pub(super) trait PortsOf<G> {
    fn port(&mut self, number: u32) -> &mut Port<G>;
}

/// the credits at the ports of one node. what they do at a time comes after all else that happens
/// at the node at that time. nothing that a port does in a visit depends on the CF_Updates that it
/// sends there, so they are sent as the visit ends (`Credits::tell`)
#[derive(Clone)]
pub(super) struct Credits {
    costs: Costs,
    links: Box<[LinkCredits]>,
    /// by port: credits of what came in there and has left, by when they are free
    releases: Box<[Releases]>,
    /// the ports that `tell` has to look at
    waiting: PortSet,
    /// when the next CC_Update leaves
    cc_update: Time,
    /// until then a link of the node may lose a packet
    lossy_until: Time,
    /// the packet being handled, while nothing has queued it
    arriving: Option<Held>,
}

/// credits by the bytes of a packet. most have as many as the one before
#[derive(Clone)]
struct Costs {
    cbfc: Cbfc,
    known: (u32, u32),
}

impl Costs {
    /// 0 in a class without credits
    #[inline(always)]
    fn of(&mut self, class: u8, bytes: u32) -> u32 {
        if !self.cbfc.is_lossless(class) {
            return 0;
        }
        if bytes != self.known.0 {
            self.known = (bytes, self.cbfc.credits(bytes));
        }
        self.known.1
    }
}

/// packets and bytes that a port has sent, and packets that got lost on its link, before it may send
/// one more
pub(super) struct Before {
    packets: u64,
    bytes: u64,
    lost: u64,
    /// how long its wire has been free, in ps
    idle: u64,
}

impl Credits {
    /// `delays`: by port, that of a control ordered set to the far end, and that with the one of
    /// another from there
    pub(super) fn new<G: Copy>(
        cbfc: Cbfc,
        delays: Vec<(Duration, Duration)>,
        ports: &[Port<G>],
    ) -> Credits {
        let classes = ports.iter().map(Port::classes).max().unwrap_or(0);
        let edges = ports.len() as u32;
        let link = |(at, (delays, port)): (u32, ((Duration, Duration), &Port<G>))| {
            let times = [SET, cbfc.cf_min_timer].map(|bytes| port.speed().time(bytes.into()));
            LinkCredits::new(cbfc.limit, classes, OutEdge(edges + at), delays, times)
        };
        Credits {
            costs: Costs {
                cbfc,
                known: (0, cbfc.credits(0)),
            },
            links: (0..).zip(delays.into_iter().zip(ports)).map(link).collect(),
            releases: ports.iter().map(|_| Releases::default()).collect(),
            waiting: PortSet::new(ports.len()),
            cc_update: Time::MAX,
            lossy_until: match ports.iter().any(Port::loses_packets) {
                true => Time::MAX,
                false => Time::ZERO,
            },
            arriving: None,
        }
    }

    /// the lossless classes, a bit each
    pub(super) fn classes(&self) -> u32 {
        self.costs.cbfc.classes.bits()
    }

    /// what port `at` has used of `class`. none if that has no credits
    pub(super) fn used(&self, at: u32, class: u8) -> Option<u32> {
        let vc = self.links.get(at as usize)?.vcs.get(usize::from(class))?;
        let used = vc.consumed.wrapping_sub(vc.returned);
        self.costs.cbfc.is_lossless(class).then_some(used)
    }

    /// the visit up to `until` ends: the CF_Updates of all ports are sent that are due in it.
    /// returns when the credits have something to do after that
    #[inline(never)]
    pub(super) fn tell<G: Copy, B, R>(
        &mut self,
        until: Time,
        out: &mut Outbox<Frame<G>, B, R>,
    ) -> Time {
        let Credits {
            links,
            releases,
            waiting,
            cc_update,
            ..
        } = self;
        let next = waiting.first_due(|at| {
            let (link, releases) = (&mut links[at as usize], &mut releases[at as usize]);
            link.tell(until, releases, out)
        });
        next.min(*cc_update)
    }

    /// when the next CC_Update leaves
    #[inline(always)]
    pub(super) fn cc_update(&self) -> Time {
        self.cc_update
    }

    /// a CC_Update may leave from `since` to `until`. it says what has left by then, so it has its place in the
    /// order of a node
    #[inline(always)]
    pub(super) fn may_synchronize(&self, since: Time, until: Time) -> bool {
        since < self.lossy_until || self.cc_update <= until
    }

    /// until `until` a link of the node loses packets
    pub(super) fn may_lose(&mut self, until: Time) {
        self.lossy_until = self.lossy_until.max(until);
    }

    /// those that are due leave
    #[cold]
    pub(super) fn synchronize<G: Copy>(
        &mut self,
        now: Time,
        ports: &mut impl PortsOf<G>,
        out: &mut impl Wire<Shim = G>,
    ) {
        self.cc_update = Time::MAX;
        for (at, link) in (0..).zip(&mut self.links) {
            if link.cc_update <= now {
                link.synchronize(now, &self.costs.cbfc, ports.port(at), out);
            }
            self.cc_update = self.cc_update.min(link.cc_update);
        }
    }

    /// what `class` has used at port `at` or has to send has changed. holds each class whose next
    /// packet has no credits, and lets the others go
    #[inline(always)]
    fn review<G: Copy>(&mut self, at: u32, class: u8, port: &mut Port<G>) {
        match self.costs.cbfc.limit {
            CreditLimit::PerClass(_) if !self.costs.cbfc.is_lossless(class) => {}
            CreditLimit::PerClass(_) => self.review_class(at, class, port),
            CreditLimit::PerPort(_) => {
                for class in ones(self.classes().into()) {
                    self.review_class(at, class as u8, port);
                }
            }
        }
        port.disarm();
    }

    #[inline(always)]
    fn review_class<G: Copy>(&mut self, at: u32, class: u8, port: &mut Port<G>) {
        if let Some(bytes) = port.next_bytes(class) {
            let credits = self.costs.of(class, bytes);
            let suffice = self.links[at as usize].suffice(class, credits);
            port.hold(HeldBy::Credits, class, !suffice);
        }
    }

    /// port `at` may begin to send a packet. `after` follows
    #[inline(always)]
    pub(super) fn before<G: Copy>(&mut self, now: Time, at: u32, port: &mut Port<G>) -> Before {
        let idle = port.idle_for(now);
        port.owes(self.links[at as usize].sets.owed(now, idle));
        let PortCounters { packets, bytes, .. } = port.counters();
        Before {
            packets,
            bytes,
            lost: port.lost_on_link(),
            idle,
        }
    }

    /// the same for `Port::admit` of `packet`
    // `after` and this are functions for themselves: nodes without credits have less code to go
    // through
    #[inline(never)]
    pub(super) fn before_packet<G: Copy>(
        &mut self,
        now: Time,
        at: u32,
        port: &mut Port<G>,
        packet: &Fields<G>,
    ) -> Before {
        let class = packet.class();
        let credits = self.costs.of(class, packet.bytes());
        if self.costs.cbfc.is_lossless(class) && port.next_bytes(class).is_none() {
            let limit = self.costs.cbfc.limit.credits();
            assert!(
                credits <= limit,
                "a packet of {} bytes takes {credits} credits, and cbfc.limit is {limit}",
                packet.bytes()
            );
            let suffice = self.links[at as usize].suffice(class, credits);
            port.hold(HeldBy::Credits, class, !suffice);
        }
        self.before(now, at, port)
    }

    #[inline(never)]
    pub(super) fn after<G: Copy>(
        &mut self,
        now: Time,
        at: u32,
        port: &mut Port<G>,
        before: Before,
    ) {
        let class = port.last_class();
        let PortCounters { packets, bytes, .. } = port.counters();
        let link = &mut self.links[at as usize];
        // the new packet, or the one before if the link is cut
        if port.lost_on_link() > before.lost && self.costs.cbfc.is_lossless(class) {
            link.resynchronize(now, &self.costs.cbfc);
            self.cc_update = self.cc_update.min(link.cc_update);
        }
        if packets == before.packets {
            return port.owes(0);
        }
        // a program may have made it longer as it left
        let bytes = (bytes - before.bytes) as u32;
        link.sets.begins(now, before.idle);
        link.spends(class, self.costs.of(class, bytes));
        link.heads.push((now, port.past_head(bytes, AHEAD)));
        self.waiting.insert(at);
        self.review(at, class, port);
    }

    /// a CF_Update has come to port `at`. whether `Port::resume` is to follow: a class was held
    /// that may go on
    #[inline(always)]
    pub(super) fn returned<G: Copy>(
        &mut self,
        at: u32,
        port: &mut Port<G>,
        counts: CreditCounts,
    ) -> bool {
        self.links[at as usize].learns_all(counts);
        let holds = port.holds(self.classes());
        if holds {
            let [one, other] = counts.classes;
            self.review(at, one, port);
            if other != one {
                self.review(at, other, port);
            }
        }
        holds
    }

    /// a packet has come in at port `from`
    #[inline(always)]
    pub(super) fn arrives(&mut self, from: u32, class: u8, bytes: u32) {
        let credits = self.costs.of(class, bytes);
        if credits > 0 {
            self.arriving = Some(Held {
                from,
                class,
                credits,
            });
        }
    }

    /// that packet is queued at port `at`
    #[inline(always)]
    pub(super) fn queues(&mut self, at: u32, class: u8) {
        if self.costs.cbfc.is_lossless(class) {
            let held = self.arriving.take();
            (self.links[at as usize].vcs[usize::from(class)].queued).push(held);
        }
    }

    /// a host takes in a packet that has come at port `from`
    #[inline(never)]
    pub(super) fn takes(&mut self, now: Time, from: u32, (class, bytes): (u8, u32)) {
        self.arrives(from, class, bytes);
        self.passes(now);
    }

    /// it is not, and leaves at once if it is still here
    #[inline(always)]
    pub(super) fn passes(&mut self, now: Time) {
        if let Some(held) = self.arriving.take() {
            self.leaves(now, held);
        }
    }

    /// the first packet of a class has left the queues of port `at`
    #[inline(always)]
    pub(super) fn unqueues(&mut self, now: Time, at: u32, class: u8) {
        let vc = &mut self.links[at as usize].vcs[usize::from(class)];
        if let Some(held) = vc.queued.pop().flatten() {
            self.leaves(now, held);
        }
    }

    /// port `at` drops all that it has queued
    pub(super) fn empties(&mut self, now: Time, at: u32) {
        for class in 0..self.links[at as usize].vcs.len() {
            let queued = std::mem::take(&mut self.links[at as usize].vcs[class].queued);
            for held in queued.iter().flatten() {
                self.leaves(now, *held);
            }
        }
    }

    #[inline(always)]
    fn leaves(&mut self, now: Time, held: Held) {
        let Held {
            from,
            class,
            credits,
        } = held;
        let at = now + self.costs.cbfc.latency;
        self.releases(from, Release { at, class, credits });
    }

    #[inline(always)]
    fn releases(&mut self, from: u32, release: Release) {
        self.releases[from as usize].push(release);
        self.waiting.insert(from);
    }

    /// R_VC_CC: the credits of what has come in are free, or on their way to that, or held by a
    /// packet that is queued here
    fn received(&self, from: u32, class: u8) -> u32 {
        let queued = self.links.iter().flat_map(|link| &link.vcs);
        let queued = queued.flat_map(|vc| vc.queued.iter()).flatten();
        let queued = queued.filter(|held| (held.from, held.class) == (from, class));
        let releases = self.releases[from as usize].all.iter();
        let releases = releases.filter(|release| release.class == class);
        let credits = queued.map(|held| held.credits);
        let credits = credits.chain(releases.map(|release| release.credits));
        let freed = self.links[from as usize].vcs[usize::from(class)].freed;
        credits.fold(freed, u32::wrapping_add)
    }

    /// a CC_Update has come in at port `from`: the credits of what was corrupted on the way are
    /// free
    pub(super) fn synchronized(&mut self, now: Time, from: u32, counts: CreditCounts) {
        for (class, consumed) in counts.by_class() {
            let credits = consumed.wrapping_sub(self.received(from, class));
            let at = now;
            self.releases(from, Release { at, class, credits });
        }
    }
}
