//! the credits at both ends of a link, as one of them has them

use super::{Cbfc, CreditCounts, CreditLimit, CreditUpdate, SET};
use crate::bits::ones;
use crate::kernel::{Duration, OutEdge, Outbox, Time};
use crate::model::Wire;
use crate::model::packet::{Control, Frame};
use crate::model::port::Port;

/// what a packet takes in the buffer behind the port that it came in at, in the class that it had
/// there. a program may send it on in another
#[derive(Clone, Copy)]
pub struct Held {
    pub from: u32,
    pub class: u8,
    pub credits: u32,
}

/// credits of a class are free
#[derive(Clone, Copy)]
pub struct Release {
    pub at: Time,
    pub class: u8,
    pub credits: u32,
}

/// the credits at both ends of a link, as one of them has them
#[derive(Clone)]
pub struct LinkCredits {
    /// some class has news for the far end: when the next CF_Update leaves. or `spaced`, and then it
    /// may still have to wait for the head of a packet
    next: Time,
    /// no CF_Update leaves before, by CF_min_timer
    spaced: Time,
    /// bit `c`: the far end has not heard of all credits of class `c` that are free
    news: u32,
    /// `CreditLimit::PerClass`: all bits. else none, and `Vc::left` of class 0 is for all
    pub pools: u8,
    /// the class after those the last CF_Update told of, which has the next turn
    turn: u8,
    /// for control ordered sets
    edge: OutEdge,
    /// of one of them to the far end, until that can use the credits
    delay: Duration,
    /// what CF_min_timer takes
    gap: Duration,
    /// by class
    pub vcs: Box<[Vc]>,
    /// of the packets that the port has begun to send since `tell`, and of the last one before:
    /// when, and when their heads had left, behind which a set may go
    pub heads: Vec<(Time, Time)>,
    pub sets: Sets,
    /// when the next CC_Update leaves
    pub cc_update: Time,
}

/// the bytes of control ordered sets that a port has sent and no packet has made up for. time is
/// divided into spans that are longer than any visit. a set of one span is taken from the first
/// packet that begins in the span after the next, or later. so the packets of a visit do not depend
/// on the sets that are sent in it. on a wire that is idle long enough they take nothing
#[derive(Clone)]
pub struct Sets {
    /// all that no packet has made up for goes in this time, in ps
    pub pause: u64,
    /// the last packet that began after such a pause. it needs to make up for none before
    since: Time,
    /// a span is 2^this ps
    bits: u32,
    /// that of the last packet, or of the last set if that is later
    span: u64,
    /// bytes of the span before, and of this
    sent: [u32; 2],
    /// of those before, which the next packet makes up for
    owed: u32,
}

impl Sets {
    /// `round_trip`: a visit is no longer than a set takes to the far end of the link, and one from
    /// there back. a set takes `one`, and the next one leaves after `gap`
    fn new(round_trip: Duration, one: Duration, gap: Duration) -> Sets {
        let bits = u64::BITS - round_trip.as_ps().leading_zeros();
        // those of 3 spans
        let most = (3 << bits) / gap.as_ps().max(one.as_ps()).max(1) + 3;
        Sets {
            pause: most * one.as_ps(),
            since: Time::ZERO,
            bits,
            span: 0,
            sent: [0; 2],
            owed: 0,
        }
    }

    #[inline(always)]
    fn reach(&mut self, span: u64) {
        if span > self.span {
            self.owed += self.sent[0];
            self.sent = match span - self.span {
                1 => [self.sent[1], 0],
                _ => {
                    self.owed += self.sent[1];
                    [0; 2]
                }
            };
            self.span = span;
        }
    }

    /// bytes that a packet makes up for if it begins at `now`, on a wire that has been free for
    /// `idle` ps
    #[inline(always)]
    pub fn owed(&mut self, now: Time, idle: u64) -> u32 {
        self.reach(now.as_ps() >> self.bits);
        match idle >= self.pause {
            true => 0,
            false => self.owed,
        }
    }

    /// it does
    #[inline(always)]
    pub fn begins(&mut self, now: Time, idle: u64) {
        self.owed = 0;
        if idle >= self.pause {
            (self.since, self.sent) = (now, [0; 2]);
        }
    }

