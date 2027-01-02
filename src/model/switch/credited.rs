//! a visit to a switch whose ports have credits. each is run by itself, with the packets that come
//! in for it. one that leaves frees credits at the port that it came in at, and
//! `SwitchCredits::tell` sends the CF_Updates that say so once all ports have been run

use super::hardware::Hardware;
use super::independent::{Egress, PortWire};
use super::{InboxOf, OutboxOf, Switch, undeliverable};
use crate::kernel::{Delivery, Group, SortedGroup, Time};
use crate::model::buffer::Shared;
use crate::model::cbfc::{PortCredits, SwitchCredits};
use crate::model::packet::{Control, Frame};
use crate::model::port::{Admission, HeldBy, Port};
use crate::model::program::Program;
use crate::model::{Record, Wire};

/// for so many messages `Port::run_uncongested` takes less than `run_few`
const MANY: usize = 2;

impl<H, S: Program<H>> Switch<H, S> {
    /// each packet is in the group of its port. the program has nothing to do but at egress
    #[inline(never)]
    pub(super) fn run_credited<I, R, A>(
        &mut self,
        inbox: &mut InboxOf<H, S, I>,
        out: &mut OutboxOf<H, S, R, A>,
    ) -> Time {
        let hardware = &mut self.data_plane.hardware;
        let departures = &mut self.parts[0].departures;
        let until = inbox.until();
        let mut next = departures.run_without_messages(inbox, |port, none| {
            hardware.run_credited_port(port, none, until, out)
        });
        while let Some((port, mut arrivals)) = inbox.next_group() {
            if port as usize == hardware.ports.len() {
                for delivery in arrivals.in_order().iter() {
                    hardware.drop_with_credits(&delivery, out);
                }
                continue;
            }
            let due = hardware.run_credited_port(port, &mut arrivals, until, out);
            departures.set(port, due);
            next = next.min(due);
        }
        next.min(hardware.tell(until, out)).min(self.timers.next())
    }
}

impl<H, S: Program<H>> Hardware<H, S> {
    /// all that a port does up to the end of the visit, with what comes in for it. returns when it
    /// is due after that
    #[inline(always)]
    fn run_credited_port<R, A>(
        &mut self,
        port: u32,
        arrivals: &mut Group<Frame<S::Shim>>,
        until: Time,
        out: &mut OutboxOf<H, S, R, A>,
    ) -> Time {
        let at = &mut self.ports[port as usize];
        let (Some(credits), Some(shared)) = (&mut self.credits, &mut self.buffer) else {
            unreachable!("ports with credits have a buffer in common");
        };
        let registers = &mut self.registers[port as usize];
        let is_plain = at.is_plain();
        if let Some(mut link) = at.take_credits() {
            let others = !shared.credited();
            let before = at.queued_in(others);
            let mut own = PortCredits::new(&mut link, credits, arrivals, until);
            let is_simple = is_plain || at.takes_turns();
            let are_few = is_plain && arrivals.len() < MANY && !S::EVENTS.has_egress();
            let handler = &mut Egress::<H, S>(registers, self.credited);
            let is_done = are_few && at.run_few(arrivals, until, out, &mut own)
                || is_simple && at.run_uncongested(arrivals, until, out, handler, &mut own);
            match is_done {
                true => own.end(),
                false => own.put_notes_back(),
            }
            at.put_credits(Some(link));
            if is_done {
                let after = at.queued_in(others);
                shared.count_all((port, at), (before, after), arrivals);
                return at.due();
            }
        }
        let run = CreditedRun::<H, S, R, A> {
            wire: PortWire::new((port, self.credited), registers, out),
            at,
            credits,
            shared,
        };
        run.run(&mut arrivals.in_order(), until)
    }

    /// a packet that no port gets
    #[cold]
    fn drop_with_credits<R, A>(
        &mut self,
        delivery: &Delivery<Frame<S::Shim>>,
        out: &mut OutboxOf<H, S, R, A>,
    ) {
        if let Some(headers) = delivery.body {
            out.bodies.take(headers);
        }
        if let Frame::Packet(packet) = &delivery.message {
            out.record(delivery.time, 0, || Record::Loss(undeliverable(packet)));
            self.arrives(delivery.from.0, (packet.class(), packet.bytes()));
            self.passes(delivery.time);
        }
    }
}

/// a port with credits that is run by itself, event by event
struct CreditedRun<'a, H, S: Program<H>, R, A> {
    at: &'a mut Port<S::Shim>,
    credits: &'a mut SwitchCredits,
    shared: &'a mut Shared,
    wire: PortWire<'a, false, H, S, R, A>,
}

impl<H, S: Program<H>, R, A> CreditedRun<'_, H, S, R, A> {
    /// returns when the port is due after that
    #[inline(never)]
    fn run(mut self, arrivals: &mut SortedGroup<Frame<S::Shim>>, until: Time) -> Time {
        let mut taken = 0;
        loop {
            let message = arrivals.get(taken).map_or(Time::MAX, |(time, _)| time);
            let due = self.at.due();
            let now = message.min(due);
            if now > until {
                return due;
            }
            if now == message {
                if let Some(delivery) = arrivals.delivery(taken) {
                    self.receive(&delivery);
                }
                taken += 1;
            } else {
                self.send(now, |at, wire| at.tx_done(now, wire));
            }
        }
    }

    /// `next` may send a packet that was queued
    #[inline(always)]
    fn send<T>(
        &mut self,
        now: Time,
        next: impl FnOnce(&mut Port<S::Shim>, &mut PortWire<'_, false, H, S, R, A>) -> T,
    ) {
        let before = self.at.queue_length();
        next(self.at, &mut self.wire);
        let after = self.at.queue_length();
        if after < before {
            let class = self.at.last_class();
            self.shared.changed(class, before, after);
            self.shared.released(self.wire.port, class);
            self.credits.unqueues(now, self.at, class);
        }
    }

    #[inline(always)]
    fn receive(&mut self, delivery: &Delivery<Frame<S::Shim>>) {
        let (now, from, port) = (delivery.time, delivery.from.0, self.wire.port);
        match (&delivery.message, delivery.body) {
            (Frame::Packet(packet), Some(headers)) => {
                let mut packet = *packet;
                let (class, bytes) = (packet.class(), packet.bytes());
                self.credits.arrives(from, class, bytes);
                if (self.at).is_lost_on_its_way(now, &packet, headers, &mut self.wire) {
                    return self.credits.passes(now);
                }
                let before = self.at.queue_length();
                let sent = (&mut packet, headers);
                let admission = (self.at).admit(now, class, sent, |_, _| u64::MAX, &mut self.wire);
                let after = self.at.queue_length();
                // less if a longer packet has been cut in its place
                self.shared.changed(class, before, after);
                if after > before {
                    self.credits.queues(self.at, class);
                    if admission == Admission::Accepted {
                        self.shared.stored((from, class), (port, class), bytes);
                    }
                }
                self.credits.passes(now);
            }
            (&Frame::Control(Control::Pause { class, paused }), _) => {
                let pause = (class, paused);
                self.send(now, |at, wire| {
                    at.pause(now, HeldBy::FarEnd, pause, wire);
                });
            }
            (&Frame::Control(Control::LinkSpeed { per_8_bytes }), _) => {
                self.at.set_inbound_speed(per_8_bytes);
            }
            (_, Some(headers)) => self.wire.free(headers),
            (_, None) => {}
        }
    }
}
