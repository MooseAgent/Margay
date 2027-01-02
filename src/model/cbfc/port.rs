//! what a port does with its credits while it is run by itself: the loops of
//! `Port::run_uncongested` ask here when a packet may go

use super::SwitchCredits;
use super::link::{Credits, Held, LinkCredits};
use crate::kernel::{Duration, Group, Key, Note, Time};
use crate::model::packet::Frame;
use crate::model::port::{ClassFlowControl, FlowControl, Serialization, Was};

/// the credits of a port, and the packets that come in for it
pub(in crate::model) struct PortCredits<'a, G> {
    link: &'a mut LinkCredits,
    switch: &'a mut SwitchCredits,
    arrivals: &'a Group<'a, Frame<G>>,
    /// what CF_Updates of the visit have brought that the port has not used yet
    notes: &'a [Note],
    /// the last time of the visit
    until: Time,
    /// credits that are back by then can be used
    known: Time,
}

impl<'a, G: Copy> PortCredits<'a, G> {
    #[inline(always)]
    pub fn new(
        link: &'a mut LinkCredits,
        switch: &'a mut SwitchCredits,
        arrivals: &'a Group<'a, Frame<G>>,
        until: Time,
    ) -> PortCredits<'a, G> {
        let notes = arrivals.notes();
        if !notes.is_empty() {
            // they come after what an earlier visit has left
            link.learns_all(arrivals.base());
        }
        PortCredits {
            link,
            switch,
            arrivals,
            notes,
            until,
            known: Time::ZERO,
        }
    }

    /// the port has done all up to the end of the visit
    #[inline(always)]
    pub fn end(self) {
        for note in self.notes {
            self.link.has_more(Credits::from_bits(note.number()));
        }
    }

    /// the port has done nothing yet, or goes on packet by packet
    pub fn put_notes_back(&mut self) {
        for note in std::mem::take(&mut self.notes) {
            let at = self.arrivals.base() + Duration::from_ps(note.after());
            self.link.comes_later(at, Credits::from_bits(note.number()));
        }
    }

    /// what a packet that came in this visit takes behind the port that it came in at
    #[inline(always)]
    fn held(&self, class: u8, credits: u32, came: Key) -> Option<Held> {
        Held::new(self.arrivals.from(came.place()).0, class, credits)
    }

    /// a packet begins at `now`, in ps
    #[inline(always)]
    fn leaves(&mut self, now: u64, held: Option<Held>) {
        if let Some(held) = held {
            self.switch.leaves(Time::from_ps(now), held);
        }
    }
}

/// `PortCredits` for a loop that sends one class. what each packet needs is by itself here
pub(in crate::model) struct ClassCredits<'a, 'b, G> {
    port: &'a mut PortCredits<'b, G>,
    wire: &'a Serialization,
    class: u8,
    is_lossless: bool,
    /// more than any packet takes for a class that needs none
    left: i32,
    /// of the last that has left
    last: u32,
    /// of a packet with so many bytes
    bytes: u32,
    credits: u32,
    /// no packet makes up for sets before
    sets_from: u64,
    /// `Sets::pause`
    pause: u64,
}

impl<G: Copy> ClassCredits<'_, '_, G> {
    #[inline(always)]
    fn measure(&mut self, bytes: u32) {
        if bytes != self.bytes {
            self.credits = self.port.link.costs.of(self.class, bytes);
            self.bytes = bytes;
        }
    }

    /// a packet has no credits by what is known, and could go at `now`. returns when it has
    #[inline(always)]
    fn wait(&mut self, mut now: u64) -> Option<u64> {
        let PortCredits {
            link,
            notes,
            arrivals,
            until,
            ..
        } = &mut *self.port;
        while self.left < self.credits as i32 {
            if let Some((note, later)) = notes.split_first() {
                *notes = later;
                let credits = Credits::from_bits(note.number());
                now = now.max(arrivals.base().as_ps() + note.after());
                match (credits.class() ^ self.class) & link.pools {
                    0 => self.left += credits.count() as i32,
                    _ => link.has_more(credits),
                }
                continue;
            }
            let (at, credits) = link.next_beside(*until, self.class)?;
            now = now.max(at.as_ps());
            self.left += credits;
        }
        Some(now)
    }

