//! what a port does with its credits while it is run by itself: the loops of `Port::run_uncongested`
//! ask here when a packet may go

use super::link::{Held, LinkCredits, Release, Releases};
use super::{AHEAD, CF_UPDATE, Costs, CreditCounts, Credits};
use crate::bits::ones;
use crate::kernel::{Duration, Group, Key, Place, Time};
use crate::model::packet::{Control, Frame};
use crate::model::port::{ClassFlowControl, FlowControl, Port, Serialization};
use crate::model::port_set::PortSet;

/// the credits of a port, and all that comes in for it
pub struct PortCredits<'a, G> {
    costs: &'a mut Costs,
    link: &'a mut LinkCredits,
    releases: &'a mut [Releases],
    waiting: &'a mut PortSet,
    arrivals: &'a Group<'a, Frame<G>>,
    /// the CF_Updates that it does not know of yet
    updates: &'a [Key],
}

impl Credits {
    #[inline(always)]
    pub fn of_port<'a, G: Copy>(
        &'a mut self,
        port: u32,
        arrivals: &'a Group<'a, Frame<G>>,
    ) -> PortCredits<'a, G> {
        self.waiting.insert(port);
        PortCredits {
            costs: &mut self.costs,
            link: &mut self.links[port as usize],
            releases: &mut self.releases,
            waiting: &mut self.waiting,
            arrivals,
            updates: match arrivals.kinds() >> CF_UPDATE & 1 {
                0 => &[],
                _ => arrivals.keys(CF_UPDATE as usize),
            },
        }
    }
}

impl<G: Copy> PortCredits<'_, G> {
    /// what the packet at `came` takes behind the port that it came in at
    #[inline(always)]
    fn held(&mut self, came: Place) -> Option<Held> {
        let Frame::Packet(packet) = self.arrivals.message(came).0 else {
            return None;
        };
        let class = packet.class();
        let credits = self.costs.of(class, packet.bytes());
        (credits > 0).then(|| Held {
            from: self.arrivals.from(came).0,
            class,
            credits,
        })
    }

    /// the port has sent all that it may in the visit
    #[inline(always)]
    pub fn end(mut self, port: &mut Port<G>) {
        // each has all counts from the start of the run
        let classes = self.costs.cbfc.classes.bits();
        if classes.is_power_of_two()
            && let [.., last] = self.updates
        {
            self.updates = std::slice::from_ref(last);
        }
        self.learns(Key::NEVER);
        let waiting = port.waiting() & classes;
        let lacking = ones(waiting.into()).filter(|class| {
            let bytes = port.next_bytes(*class as u8);
            bytes.is_some_and(|bytes| !self.suffices((*class, bytes)))
        });
        let lacking = lacking.fold(0, |all, class| all | 1 << class);
        port.lack_credits(lacking);
    }
}

/// `PortCredits` for a loop that sends one class. what each packet needs is by itself here
pub struct ClassCredits<'a, 'b, G> {
    port: &'a mut PortCredits<'b, G>,
    wire: &'a Serialization,
    class: u8,
    is_lossless: bool,
    /// more than any packet takes for a class that needs none
    left: i64,
    spent: u32,
    /// of a packet with so many bytes: the credits, and how long its head takes on the wire
    bytes: u32,
    credits: u32,
    head: u64,
    /// no packet makes up for sets before
    sets_from: u64,
    /// `Sets::pause`
    pause: u64,
}

impl<G: Copy> ClassCredits<'_, '_, G> {
    #[inline(always)]
    fn measure(&mut self, bytes: u32) {
        if bytes != self.bytes {
            self.credits = self.port.costs.of(self.class, bytes);
            self.head = self.wire.with_preamble(bytes.min(AHEAD));
            self.bytes = bytes;
        }
    }

    /// a packet has no credits at `now`. returns when it has
    #[inline(always)]
    fn wait(&mut self, mut now: u64) -> Option<u64> {
        let PortCredits {
            link,
            arrivals,
            updates,
            ..
        } = &mut *self.port;
        while self.left < self.credits.into() {
            let (update, later) = updates.split_first()?;
            *updates = later;
            now = now.max(arrivals.time(*update).as_ps());
            self.left += link.learns(counts(arrivals, *update), self.class);
        }
        Some(now)
    }

    #[cold]
    fn take_sets(&mut self, now: u64, idle: u64) -> u64 {
        let (sets, now) = (&mut self.port.link.sets, Time::from_ps(now));
        let bytes = sets.owed(now, idle);
        sets.begins(now, idle);
        self.sets_from = sets.from();
        self.wire.time(bytes.into())
    }
}

