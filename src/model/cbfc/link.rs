//! the credits of a link as the port at one of its ends has them: those that it may use, and those
//! that it gives back

use super::{Cbfc, CreditCounts, CreditLimit, CreditUpdate};
use crate::bits::ones;
use crate::kernel::{Duration, OutEdge, Outbox, Time, sort};
use crate::model::packet::{Control, Frame};
use crate::model::port::Speed;
use std::num::NonZeroU64;

/// bytes of a control ordered set
pub(in crate::model) const SET: u32 = 8;

/// how long what goes over a link takes
#[derive(Clone, Copy)]
pub(in crate::model) struct LinkTimes {
    /// from when a packet leaves the buffer at this end to when the far end can use its credits
    pub there: Duration,
    /// the same for a packet at the far end, if a host is there
    pub back: Option<Duration>,
    /// CF_min_timer at the far end
    pub gap: Duration,
    /// no visit to this node is longer
    pub visit: Duration,
}

/// credits by the bytes of a packet. most have as many as the one before
#[derive(Clone)]
pub(super) struct Costs {
    classes: u32,
    pub cbfc: Cbfc,
    known: (u32, u32),
}

impl Costs {
    pub fn new(cbfc: Cbfc) -> Costs {
        Costs {
            classes: cbfc.classes.bits(),
            cbfc,
            known: (0, cbfc.credits(0)),
        }
    }

    /// a bit for each class that has credits
    #[inline(always)]
    pub fn classes(&self) -> u32 {
        self.classes
    }

    /// 0 in a class without credits
    #[inline(always)]
    pub fn of(&mut self, class: u8, bytes: u32) -> u32 {
        if self.classes >> class & 1 == 0 {
            return 0;
        }
        if bytes != self.known.0 {
            self.known = (bytes, self.cbfc.credits_within_limit(bytes));
        }
        self.known.1
    }
}

/// credits of one class, in 32 bits: 5 for the class, and the rest for how many, which
/// `Cbfc::check` keeps below 2^27
#[derive(Clone, Copy)]
pub(in crate::model) struct Credits(u32);

impl Credits {
    const CLASS: u32 = 27;

    #[inline(always)]
    pub fn new(class: u8, count: u32) -> Credits {
        Credits(u32::from(class) << Self::CLASS | count)
    }

    #[inline(always)]
    pub fn from_bits(bits: u32) -> Credits {
        Credits(bits)
    }

    #[inline(always)]
    pub fn bits(self) -> u32 {
        self.0
    }

    #[inline(always)]
    pub fn class(self) -> u8 {
        (self.0 >> Self::CLASS) as u8
    }

    #[inline(always)]
    pub fn count(self) -> u32 {
        self.0 & ((1 << Self::CLASS) - 1)
    }
}

/// what a packet takes in the buffer behind the port that it came in at, in the class that it had
/// there. a program may send it on in another. a number: the port, and then `Credits` in 32 bits
#[derive(Clone, Copy)]
pub(in crate::model) struct Held(NonZeroU64);

impl Held {
    /// none if it takes nothing
    #[inline(always)]
    pub fn new(from: u32, class: u8, count: u32) -> Option<Held> {
        let held = u64::from(from) << 32 | u64::from(Credits::new(class, count).bits());
        NonZeroU64::new(held).filter(|_| count > 0).map(Held)
    }

    #[inline(always)]
    pub fn from(self) -> u32 {
        (self.0.get() >> 32) as u32
    }

    #[inline(always)]
    fn credits(self) -> Credits {
        Credits(self.0.get() as u32)
    }
}

/// credits of a class that are free from a time on
#[derive(Clone, Copy)]
pub(super) struct Freed {
    pub at: Time,
    pub class: u8,
    pub credits: u32,
}

impl Freed {
    /// an update that says nothing else
    #[inline(always)]
    fn counts(self) -> CreditCounts {
        CreditCounts {
            classes: [self.class; 2],
            credits: [self.credits, 0],
        }
    }
}

/// when it leaves, or when what it says can be used. it says all that is free by then of 2 classes,
/// and those that have waited longest go first. the standard leaves that open
#[derive(Clone, Copy)]
struct Update {
    at: Time,
    counts: CreditCounts,
}

