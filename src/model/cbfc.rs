//! credit-based flow control (CBFC) of UE 1.1, section 5.2. a port sends a packet of a lossless
//! class once it has credits for it, so the far end has room for every packet that comes. the
//! far end frees them as the packet leaves its buffer, and returns them by CF_Update, a control
//! ordered set that may go in the middle of a packet.
//! simplified: credits are there from the start, without link negotiation. a CF_Update is never
//! lost, so there is no CF_max_timer, and a CC_Update is sent only after a corrupted packet.
//! a packet that a program holds back takes no room

use super::Wire;
use super::packet::{Control, Fields, Frame};
use super::port::{Admission, HeldBy, Port};
use super::port_set::PortSet;
use crate::bits::ones;
use crate::kernel::{Duration, OutEdge, Slot, Time};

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
    /// what each end takes for its part: the receiver from when a packet begins to leave the buffer
    /// until a CF_Update can say so, and the sender from when that comes in until it can use the
    /// credits. a switch takes several times as long to simulate without any
    pub latency: Duration,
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

/// what a packet takes in the buffer behind the port that it came in at, in the class that it had
/// there. a program may send it on in another
#[derive(Clone, Copy)]
pub(super) struct Held {
    pub from: u32,
    pub class: u8,
    pub credits: u32,
}

/// credits of a class are free
#[derive(Clone, Copy)]
struct Release {
    at: Time,
    class: u8,
    credits: u32,
}

/// where a node has its ports
pub(super) trait PortsOf<G> {
    fn port(&mut self, number: u32) -> &mut Port<G>;
}

/// the credits at the ports of one node. what they do at a time comes after all else that happens
/// at the node at that time. so nothing is to be done for them until the wire of a port is needed
/// (`Credits::catch_up`), or the visit ends
#[derive(Clone)]
pub(super) struct Credits {
    cbfc: Cbfc,
    links: Box<[LinkCredits]>,
    /// by port: credits of what came in there and has left, by when they are free
    releases: Box<[Fifo<Release>]>,
    /// the ports whose `LinkCredits::next` is not `Time::MAX`, and maybe others
    waiting: PortSet,
    /// the first of those, or before that
    next: Time,
    /// the packet being handled, while nothing has queued it
    arriving: Option<Held>,
    /// bytes of a packet, and the credits that it takes. most have as many as the one before
    known: (u32, u32),
}

/// the credits at both ends of a link, as one of them has them
#[derive(Clone)]
struct LinkCredits {
    /// when `LinkCredits::run` is next to be called. `Time::MAX`: there is nothing to do
    next: Time,
    /// when the next CF_Update leaves, and the next CC_Update
    cf_update: Time,
    cc_update: Time,
    /// no CF_Update leaves before, by CF_min_timer
    spaced: Time,
    /// bit `c`: the far end has not heard of all credits of class `c` that are free
    news: u32,
    /// `CreditLimit::PerClass`: all bits. else none, and `Vc::left` of class 0 is for all
    pools: u8,
    /// the class after those the last CF_Update told of, which has the next turn
    turn: u8,
    /// the next CF_Update goes behind the packet on the wire, and the packet after that waits
    placed: bool,
    /// for control ordered sets
    edge: OutEdge,
    /// of one of them to the far end, until that can use the credits
    delay: Duration,
    /// what CF_min_timer takes
    gap: Duration,
    /// by class
    vcs: Box<[Vc]>,
    /// packets that the port has sent, as far as is counted, and those that its link has corrupted
    packets: u64,
    corrupted: u64,
}

/// counts wrap
#[derive(Clone, Default)]
struct Vc {
    /// at the far end: S_VC_CC, and S_VC_CF
    consumed: u32,
    returned: u32,
    /// the limit without what is used there. below 0 after a packet that a program made longer as
    /// it left
    left: i64,
    /// here: R_VC_CF
    freed: u32,
    /// of each packet queued here to send. none for one of a program
    queued: Fifo<Option<Held>>,
}