impl<G: Copy> ClassFlowControl for ClassCredits<'_, '_, G> {
    #[inline(always)]
    fn begins(
        &mut self,
        bytes: u32,
        came: Option<Place>,
        (free_at, ready): (u64, u64),
        until: u64,
    ) -> Option<(u64, u64)> {
        self.measure(bytes);
        let mut now = ready;
        if self.left < self.credits.into() {
            now = self.wait(now)?;
        }
        if now > until {
            return None;
        }
        self.left -= i64::from(self.credits);
        self.spent = self.spent.wrapping_add(self.credits);
        let idle = now - free_at;
        let sets = match now >= self.sets_from || idle >= self.pause {
            true => self.take_sets(now, idle),
            false => 0,
        };
        let head = Time::from_ps(now + sets + self.head);
        let port = &mut *self.port;
        let time = Time::from_ps(now);
        port.link.heads.push((time, head));
        if self.is_lossless {
            let held = match came {
                Some(came) => port.held(came),
                None => port.link.vcs[usize::from(self.class)]
                    .queued
                    .pop()
                    .flatten(),
            };
            if let Some(held) = held {
                release(
                    port.releases,
                    port.waiting,
                    time + port.costs.cbfc.latency,
                    held,
                );
            }
        }
        Some((now, sets))
    }

    #[inline(always)]
    fn end(self) {
        if self.is_lossless {
            let link = &mut *self.port.link;
            link.vcs[usize::from(self.class & link.pools)].left = self.left;
            let vc = &mut link.vcs[usize::from(self.class)];
            vc.consumed = vc.consumed.wrapping_add(self.spent);
        }
    }
}

/// `held` is free at a time
#[inline(always)]
fn release(releases: &mut [Releases], waiting: &mut PortSet, at: Time, held: Held) {
    let Held {
        from,
        class,
        credits,
    } = held;
    releases[from as usize].push(Release { at, class, credits });
    waiting.insert(from);
}

/// what a CF_Update says
#[inline(always)]
fn counts<G: Copy>(arrivals: &Group<Frame<G>>, update: Key) -> CreditCounts {
    match arrivals.message(update.place()).0 {
        Frame::Control(Control::Credits(_, counts)) => *counts,
        _ => unreachable!("a CF_Update"),
    }
}

impl<'b, G: Copy> FlowControl for PortCredits<'b, G> {
    const IS_NONE: bool = false;
    const KINDS: u64 = 1 << CF_UPDATE;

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
        let class = class as u8;
        let is_lossless = self.costs.cbfc.is_lossless(class);
        let left = match is_lossless {
            true => self.link.vcs[usize::from(class & self.link.pools)].left,
            false => i64::MAX,
        };
        ClassCredits {
            wire,
            class,
            left,
            spent: 0,
            // no packet has so many
            bytes: u32::MAX,
            credits: 0,
            head: 0,
            sets_from: self.link.sets.from(),
            pause: self.link.sets.pause,
            is_lossless,
            port: self,
        }
    }

    #[inline(always)]
    fn learns(&mut self, before: Key) {
        while let Some((update, later)) = self.updates.split_first()
            && *update < before
        {
            self.updates = later;
            self.link.learns_all(counts(self.arrivals, *update));
        }
    }

    #[inline(always)]
    fn next(&self) -> Key {
        self.updates.first().copied().unwrap_or(Key::NEVER)
    }

    #[inline(always)]
    fn suffices(&mut self, packet: (usize, u32)) -> bool {
        let class = packet.0 as u8;
        self.link.suffice(class, self.costs.of(class, packet.1))
    }

    #[inline(always)]
    fn sends(
        &mut self,
        (now, idle): (u64, u64),
        packet: (usize, u32),
        came: Option<Place>,
        wire: &Serialization,
    ) -> u64 {
        let class = packet.0 as u8;
        self.link.spends(class, self.costs.of(class, packet.1));
        let held = match came {
            Some(came) => self.held(came),
            None => self.link.vcs[packet.0].queued.pop().flatten(),
        };
        let now = Time::from_ps(now);
        if let Some(held) = held {
            release(
                self.releases,
                self.waiting,
                now + self.costs.cbfc.latency,
                held,
            );
        }
        let sets = wire.time(self.link.sets.owed(now, idle).into());
        self.link.sets.begins(now, idle);
        let head = sets + wire.with_preamble(packet.1.min(AHEAD));
        self.link.heads.push((now, now + Duration::from_ps(head)));
        sets
    }

    #[inline(always)]
    fn queues(&mut self, class: usize, came: Place) {
        if self.costs.cbfc.is_lossless(class as u8) {
            let held = self.held(came);
            self.link.vcs[class].queued.push(held);
        }
    }
}