    #[cold]
    fn take_sets(&mut self, now: u64, idle: u64) -> u64 {
        let sets = &mut self.port.link.sets;
        let bytes = sets.take(Time::from_ps(now), idle);
        self.sets_from = sets.from();
        self.wire.time(bytes.into())
    }
}

impl<G: Copy> ClassFlowControl for ClassCredits<'_, '_, G> {
    #[inline(always)]
    fn begins(
        &mut self,
        bytes: u32,
        came: Option<Key>,
        (free_at, ready): (u64, u64),
        until: u64,
    ) -> Option<(u64, u64)> {
        self.measure(bytes);
        let mut now = ready;
        if self.left < self.credits as i32 {
            now = self.wait(now)?;
        }
        if now > until {
            return None;
        }
        self.left -= self.credits as i32;
        self.last = self.credits;
        let idle = now - free_at;
        let sets = match now >= self.sets_from || idle >= self.pause {
            true => self.take_sets(now, idle),
            false => 0,
        };
        if self.is_lossless {
            let port = &mut *self.port;
            let held = match came {
                Some(came) => port.held(self.class, self.credits, came),
                None => port.link.unqueues(self.class),
            };
            port.leaves(now, held);
            let arrival = now + sets + self.wire.of(bytes).1.as_ps();
            (port.link).takes_there(Time::from_ps(arrival), self.class, self.credits);
        }
        Some((now, sets))
    }

    #[inline(always)]
    fn end(self) {
        let link = &mut *self.port.link;
        link.last = self.last;
        if self.is_lossless {
            link.vcs[usize::from(self.class & link.pools)].left = self.left;
        }
    }
}

impl<'b, G: Copy> FlowControl for PortCredits<'b, G> {
    const IS_EMPTY: bool = false;
    const HAS_CREDITS: bool = true;

    type OneClass<'a>
        = ClassCredits<'a, 'b, G>
    where
        Self: 'a;

    #[inline(always)]
    fn one_class<'a>(
        &'a mut self,
        class: usize,
        wire: &'a Serialization,
    ) -> ClassCredits<'a, 'b, G> {
        let is_lossless = self.link.classes() >> class & 1 != 0;
        let class = class as u8;
        let left = match is_lossless {
            true => self.link.vcs[usize::from(class & self.link.pools)].left,
            false => i32::MAX,
        };
        ClassCredits {
            wire,
            class,
            left,
            last: self.link.last,
            // no packet has so many
            bytes: u32::MAX,
            credits: 0,
            sets_from: self.link.sets.from(),
            pause: self.link.sets.pause,
            is_lossless,
            port: self,
        }
    }

    fn goes_by_event(&mut self) {
        self.put_notes_back();
    }

    #[inline(always)]
    fn knows(&mut self, before: Key) {
        let end = self.arrivals.base().as_ps() + before.after();
        self.known = self.until.min(Time::from_ps(end.saturating_sub(1)));
    }

    #[inline(always)]
    fn next(&self) -> Key {
        match self.link.next() {
            at if at <= self.until => Key::behind(at.since(self.arrivals.base()).as_ps()),
            _ => Key::NEVER,
        }
    }

    #[inline(always)]
    fn suffices(&mut self, (class, bytes): (usize, u32)) -> bool {
        self.link.suffice(self.known, class as u8, bytes)
    }

    #[inline(always)]
    fn sends(
        &mut self,
        (now, idle): (u64, u64),
        (class, bytes): (usize, u32),
        was: Was,
        wire: &Serialization,
    ) -> u64 {
        let class = class as u8;
        let held = match was.came {
            Some(came) => {
                let credits = self.link.costs.of(class, was.bytes);
                self.held(class, credits, came)
            }
            None => self.link.unqueues(class),
        };
        self.leaves(now, held);
        let sets = self.link.spends((Time::from_ps(now), idle), class, bytes);
        let sets = wire.time(sets.into());
        let arrival = now + sets + wire.of(bytes).1.as_ps();
        self.link.arrives_there(Time::from_ps(arrival), class);
        sets
    }

    #[inline(always)]
    fn queues(&mut self, (class, bytes): (usize, u32), came: Key) {
        let credits = self.link.costs.of(class as u8, bytes);
        let held = self.held(class as u8, credits, came);
        self.link.queues(class as u8, held);
    }
}