/// first in, first out. for a queue that is often empty
#[derive(Clone)]
struct Fifo<T> {
    all: Vec<T>,
    /// so many are out
    out: usize,
}

impl<T> Default for Fifo<T> {
    fn default() -> Fifo<T> {
        Fifo {
            all: Vec::new(),
            out: 0,
        }
    }
}

impl<T: Copy> Fifo<T> {
    #[inline(always)]
    fn first(&self) -> Option<&T> {
        self.all.get(self.out)
    }

    #[inline(always)]
    fn push(&mut self, one: T) {
        if self.all.len() == self.all.capacity() {
            self.make_room();
        }
        self.all.push(one);
    }

    /// takes the room of those that are out, if that is half of all. else there is to be more
    #[cold]
    fn make_room(&mut self) {
        if self.out * 2 >= self.all.len() {
            self.all.drain(..self.out);
            self.out = 0;
        }
    }

    #[inline(always)]
    fn pop(&mut self) -> Option<T> {
        let first = *self.first()?;
        self.out += 1;
        if self.out == self.all.len() {
            self.all.clear();
            self.out = 0;
        }
        Some(first)
    }

    fn iter(&self) -> impl Iterator<Item = &T> {
        self.all[self.out..].iter()
    }
}

impl Fifo<Release> {
    #[inline(always)]
    fn next(&self) -> Time {
        self.first().map_or(Time::MAX, |release| release.at)
    }

    /// ports that are run by themselves come out of order
    #[inline(always)]
    fn insert(&mut self, one: Release) {
        if self.all.last().is_some_and(|last| last.at > one.at) {
            return self.insert_before(one);
        }
        self.push(one);
    }

    #[inline(never)]
    fn insert_before(&mut self, one: Release) {
        let mut others = self.all[self.out..].iter();
        let place = others.rposition(|other| other.at <= one.at);
        let place = self.out + place.map_or(0, |last| last + 1);
        self.all.insert(place, one);
    }
}

impl LinkCredits {
    /// when the first thing is to happen here
    #[inline(always)]
    fn first(&self, releases: &Fifo<Release>) -> Time {
        releases.next().min(self.cf_update).min(self.cc_update)
    }

    /// the port has credits for a packet of `class` that takes so many
    #[inline(always)]
    fn suffice(&self, class: u8, credits: u32) -> bool {
        let left = self.vcs[usize::from(class & self.pools)].left;
        credits == 0 || i64::from(credits) <= left
    }

    /// the port sends such a packet
    #[inline(always)]
    fn spends(&mut self, class: u8, credits: u32) {
        let vc = &mut self.vcs[usize::from(class)];
        vc.consumed = vc.consumed.wrapping_add(credits);
        self.vcs[usize::from(class & self.pools)].left -= i64::from(credits);
    }

    /// a CF_Update has come
    #[inline(always)]
    fn learns(&mut self, counts: CreditCounts) {
        for (class, freed) in counts.by_class() {
            let vc = &mut self.vcs[usize::from(class)];
            let more = freed.wrapping_sub(std::mem::replace(&mut vc.returned, freed));
            self.vcs[usize::from(class & self.pools)].left += i64::from(more);
        }
    }

    /// does all that is due before `end`. the port sends no packet meanwhile. returns when it goes
    /// on
    #[inline(always)]
    fn run<G: Copy>(
        &mut self,
        end: Time,
        (cbfc, releases): (&Cbfc, &mut Fifo<Release>),
        port: &mut Port<G>,
        out: &mut impl Wire<Shim = G>,
    ) -> Time {
        loop {
            let now = self.first(releases);
            if now >= end {
                return now;
            }
            while let Some(Release { at, class, credits }) = releases.first().copied()
                && at <= now
            {
                let vc = &mut self.vcs[usize::from(class)];
                vc.freed = vc.freed.wrapping_add(credits);
                self.news |= u32::from(credits > 0) << class;
                releases.pop();
            }
            if self.cf_update <= now {
                self.cf_update = Time::MAX;
            }
            self.report(now, port, out);
            if self.cc_update <= now {
                self.cc_update = Time::MAX;
                self.synchronize(now, cbfc, port, out);
            }
        }
    }