    /// one leaves at `now`
    #[inline(always)]
    fn sends(&mut self, now: Time) {
        if now < self.since {
            return;
        }
        let span = now.as_ps() >> self.bits;
        self.reach(span);
        let place = 1 + span - self.span;
        self.sent[place as usize] += SET;
    }

    /// no packet makes up for any before, in ps
    #[inline(always)]
    pub fn from(&self) -> u64 {
        match self.owed + self.sent[0] + self.sent[1] {
            0 => u64::MAX,
            _ if self.owed > 0 => 0,
            _ => (self.span + 1) << self.bits,
        }
    }
}

/// counts wrap
#[derive(Clone, Default)]
pub struct Vc {
    /// at the far end: S_VC_CC, and S_VC_CF
    pub consumed: u32,
    pub returned: u32,
    /// the limit without what is used there. below 0 after a packet that a program made longer as
    /// it left
    pub left: i64,
    /// here: R_VC_CF
    pub freed: u32,
    /// of each packet queued here to send. none for one of a program
    pub queued: Fifo<Option<Held>>,
}

/// first in, first out. for a queue that is often empty
#[derive(Clone)]
pub struct Fifo<T> {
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
    pub fn push(&mut self, one: T) {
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
    pub fn pop(&mut self) -> Option<T> {
        let first = *self.first()?;
        self.out += 1;
        if self.out == self.all.len() {
            self.all.clear();
            self.out = 0;
        }
        Some(first)
    }

    #[inline(always)]
    pub fn iter(&self) -> std::slice::Iter<'_, T> {
        self.all[self.out..].iter()
    }
}

/// credits that packets have freed at a port, and the far end has not heard of
#[derive(Clone, Default)]
pub struct Releases {
    pub all: Vec<Release>,
    /// ports that are run by themselves come one after the other
    is_unsorted: bool,
}

impl Releases {
    #[inline(always)]
    pub fn push(&mut self, one: Release) {
        let last = self.all.last();
        self.is_unsorted |= last.is_some_and(|last| last.at > one.at);
        self.all.push(one);
    }

    #[inline(always)]
    fn sort(&mut self) {
        if std::mem::take(&mut self.is_unsorted) {
            self.all.sort_unstable_by_key(|release| release.at);
        }
    }

    /// forgets the first ones
    #[inline(always)]
    fn forget(&mut self, count: usize) {
        match count == self.all.len() {
            true => self.all.clear(),
            false => {
                self.all.copy_within(count.., 0);
                self.all.truncate(self.all.len() - count);
            }
        }
    }
}

/// the next one, if it is due by `until`
#[inline(always)]
fn next_if(releases: &mut std::slice::Iter<Release>, until: Time) -> Option<Release> {
    let next = releases.as_slice().first().copied();
    let next = next.filter(|release| release.at <= until);
    if next.is_some() {
        releases.next();
    }
    next
}

impl LinkCredits {
    /// `delays`: of a control ordered set to the far end, and that with the one of another from there.
    /// `one`: what it takes on the wire. `gap`: what CF_min_timer takes
    pub fn new(
        limit: CreditLimit,
        classes: usize,
        edge: OutEdge,
        (delay, round_trip): (Duration, Duration),
        [one, gap]: [Duration; 2],
    ) -> LinkCredits {
        let vc = Vc {
            left: limit.credits().into(),
            ..Vc::default()
        };
        LinkCredits {
            next: Time::ZERO,
            spaced: Time::ZERO,
            news: 0,
            pools: match limit {
                CreditLimit::PerClass(_) => u8::MAX,
                CreditLimit::PerPort(_) => 0,
            },
            turn: 0,
            edge,
            delay,
            gap,
            vcs: vec![vc; classes].into(),
            heads: vec![(Time::ZERO, Time::ZERO)],
            sets: Sets::new(round_trip, one, gap),
            cc_update: Time::MAX,
        }
    }

    /// the port has credits for a packet of `class` that takes so many
    #[inline(always)]
    pub fn suffice(&self, class: u8, credits: u32) -> bool {
        let left = self.vcs[usize::from(class & self.pools)].left;
        credits == 0 || i64::from(credits) <= left
    }

    /// the port sends such a packet
    #[inline(always)]
    pub fn spends(&mut self, class: u8, credits: u32) {
        let vc = &mut self.vcs[usize::from(class)];
        vc.consumed = vc.consumed.wrapping_add(credits);
        self.vcs[usize::from(class & self.pools)].left -= i64::from(credits);
    }