/// the first from `at` on that is about `class`
fn about(all: &mut [Update], at: Time, class: u8) -> Option<&mut Update> {
    let from = all.partition_point(|update| update.at < at);
    let mut all = all[from..].iter_mut();
    all.find(|update| update.counts.classes.contains(&class))
}

/// credits are free before `last` goes, which is not about their class. false: no other is, and
/// `last` has no room
#[inline(never)]
fn add_besides(others: &mut [Update], last: &mut Update, freed: Freed) -> bool {
    let own = about(others, freed.at, freed.class).unwrap_or(last);
    own.counts.add(freed.class, freed.credits)
}

/// the CF_Updates that are still to come to a port, in order
#[derive(Clone)]
struct Coming {
    all: Fifo<Update>,
    /// the next one is no earlier, by CF_min_timer
    spaced: Time,
    /// what CF_min_timer takes
    gap: Duration,
}

impl Coming {
    fn new(gap: Duration) -> Coming {
        Coming {
            all: Fifo::default(),
            spaced: Time::ZERO,
            gap,
        }
    }

    /// credits are free, no earlier than any before
    #[inline(always)]
    fn add(&mut self, freed: Freed) {
        match self.all.last_mut() {
            Some(last) if freed.at <= last.at => match last.counts.of(freed.class) {
                Some(own) => *own += freed.credits,
                None => self.add_besides(freed),
            },
            _ => self.begin(freed),
        }
    }

    #[inline(always)]
    fn add_besides(&mut self, freed: Freed) {
        let all = self.all.all_mut().split_last_mut();
        if !all.is_some_and(|(last, others)| add_besides(others, last, freed)) {
            self.begin(freed);
        }
    }

    #[inline(always)]
    fn begin(&mut self, freed: Freed) {
        let at = freed.at.max(self.spaced);
        self.spaced = at + self.gap;
        let counts = freed.counts();
        self.all.push(Update { at, counts });
    }

    #[inline(always)]
    fn first(&self) -> Time {
        self.all.first().map_or(Time::MAX, |first| first.at)
    }

    /// the first, if it is no later than `until`
    #[inline(always)]
    fn take(&mut self, until: Time) -> Option<Update> {
        match self.all.first() {
            Some(first) if first.at <= until => self.all.pop(),
            _ => None,
        }
    }

    /// the last packet does not get there, and its credits are not free.
    /// simplified: what a CC_Update behind it has freed comes no sooner for that
    fn take_back(&mut self, Freed { at, class, credits }: Freed) {
        let own = about(self.all.all_mut(), at, class).expect("they are to come back");
        own.counts.take_back(class, credits);
        if let Some(last) = self.all.last_mut()
            && last.counts.credits == [0; 2]
        {
            // one in its place could go as early, and those after it are free no sooner
            self.spaced = last.at;
            self.all.pop_last();
        }
    }
}

/// the CF_Updates that are still to leave a port
#[derive(Clone)]
struct Leaving {
    /// that leaves last
    last: Option<Update>,
    /// the next one is no earlier, by CF_min_timer
    spaced: Time,
    /// what CF_min_timer takes
    gap: Duration,
    /// those before, in order. of 2 classes there is none: an update has room for both
    others: Fifo<Update>,
}

impl Leaving {
    fn new(gap: Duration) -> Leaving {
        Leaving {
            last: None,
            spaced: Time::ZERO,
            gap,
            others: Fifo::default(),
        }
    }

    /// `Coming::add`
    #[inline(always)]
    fn add(&mut self, freed: Freed) {
        if let Some(last) = &mut self.last
            && freed.at <= last.at
        {
            if let Some(own) = last.counts.of(freed.class) {
                *own += freed.credits;
                return;
            }
            if add_besides(self.others.all_mut(), last, freed) {
                return;
            }
        }
        let at = freed.at.max(self.spaced);
        self.spaced = at + self.gap;
        let counts = freed.counts();
        if let Some(last) = self.last.replace(Update { at, counts }) {
            self.others.push(last);
        }
    }

    /// the first, if it leaves by `until`
    #[inline(always)]
    fn take(&mut self, until: Time) -> Option<Update> {
        match self.others.first() {
            Some(first) if first.at <= until => self.others.pop(),
            Some(_) => None,
            None => self.last.take_if(|last| last.at <= until),
        }
    }

    #[inline(always)]
    fn first(&self) -> Time {
        let first = self.others.first().or(self.last.as_ref());
        first.map_or(Time::MAX, |first| first.at)
    }
}