    /// a CF_Update leaves if there is news, or the time is set at which it may
    #[inline(always)]
    fn report<G: Copy>(&mut self, now: Time, port: &mut Port<G>, out: &mut impl Wire<Shim = G>) {
        // more than two classes may have news
        while self.news != 0 && self.cf_update == Time::MAX {
            if !std::mem::take(&mut self.placed) {
                let leaves = self.spaced.max(port.past_head(now, AHEAD));
                if leaves > now {
                    self.placed = leaves == port.past_head(now, u32::MAX);
                    if self.placed {
                        port.takes(now, SET);
                    }
                    self.cf_update = leaves;
                    return;
                }
                port.takes(now, SET);
            }
            let counts = self.tell();
            self.spaced = now + self.gap;
            let frame = Frame::Control(Control::Credits(CreditUpdate::Freed, counts));
            out.send((now, self.delay), self.edge, &frame, None);
        }
    }

    /// what the next CF_Update says. some class has news
    #[inline(always)]
    fn tell(&mut self) -> CreditCounts {
        if self.news.is_power_of_two() {
            let class = self.news.trailing_zeros() as u8;
            (self.news, self.turn) = (0, class + 1);
            let freed = self.vcs[usize::from(class)].freed;
            return CreditCounts {
                classes: [class; 2],
                credits: [freed; 2],
            };
        }
        let (one, other) = (self.next_turn(), self.next_turn());
        CreditCounts::new([one, other], |class| self.vcs[usize::from(class)].freed)
    }

    /// the class whose turn it is to be told of, among those that have news
    fn next_turn(&mut self) -> u8 {
        let later = self.news & u32::MAX.checked_shl(self.turn.into()).unwrap_or(0);
        let class = if later != 0 { later } else { self.news }.trailing_zeros() as u8;
        self.news &= !(1 << class);
        self.turn = class + 1;
        class
    }

    /// sets the time of the next CC_Update
    #[cold]
    fn resynchronize(&mut self, now: Time, cbfc: &Cbfc) {
        let period = cbfc.cc_msg_timer.as_ps().max(1);
        let next = now + Duration::from_ps(period - now.as_ps() % period);
        self.cc_update = self.cc_update.min(next);
        self.next = self.next.min(next);
    }

    /// a CC_Update leaves, or a later one if the link is down
    #[cold]
    fn synchronize<G: Copy>(
        &mut self,
        now: Time,
        cbfc: &Cbfc,
        port: &mut Port<G>,
        out: &mut impl Wire<Shim = G>,
    ) {
        if !port.is_up(now) {
            return self.resynchronize(now, cbfc);
        }
        let classes = ones(cbfc.classes.into()).map(|class| class as u8);
        for two in classes.collect::<Vec<_>>().chunks(2) {
            let two = [two[0], two[two.len() - 1]];
            let counts = CreditCounts::new(two, |class| self.vcs[usize::from(class)].consumed);
            let update = Control::Credits(CreditUpdate::Consumed, counts);
            port.control(now, update, None, out);
        }
    }
}

impl Credits {
    /// `delays`: by port, that of a control ordered set to the far end
    pub(super) fn new<G: Copy>(cbfc: Cbfc, delays: Vec<Duration>, ports: &[Port<G>]) -> Credits {
        let classes = ports.iter().map(Port::classes).max().unwrap_or(0);
        let beyond = cbfc.classes.checked_shr(classes as u32).unwrap_or(0);
        assert!(beyond == 0, "a lossless class that no port has a queue for");
        let pools = match cbfc.limit {
            CreditLimit::PerClass(_) => u8::MAX,
            CreditLimit::Port(_) => 0,
        };
        let vc = Vc {
            left: cbfc.limit.credits().into(),
            ..Vc::default()
        };
        let edges = ports.len() as u32;
        let link = |(at, (delay, port)): (u32, (Duration, &Port<G>))| LinkCredits {
            next: Time::MAX,
            cf_update: Time::MAX,
            cc_update: Time::MAX,
            spaced: Time::ZERO,
            news: 0,
            pools,
            turn: 0,
            placed: false,
            edge: OutEdge(edges + at),
            delay,
            gap: port.speed().time(cbfc.cf_min_timer.into()),
            vcs: vec![vc.clone(); classes].into(),
            packets: 0,
            corrupted: 0,
        };
        Credits {
            cbfc,
            links: (0..).zip(delays.into_iter().zip(ports)).map(link).collect(),
            releases: ports.iter().map(|_| Fifo::default()).collect(),
            waiting: PortSet::new(ports.len()),
            next: Time::MAX,
            arriving: None,
            known: (0, cbfc.credits(0)),
        }
    }