    /// a CF_Update has come. returns how many more credits there are for `class`, which are for the
    /// caller to add
    #[inline(always)]
    pub fn learns(&mut self, counts: CreditCounts, class: u8) -> i64 {
        let CreditCounts { classes, credits } = counts;
        let more = self.learns_of(classes[0], credits[0], class);
        match classes[0] == classes[1] {
            true => more,
            false => more + self.learns_of(classes[1], credits[1], class),
        }
    }

    #[inline(always)]
    fn learns_of(&mut self, of: u8, freed: u32, class: u8) -> i64 {
        let vc = &mut self.vcs[usize::from(of)];
        let more = freed
            .wrapping_sub(std::mem::replace(&mut vc.returned, freed))
            .into();
        if of & self.pools == class & self.pools {
            return more;
        }
        self.vcs[usize::from(of & self.pools)].left += more;
        0
    }

    /// the same, with all of them added
    #[inline(always)]
    pub fn learns_all(&mut self, counts: CreditCounts) {
        let class = counts.classes[0];
        let more = self.learns(counts, class);
        self.vcs[usize::from(class & self.pools)].left += more;
    }

    #[inline(always)]
    fn frees(&mut self, Release { class, credits, .. }: Release) {
        let vc = &mut self.vcs[usize::from(class)];
        vc.freed = vc.freed.wrapping_add(credits);
        self.news |= u32::from(credits > 0) << class;
    }

    /// sends the CF_Updates that are due up to `until`. returns when there may be another
    #[inline(always)]
    pub fn tell<G: Copy, B, R>(
        &mut self,
        until: Time,
        releases: &mut Releases,
        out: &mut Outbox<Frame<G>, B, R>,
    ) -> Time {
        releases.sort();
        let mut free = releases.all.iter();
        // the packets that have begun
        let mut begun = 1;
        let mut next = self.next;
        loop {
            // behind the head of a packet, it goes ahead of the next one
            let mut has_waited = next > self.spaced;
            while self.news == 0
                && let Some(release) = next_if(&mut free, until)
            {
                self.frees(release);
                (next, has_waited) = (release.at.max(self.spaced), false);
            }
            if self.news == 0 {
                let first = free.as_slice().first();
                next = first.map_or(Time::MAX, |release| release.at);
                break;
            }
            if !has_waited && next <= until {
                while self.heads.get(begun).is_some_and(|(at, _)| *at <= next) {
                    begun += 1;
                }
                next = next.max(self.heads[begun - 1].1);
            }
            if next > until {
                break;
            }
            while let Some(release) = next_if(&mut free, next) {
                self.frees(release);
            }
            let update = Frame::Control(Control::Credits(CreditUpdate::Freed, self.counts()));
            out.send((next, self.delay), self.edge, &update, None);
            self.sets.sends(next);
            self.spaced = next + self.gap;
            // more than two classes may have news
            next = self.spaced;
        }
        let told = releases.all.len() - free.len();
        releases.forget(told);
        self.next = next;
        if let [_, .., last] = self.heads[..] {
            self.heads.clear();
            self.heads.push(last);
        }
        next
    }

    /// what the next CF_Update says. some class has news
    #[inline(always)]
    fn counts(&mut self) -> CreditCounts {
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
    pub fn resynchronize(&mut self, now: Time, cbfc: &Cbfc) {
        let period = cbfc.cc_msg_timer.as_ps().max(1);
        let next = now + Duration::from_ps(period - now.as_ps() % period);
        self.cc_update = self.cc_update.min(next);
    }

    /// a CC_Update leaves, or a later one if the link is down
    pub fn synchronize<G: Copy>(
        &mut self,
        now: Time,
        cbfc: &Cbfc,
        port: &mut Port<G>,
        out: &mut impl Wire<Shim = G>,
    ) {
        self.cc_update = Time::MAX;
        if !port.is_up(now) {
            return self.resynchronize(now, cbfc);
        }
        let classes = ones(cbfc.classes.bits().into()).map(|class| class as u8);
        for two in classes.collect::<Vec<_>>().chunks(2) {
            let two = [two[0], two[two.len() - 1]];
            let counts = CreditCounts::new(two, |class| self.vcs[usize::from(class)].consumed);
            let update = Control::Credits(CreditUpdate::Consumed, counts);
            port.control(now, update, None, out);
        }
    }
}