/// the bytes of control ordered sets that a port has sent and no packet has made up for. time is
/// divided into spans that are longer than any visit. a set of one span is taken from the first
/// packet that begins in the span after the next, or later. so the packets of a visit do not depend
/// on the sets that are sent in it. on a wire that is idle long enough they take nothing
#[derive(Clone)]
pub(super) struct Sets {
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
    /// no visit is longer than `visit`. a set takes `one`, and the next one leaves after `gap`
    fn new(visit: Duration, one: Duration, gap: Duration) -> Sets {
        let bits = u64::BITS - visit.as_ps().leading_zeros();
        // those of 3 spans
        let most = (3 << bits) / gap.as_ps().max(1) + 3;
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

    /// a packet begins at `now`, on a wire that has been free for `idle` ps. returns the bytes that
    /// it makes up for
    #[inline(always)]
    pub fn take(&mut self, now: Time, idle: u64) -> u32 {
        self.reach(now.as_ps() >> self.bits);
        let owed = std::mem::take(&mut self.owed);
        if idle >= self.pause {
            (self.since, self.sent) = (now, [0; 2]);
            return 0;
        }
        owed
    }

    /// one leaves at `now`
    #[inline(always)]
    fn sends(&mut self, now: Time) {
        if now >= self.since {
            self.add(now.as_ps() >> self.bits, SET);
        }
    }

    #[inline(always)]
    fn add(&mut self, span: u64, bytes: u32) {
        self.reach(span);
        let place = 1 + span - self.span;
        self.sent[place as usize] += bytes;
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

/// a virtual channel: a class with credits
#[derive(Clone, Default)]
pub(super) struct Vc {
    /// credits that the port has, without those in `LinkCredits::coming`. below 0 after a packet
    /// that a program made longer as it left
    pub left: i32,
    /// those of packets that the link has lost since the last CC_Update
    lost: u32,
    /// of each packet queued here to send. none for one of a program
    pub queued: Fifo<Option<Held>>,
}

/// first in, first out. for a queue that is often empty
#[derive(Clone)]
pub(super) struct Fifo<T> {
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

    /// all are cleared once all are out
    #[inline(always)]
    fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    /// that was pushed last, if it is not out
    #[inline(always)]
    fn last_mut(&mut self) -> Option<&mut T> {
        // all are cleared once all are out
        self.all.last_mut()
    }

    fn all_mut(&mut self) -> &mut [T] {
        &mut self.all[self.out..]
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
        self.clear_if_all_are_out();
        Some(first)
    }

    fn pop_last(&mut self) {
        self.all.pop();
        self.clear_if_all_are_out();
    }

    #[inline(always)]
    fn clear_if_all_are_out(&mut self) {
        if self.out == self.all.len() {
            self.all.clear();
            self.out = 0;
        }
    }

    #[inline(always)]
    fn iter(&self) -> std::slice::Iter<'_, T> {
        self.all[self.out..].iter()
    }
}

/// credits that packets have freed in a visit, behind the port that they came in at. each is a
/// number: when that was, in ps after the visit has begun, and then `Credits` in 32 bits. so those
/// of one time go by class, whatever came first
#[derive(Clone, Default)]
pub(super) struct Releases(Vec<u64>);

impl Releases {
    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[inline(always)]
    pub fn push(&mut self, after: u64, held: Held) {
        self.0.push(after << 32 | u64::from(held.credits().bits()));
    }

    /// in order
    #[inline(always)]
    fn all(&mut self) -> &[u64] {
        // ports that are run by themselves come one after the other
        if self.0.len() > 1 {
            sort(&mut self.0);
        }
        &self.0
    }

    #[inline(always)]
    fn freed(number: u64, since: Time) -> Freed {
        let credits = Credits(number as u32);
        Freed {
            at: since + Duration::from_ps(number >> 32),
            class: credits.class(),
            credits: credits.count(),
        }
    }
}

/// credits that are back at some time are there after all that comes in at that time
#[derive(Clone)]
pub(in crate::model) struct LinkCredits {
    pub(super) costs: Costs,
    /// `CreditLimit::PerClass`: all bits. else none, and `Vc::left` of class 0 is for all
    pub(super) pools: u8,
    /// that the last packet has taken, if the link has not lost it
    pub(super) last: u32,
    /// by class
    pub(super) vcs: Box<[Vc]>,
    /// those that come back to this port, by when it can use them. a host takes in each packet at
    /// once, so the port at the far end knows by itself what comes back, and when
    coming: Coming,
    pub(super) sets: Sets,
    leaving: Leaving,
    times: LinkTimes,
    /// for CF_Updates. none at a host, whose far end does not wait to be told
    edge: Option<OutEdge>,
    /// when the next CC_Update leaves. `Time::MAX`: the link has lost no credits since the last
    cc_update: Time,
}

impl LinkCredits {
    /// of a port with queues for so many `classes`. its CF_Updates leave by `edge`
    pub fn new(
        cbfc: Cbfc,
        (classes, speed): (usize, Speed),
        edge: Option<OutEdge>,
        times: LinkTimes,
    ) -> LinkCredits {
        let [one, gap] = [SET, cbfc.cf_min_timer].map(|bytes| speed.time(bytes.into()));
        // no set goes while another does
        let gap = gap.max(one);
        let highest = u32::BITS - cbfc.classes.bits().leading_zeros();
        let vc = Vc {
            left: cbfc.limit.credits() as i32,
            ..Vc::default()
        };
        LinkCredits {
            costs: Costs::new(cbfc),
            pools: match cbfc.limit {
                CreditLimit::PerClass(_) => u8::MAX,
                CreditLimit::PerPort(_) => 0,
            },
            last: 0,
            // and for those that other ports have queues for
            vcs: vec![vc; classes.max(highest as usize)].into(),
            coming: Coming::new(times.gap),
            sets: Sets::new(times.visit, one, gap),
            leaving: Leaving::new(gap),
            times,
            edge,
            cc_update: Time::MAX,
        }
    }

    /// a bit for each class that has credits
    #[inline(always)]
    pub fn classes(&self) -> u32 {
        self.costs.classes()
    }

    /// `Port::credits_used`
    pub fn used(&self, now: Time, class: u8) -> Option<u32> {
        let vc = self.vcs.get(usize::from(class & self.pools))?;
        let back = self.coming.all.iter().take_while(|update| update.at <= now);
        let back = back.flat_map(|update| update.counts.by_class());
        let own = back.filter(|(other, _)| (other ^ class) & self.pools == 0);
        let left = i64::from(vc.left) + own.map(|(_, credits)| i64::from(credits)).sum::<i64>();
        let used = i64::from(self.costs.cbfc.limit.credits()) - left;
        (self.classes() >> class & 1 != 0).then_some(used as u32)
    }

    /// whether the port has credits for a packet of so many bytes, with those that are back by
    /// `known`
    #[inline(always)]
    pub fn suffice(&mut self, known: Time, class: u8, bytes: u32) -> bool {
        let credits = self.costs.of(class, bytes);
        credits == 0 || self.has(class, credits) || self.learns(known, class, credits)
    }

    #[inline(always)]
    fn has(&self, class: u8, credits: u32) -> bool {
        credits as i32 <= self.vcs[usize::from(class & self.pools)].left
    }

    #[inline(never)]
    fn learns(&mut self, known: Time, class: u8, credits: u32) -> bool {
        while let Some(counts) = self.returned(known) {
            self.returns(counts);
            if self.has(class, credits) {
                return true;
            }
        }
        false
    }

    /// what the next CF_Update says, if it is back by `known`
    #[inline(always)]
    fn returned(&mut self, known: Time) -> Option<CreditCounts> {
        self.coming.take(known).map(|update| update.counts)
    }

    #[inline(always)]
    fn returns(&mut self, counts: CreditCounts) {
        for (class, credits) in counts.classes.into_iter().zip(counts.credits) {
            self.vcs[usize::from(class & self.pools)].left += credits as i32;
        }
    }

    /// a loop that has `Vc::left` of `class` by itself needs more than that. returns when the next
    /// CF_Update is back, if that is by `until`, and how many more it has then
    #[inline(always)]
    pub(super) fn next_beside(&mut self, until: Time, class: u8) -> Option<(Time, i32)> {
        let Update { at, counts } = self.coming.take(until)?;
        let mut own = 0;
        for (other, credits) in counts.classes.into_iter().zip(counts.credits) {
            match (other ^ class) & self.pools {
                0 => own += credits as i32,
                _ => self.vcs[usize::from(other & self.pools)].left += credits as i32,
            }
        }
        Some((at, own))
    }

    /// when more are back than the port knows of. if it lacks some, that is after all that it has
    /// looked at
    #[inline(always)]
    pub fn next(&self) -> Time {
        self.coming.first()
    }

    /// those of `open`, a bit each, whose first packets have no credits by what is known. `first`:
    /// bytes of the first packet of a class
    pub fn lacking(&self, open: u32, first: impl Fn(usize) -> Option<u32>) -> u32 {
        let has = |class: usize, bytes| self.has(class as u8, self.costs.cbfc.credits(bytes));
        ones((open & self.classes()).into())
            .filter(|class| first(*class).is_some_and(|bytes| !has(*class, bytes)))
            .fold(0, |all, class| all | 1 << class)
    }

    /// a packet begins at `now`, on a wire that has been free for `idle` ps. returns the bytes that
    /// go ahead of it
    #[inline(always)]
    pub fn spends(&mut self, (now, idle): (Time, u64), class: u8, bytes: u32) -> u32 {
        self.last = self.costs.of(class, bytes);
        self.vcs[usize::from(class & self.pools)].left -= self.last as i32;
        if self.edge.is_none() {
            self.sent(now);
        }
        self.sets.take(now, idle)
    }

    /// that packet comes to the far end at `at`. if a host is there, its credits come back
    #[inline(always)]
    pub fn arrives_there(&mut self, at: Time, class: u8) {
        self.takes_there(at, class, self.last);
    }

    #[inline(always)]
    pub(super) fn takes_there(&mut self, at: Time, class: u8, credits: u32) {
        if let Some(back) = self.times.back
            && credits > 0
        {
            let at = at + back;
            self.coming.add(Freed { at, class, credits });
        }
    }

    /// the link has lost the last packet. `there`: when it was to come to the far end, if it was.
    /// returns when a CC_Update says so, if it had credits
    pub fn loses(&mut self, now: Time, class: u8, there: Option<Time>) -> Option<Time> {
        let credits = std::mem::take(&mut self.last);
        if credits == 0 {
            return None;
        }
        self.vcs[usize::from(class)].lost += credits;
        if let (Some(there), Some(back)) = (there, self.times.back) {
            let at = there + back;
            self.coming.take_back(Freed { at, class, credits });
        }
        let next = now + self.costs.cbfc.until_cc_update(now);
        self.cc_update = self.cc_update.min(next);
        Some(self.cc_update)
    }

    #[inline(always)]
    pub fn cc_update(&self) -> Time {
        self.cc_update
    }

    /// what CC_Updates say at `now`. none if `is_up` is false: they leave later
    pub fn synchronizes(&mut self, now: Time, is_up: bool) -> Vec<CreditCounts> {
        if !is_up {
            self.cc_update = now + self.costs.cbfc.until_cc_update(now);
            return Vec::new();
        }
        self.cc_update = Time::MAX;
        let classes: Vec<_> = self.costs.cbfc.classes.iter().collect();
        let mut lost = |class: u8| std::mem::take(&mut self.vcs[usize::from(class)].lost);
        let mut counts = |two: &[u8]| {
            let classes = [two[0], two[two.len() - 1]];
            let credits = classes.map(&mut lost);
            CreditCounts { classes, credits }
        };
        classes.chunks(2).map(&mut counts).collect()
    }

    /// a CC_Update comes to the far end at `at`
    pub fn synchronizes_there(&mut self, at: Time, lost: CreditCounts) {
        for (class, credits) in lost.by_class() {
            self.takes_there(at, class, credits);
        }
    }

    /// a CF_Update has come in
    #[inline(always)]
    pub fn comes(&mut self, at: Time, counts: CreditCounts) {
        self.coming.all.push(Update { at, counts });
    }

    /// what came in such an update. the port can use it at once
    #[inline(always)]
    pub(super) fn has_more(&mut self, credits: Credits) {
        self.vcs[usize::from(credits.class() & self.pools)].left += credits.count() as i32;
    }

    /// what came in an update at `at`, and the port does not know of
    pub(super) fn comes_later(&mut self, at: Time, credits: Credits) {
        let (class, credits) = (credits.class(), credits.count());
        self.comes(at, Freed { at, class, credits }.counts());
    }

    /// what is back by `known` can be used at once
    #[inline(always)]
    pub(super) fn learns_all(&mut self, known: Time) {
        while let Some(counts) = self.returned(known) {
            self.returns(counts);
        }
    }

    /// of a host: a packet has come in, and there is room for the next at once. the CF_Update takes
    /// its time on the wire all the same
    #[inline(always)]
    pub fn takes(&mut self, at: Time, class: u8, bytes: u32) {
        let credits = self.costs.of(class, bytes);
        if credits > 0 {
            self.frees(Freed { at, class, credits });
        }
    }

    #[inline(always)]
    fn frees(&mut self, freed: Freed) {
        self.sent(freed.at);
        self.leaving.add(freed);
    }

    /// of a host: its CF_Updates up to `until` have left
    #[inline(always)]
    fn sent(&mut self, until: Time) {
        while let Some(update) = self.leaving.take(until) {
            self.sets.sends(update.at);
        }
    }

    /// of a host: a CC_Update has come in. what the link has lost takes no room
    pub fn synchronized(&mut self, at: Time, lost: CreditCounts) {
        for (class, credits) in lost.by_class() {
            self.frees(Freed { at, class, credits });
        }
    }

    /// of a switch: a packet is queued here. none for one of a program
    #[inline(always)]
    pub(super) fn queues(&mut self, class: u8, held: Option<Held>) {
        if self.classes() >> class & 1 != 0 {
            self.vcs[usize::from(class)].queued.push(held);
        }
    }

    /// the first of a class leaves its queue
    #[inline(always)]
    pub(super) fn unqueues(&mut self, class: u8) -> Option<Held> {
        self.vcs[usize::from(class)].queued.pop().flatten()
    }

    pub(super) fn empties(&mut self) -> Vec<Held> {
        let queues = self.vcs.iter_mut().map(|vc| std::mem::take(&mut vc.queued));
        queues
            .flat_map(|queue| queue.iter().copied().flatten().collect::<Vec<_>>())
            .collect()
    }

    /// of a switch: a visit from `since` to `until` has freed `releases`. sends the CF_Updates that
    /// are due in it, and returns when the next one is
    #[inline(always)]
    pub(super) fn tell<G: Copy, B, R>(
        &mut self,
        (since, until): (Time, Time),
        releases: &mut Releases,
        out: &mut Outbox<Frame<G>, B, R>,
    ) -> Time {
        let Some(edge) = self.edge else {
            return Time::MAX;
        };
        let mut all = releases.all().iter();
        let (leaving, sets, there) = (&mut self.leaving, &mut self.sets, self.times.there);
        // no visit is longer than a span
        let span = since.as_ps() >> sets.bits;
        let (from, next) = (sets.since, Time::from_ps((span + 1) << sets.bits));
        let mut sent = [0; 3];
        let mut leaves = |Update { at, counts }| {
            sent[usize::from(at >= from) + usize::from(at >= next)] += SET;
            let update = Control::Credits(CreditUpdate::Freed, counts);
            (at, there, Frame::Control(update), None)
        };
        if leaving.others.is_empty() {
            let (mut last, mut spaced, gap) = (leaving.last.take(), leaving.spaced, leaving.gap);
            let due = std::iter::from_fn(|| {
                while let Some(number) = all.as_slice().first() {
                    let freed = Releases::freed(*number, since);
                    if let Some(last) = &mut last
                        && freed.at <= last.at
                    {
                        if !last.counts.add(freed.class, freed.credits) {
                            return None;
                        }
                        all.next();
                        continue;
                    }
                    all.next();
                    let (at, counts) = (freed.at.max(spaced), freed.counts());
                    spaced = at + gap;
                    if let Some(before) = last.replace(Update { at, counts }) {
                        return Some(leaves(before));
                    }
                }
                last.take_if(|last| last.at <= until).map(&mut leaves)
            });
            out.send_all(edge, due);
            (leaving.last, leaving.spaced) = (last, spaced);
        }
        for number in all {
            leaving.add(Releases::freed(*number, since));
        }
        if !leaving.others.is_empty() {
            let due = std::iter::from_fn(|| leaving.take(until).map(&mut leaves));
            out.send_all(edge, due);
        }
        let [_, early, late] = sent;
        if early > 0 && from <= next {
            sets.add(span, early);
        }
        if late > 0 {
            sets.add(span + 1, late);
        }
        releases.0.clear();
        leaving.first()
    }
}