    pub(super) fn latency(&self) -> Duration {
        self.cbfc.latency
    }

    /// what port `at` has used of `class`. none if that has no credits
    pub(super) fn used(&self, at: u32, class: u8) -> Option<u32> {
        let vc = self.links.get(at as usize)?.vcs.get(usize::from(class))?;
        let used = vc.consumed.wrapping_sub(vc.returned);
        self.cbfc.is_lossless(class).then_some(used)
    }

    /// credits that a packet takes. 0 in a class without
    #[inline(always)]
    fn cost(&mut self, class: u8, bytes: u32) -> u32 {
        if !self.cbfc.is_lossless(class) {
            return 0;
        }
        if bytes != self.known.0 {
            self.known = (bytes, self.cbfc.credits(bytes));
        }
        self.known.1
    }

    /// when a port has something to do next. `Time::MAX`: none has
    #[inline(always)]
    pub(super) fn next(&self) -> Time {
        self.next
    }

    /// brings port `at` up to `now`: what is due there before that is done. to be called before
    /// the port sends anything, and before it is asked whether it is idle
    #[inline(always)]
    pub(super) fn catch_up<G: Copy>(
        &mut self,
        now: Time,
        at: u32,
        port: &mut Port<G>,
        out: &mut impl Wire<Shim = G>,
    ) {
        if self.links[at as usize].next < now {
            self.run(now, at, port, out);
        }
    }

    #[inline(never)]
    fn run<G: Copy>(
        &mut self,
        end: Time,
        at: u32,
        port: &mut Port<G>,
        out: &mut impl Wire<Shim = G>,
    ) {
        let (link, releases) = (
            &mut self.links[at as usize],
            &mut self.releases[at as usize],
        );
        link.next = link.run(end, (&self.cbfc, releases), port, out);
    }

    /// the same for all ports
    #[inline(never)]
    pub(super) fn catch_up_all<G: Copy>(
        &mut self,
        now: Time,
        ports: &mut impl PortsOf<G>,
        out: &mut impl Wire<Shim = G>,
    ) {
        let Credits {
            cbfc,
            links,
            releases,
            waiting,
            ..
        } = self;
        self.next = waiting.first_due(|at| {
            let (link, releases) = (&mut links[at as usize], &mut releases[at as usize]);
            if link.next < now {
                link.next = link.run(now, (cbfc, releases), ports.port(at), out);
            }
            link.next
        });
    }

    /// what `classes`, a bit each, have used at port `at` or have to send has changed. holds
    /// those whose next packet has no credits, and lets the others go
    #[inline(always)]
    fn review<G: Copy>(&mut self, at: u32, classes: u32, port: &mut Port<G>) {
        let classes = match self.cbfc.limit {
            CreditLimit::PerClass(_) => classes & self.cbfc.classes,
            CreditLimit::Port(_) => self.cbfc.classes,
        };
        for class in ones(classes.into()).map(|class| class as u8) {
            if let Some(bytes) = port.next_bytes(class) {
                let credits = self.cost(class, bytes);
                let suffice = self.links[at as usize].suffice(class, credits);
                port.hold(HeldBy::Credits, class, !suffice);
            }
        }
        port.disarm();
    }

    /// `Port::admit` at port `to`, which has caught up
    pub(super) fn admit<G: Copy>(
        &mut self,
        now: Time,
        to: u32,
        port: &mut Port<G>,
        (packet, headers): (&mut Fields<G>, Slot),
        limit: impl Fn(u8, u64) -> u64,
        out: &mut impl Wire<Shim = G>,
    ) -> Admission {
        let class = packet.class();
        let credits = self.cost(class, packet.bytes());
        if self.cbfc.is_lossless(class) && port.next_bytes(class).is_none() {
            assert!(
                credits <= self.cbfc.limit.credits(),
                "a packet that takes more credits than a port has"
            );
            let suffice = self.links[to as usize].suffice(class, credits);
            port.hold(HeldBy::Credits, class, !suffice);
        }
        let admission = port.admit(now, class, (packet, headers), limit, out);
        self.sent(now, to, port);
        admission
    }

    /// port `at` may have begun to send a packet
    pub(super) fn sent<G: Copy>(&mut self, now: Time, at: u32, port: &mut Port<G>) {
        let packets = port.counters().packets;
        if packets == self.links[at as usize].packets {
            return;
        }
        let (class, bytes) = port.last_sent();
        let credits = self.cost(class, bytes);
        let link = &mut self.links[at as usize];
        link.packets = packets;
        link.spends(class, credits);
        let corrupted = std::mem::replace(&mut link.corrupted, port.corrupted_for_good());
        if link.corrupted > corrupted && credits > 0 {
            link.resynchronize(now, &self.cbfc);
            self.next = self.next.min(link.next);
            self.waiting.insert(at);
        }
        self.review(at, 1 << class, port);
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
        self.links[at as usize].learns(counts);
        let holds = port.holds(self.cbfc.classes);
        if holds {
            let classes = counts.classes.map(|class| 1 << class);
            self.review(at, classes[0] | classes[1], port);
        }
        holds
    }

    /// a packet has come in at port `from`
    #[inline(always)]
    pub(super) fn arrives(&mut self, from: u32, class: u8, bytes: u32) {
        let credits = self.cost(class, bytes);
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
        if self.cbfc.is_lossless(class) {
            let held = self.arriving.take();
            (self.links[at as usize].vcs[usize::from(class)].queued).push(held);
        }
    }

    /// it is not, and leaves at once if it is still here. returns the port that its credits come
    /// free at, `Cbfc::latency` later
    #[inline(always)]
    pub(super) fn passes(&mut self, now: Time) -> Option<u32> {
        let held = self.arriving.take()?;
        Some(self.leaves(now, held))
    }

    /// the same for the first packet of a class, which has left the queues of port `at`
    #[inline(always)]
    pub(super) fn unqueues(&mut self, now: Time, at: u32, class: u8) -> Option<u32> {
        let vc = &mut self.links[at as usize].vcs[usize::from(class)];
        let held = vc.queued.pop().flatten()?;
        Some(self.leaves(now, held))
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
    fn leaves(&mut self, now: Time, held: Held) -> u32 {
        let Held {
            from,
            class,
            credits,
        } = held;
        let at = now + self.cbfc.latency;
        self.releases(from, Release { at, class, credits });
        from
    }

    #[inline(always)]
    fn releases(&mut self, from: u32, release: Release) {
        self.releases[from as usize].insert(release);
        let link = &mut self.links[from as usize];
        link.next = link.next.min(release.at);
        self.next = self.next.min(release.at);
        self.waiting.insert(from);
    }

    /// R_VC_CC: the credits of what has come in are free, or on their way to that, or held by a
    /// packet that is queued here
    fn received(&self, from: u32, class: u8) -> u32 {
        let queued = self.links.iter().flat_map(|link| &link.vcs);
        let queued = queued.flat_map(|vc| vc.queued.iter()).flatten();
        let queued = queued.filter(|held| (held.from, held.class) == (from, class));
        let releases = self.releases[from as usize].iter();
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

/// the credits as a port needs them that is run by itself, with all that it sends of one class.
/// `Credits::settle` is to be called for a port before anything else is, and in the end
/// `Credits::settle_all`
pub(super) struct PortCredits<'a> {
    cbfc: &'a Cbfc,
    port: u32,
    class: u8,
    link: &'a mut LinkCredits,
    releases: &'a mut [Fifo<Release>],
    known: &'a mut (u32, u32),
}

impl Credits {
    #[inline(always)]
    pub(super) fn of_port(&mut self, port: u32, class: u8) -> PortCredits<'_> {
        PortCredits {
            cbfc: &self.cbfc,
            port,
            class,
            link: &mut self.links[port as usize],
            releases: &mut self.releases,
            known: &mut self.known,
        }
    }

    /// port `at` has sent its packets of `class` by `PortCredits`, and goes on by itself
    #[inline(always)]
    pub(super) fn end_line<G: Copy>(&mut self, at: u32, class: u8, port: &mut Port<G>) {
        self.links[at as usize].packets = port.counters().packets;
        self.review(at, 1 << class, port);
    }

    #[inline(always)]
    pub(super) fn settle(&mut self, at: u32) {
        let link = &mut self.links[at as usize];
        link.next = link.first(&self.releases[at as usize]);
    }

    /// the same for all ports of which some may have something to do
    pub(super) fn settle_all(&mut self, ports: impl Iterator<Item = u32>) {
        self.next = Time::MAX;
        for at in ports {
            self.settle(at);
            let next = self.next_of(at);
            self.waiting.set(at, next < Time::MAX);
            self.next = self.next.min(next);
        }
    }

    /// the ports that may have something to do, by number
    pub(super) fn waiting(&self) -> impl Iterator<Item = u32> {
        self.waiting.iter()
    }

    /// when port `at` has something to do next
    #[inline(always)]
    pub(super) fn next_of(&self, at: u32) -> Time {
        self.links[at as usize].next
    }
}

impl PortCredits<'_> {
    /// when `run` is next to be called
    #[inline(always)]
    pub(super) fn first(&self) -> Time {
        self.link.first(&self.releases[self.port as usize])
    }

    /// does all that is due through `until`. the port sends no packet meanwhile. returns when it
    /// goes on
    #[inline(always)]
    pub(super) fn run<G: Copy>(
        &mut self,
        until: Time,
        port: &mut Port<G>,
        out: &mut impl Wire<Shim = G>,
    ) -> Time {
        let releases = &mut self.releases[self.port as usize];
        (self.link).run(after(until), (self.cbfc, releases), port, out)
    }

    /// credits that a packet of the class takes
    #[inline(always)]
    pub(super) fn cost(&mut self, bytes: u32) -> u32 {
        if !self.cbfc.is_lossless(self.class) {
            return 0;
        }
        if bytes != self.known.0 {
            *self.known = (bytes, self.cbfc.credits(bytes));
        }
        self.known.1
    }

    #[inline(always)]
    pub(super) fn suffice(&self, credits: u32) -> bool {
        self.link.suffice(self.class, credits)
    }

    #[inline(always)]
    pub(super) fn learns(&mut self, counts: CreditCounts) {
        self.link.learns(counts);
    }

    /// the port sends a packet that takes so many credits at `now`. it was `queued`, or came in at
    /// a port. returns at which port that frees them, and when
    #[inline(always)]
    pub(super) fn sends(&mut self, now: Time, from: Option<u32>, credits: u32) -> (u32, Time) {
        self.link.spends(self.class, credits);
        let held = match from {
            Some(from) => Some(Held {
                from,
                class: self.class,
                credits,
            }),
            None => {
                let vc = &mut self.link.vcs[usize::from(self.class)];
                vc.queued.pop().flatten()
            }
        };
        let Some(Held {
            from,
            class,
            credits,
        }) = held.filter(|held| held.credits > 0)
        else {
            return (self.port, Time::MAX);
        };
        let at = now + self.cbfc.latency;
        self.releases[from as usize].insert(Release { at, class, credits });
        (from, at)
    }
}

/// the first time after `until`
#[inline(always)]
pub(super) fn after(until: Time) -> Time {
    Time::from_ps(until.as_ps().saturating_add(1))
}
