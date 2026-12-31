//! a visit to a switch whose ports have credits. a packet that leaves one port frees credits at the
//! port that it came in at, `Cbfc::latency` later. so within a window of that length no port has an
//! effect on another, and each is run by itself up to the end of one window after the other

use super::hardware::Hardware;
use super::independent::{CREDITS, PortWire};
use super::{InboxOf, OutboxOf, Switch, undeliverable};
use crate::kernel::{Delivery, Duration, Groups, Key, SortedGroup, Time};
use crate::model::buffer::Shared;
use crate::model::cbfc::{CreditCounts, CreditUpdate, Credits, PortCredits, after};
use crate::model::packet::{Control, Frame, Queued};
use crate::model::port::{Admission, HeldBy, Port};
use crate::model::program::Program;
use crate::model::{Record, Wire};

/// the ports in such a visit
#[derive(Clone, Default)]
pub(super) struct Turns {
    by_port: Vec<Turn>,
    /// those that have something to do in it. the others wait
    active: Vec<u32>,
}

/// a port in such a visit
#[derive(Clone, Copy)]
struct Turn {
    /// when it is due next
    due: Time,
    is_active: bool,
    has_begun: bool,
    /// all that it sends is of this class, in one order. none: it is to be asked for each packet
    class: Option<u8>,
    /// how many of its messages it has taken. of a port with a `class`: packets, and CF_Updates
    taken: usize,
    updates: usize,
    /// when the next packet of that class has come and has credits. `Time::MAX`: not in this visit
    ready: Time,
    /// credits that it takes
    cost: u32,
    /// bytes that its queues held at the start
    before: u64,
}

impl Turn {
    const WAITS: Turn = Turn {
        due: Time::MAX,
        is_active: false,
        has_begun: false,
        class: None,
        taken: 0,
        updates: 0,
        ready: Time::MAX,
        cost: 0,
        before: 0,
    };
}

impl Turns {
    /// `port` has something to do at `time`
    #[inline(always)]
    fn expect(&mut self, port: u32, time: Time) {
        let turn = &mut self.by_port[port as usize];
        turn.due = time.min(turn.due);
        if !turn.is_active {
            turn.is_active = true;
            self.active.push(port);
        }
    }

    /// when the first of them is due
    fn first(&self) -> Time {
        let due = |port: &u32| self.by_port[*port as usize].due;
        self.active.iter().map(due).min().unwrap_or(Time::MAX)
    }
}

impl<H, S: Program<H>> Switch<H, S> {
    /// each packet is in the group of its port. the program has nothing to do but at egress
    #[inline(never)]
    pub(super) fn run_windows<I, R, A>(
        &mut self,
        latency: Duration,
        inbox: &mut InboxOf<H, S, I>,
        out: &mut OutboxOf<H, S, R, A>,
    ) -> Time {
        let hardware = &mut self.data_plane.hardware;
        let until = inbox.until();
        let mut groups = inbox.groups();
        let ports = hardware.ports.len() as u32;
        if groups.kinds(ports) != 0 {
            groups.merge(ports);
            for delivery in groups.rest(ports, 0).iter() {
                hardware.drop_with_credits(&delivery, out);
            }
        }
        let departures = &mut self.parts[0].departures;
        let mut turns = std::mem::take(&mut hardware.turns_of_ports);
        turns.by_port.resize(ports as usize, Turn::WAITS);
        let credits = hardware.credits.iter();
        let credits = credits.flat_map(|credits| credits.waiting());
        for port in groups.nonempty().chain(departures.iter()).chain(credits) {
            if port < ports {
                turns.expect(port, Time::MAX);
            }
        }
        for port in &turns.active {
            turns.by_port[*port as usize] = hardware.begin(*port, &mut groups);
        }
        loop {
            let start = turns.first();
            if start > until || out.has_violation() {
                break;
            }
            let end = until.min(Time::from_ps((start + latency).as_ps() - 1));
            // one that gets something to do meanwhile is due after that
            for at in 0..turns.active.len() {
                let port = turns.active[at];
                if turns.by_port[port as usize].due <= end {
                    hardware.run_window(port, &mut groups, end, &mut turns, out);
                }
            }
        }
        let mut next = self.timers.next();
        for port in &turns.active {
            let turn = std::mem::replace(&mut turns.by_port[*port as usize], Turn::WAITS);
            hardware.end(*port, &groups, &turn);
            let due = hardware.ports[*port as usize].due();
            departures.set(*port, due);
            next = next.min(due);
        }
        groups.clear();
        if let Some(credits) = &mut hardware.credits {
            credits.settle_all(turns.active.iter().copied());
            next = next.min(credits.next());
        }
        turns.active.clear();
        hardware.turns_of_ports = turns;
        next
    }
}

impl<H, S: Program<H>> Hardware<H, S> {
    /// a visit begins for a port, with what its group has
    #[inline(always)]
    fn begin(&mut self, port: u32, groups: &mut Groups<Frame<S::Shim>>) -> Turn {
        let at = &mut self.ports[port as usize];
        let (Some(credits), Some(shared)) = (&mut self.credits, &self.buffer) else {
            unreachable!("ports with credits have a buffer in common");
        };
        let due = at.due().min(credits.next_of(port));
        let kinds = groups.kinds(port);
        let packets = kinds & !(1 << CREDITS);
        let one = match packets.is_power_of_two() {
            true => packets.trailing_zeros() as usize,
            false => 0,
        };
        let size = groups.size(port, one);
        let class = at.sends_one_class(packets, size);
        let class =
            class.filter(|class| !S::EVENTS.has_egress() && !shared.is_paused_by_pfc(*class));
        let mut turn = Turn {
            due,
            is_active: true,
            has_begun: true,
            class,
            before: at.queue_length(),
            ..Turn::WAITS
        };
        let Some(class) = class else {
            if kinds & kinds.wrapping_sub(1) != 0 {
                groups.merge(port);
            }
            let first = groups.rest(port, 0).get(0);
            turn.due = due.min(first.map_or(Time::MAX, |(time, _)| time));
            return turn;
        };
        at.begin_line();
        let mut line = credits.of_port(port, class);
        let (packets, updates) = (line_of(groups, port, class), updates_of(groups, port));
        turn.find_next((packets, updates), groups, at, &mut line);
        turn.due = line.first().min(at.free_at().max(turn.ready));
        turn
    }

    /// all that a port does up to `until`
    #[inline(always)]
    fn run_window<R, A>(
        &mut self,
        port: u32,
        groups: &mut Groups<Frame<S::Shim>>,
        until: Time,
        turns: &mut Turns,
        out: &mut OutboxOf<H, S, R, A>,
    ) {
        let mut turn = turns.by_port[port as usize];
        if !turn.has_begun {
            if let Some(credits) = &mut self.credits {
                credits.settle(port);
            }
            turn = self.begin(port, groups);
            turns.by_port[port as usize] = turn;
        }
        let at = &mut self.ports[port as usize];
        let (Some(credits), Some(shared)) = (&mut self.credits, &mut self.buffer) else {
            unreachable!("ports with credits have a buffer in common");
        };
        let mut wire = PortWire::new(port, &mut self.registers[port as usize], out);
        if let Some(class) = turn.class {
            let line = credits.of_port(port, class);
            turn.run((port, class), until, groups, (at, line), turns, &mut wire);
            return;
        }
        let run = CreditedRun::<H, S, R, A> {
            wire,
            at,
            credits,
            shared,
            turns,
        };
        let taken = run.run(&mut groups.rest(port, turn.taken), until);
        turns.by_port[port as usize].taken += taken;
    }

    /// the visit ends. queues what has come and has not left
    #[inline(always)]
    fn end(&mut self, port: u32, groups: &Groups<Frame<S::Shim>>, turn: &Turn) {
        let at = &mut self.ports[port as usize];
        let (Some(credits), Some(shared)) = (&mut self.credits, &mut self.buffer) else {
            unreachable!("ports with credits have a buffer in common");
        };
        let Some(class) = turn.class else {
            return;
        };
        for key in &line_of(groups, port, class)[turn.taken..] {
            if let (Frame::Packet(fields), Some(headers)) = groups.message(key.place()) {
                let fields = *fields;
                at.queue(class, Queued { fields, headers });
                credits.arrives(groups.from(key.place()).0, class, fields.bytes());
                credits.queues(port, class);
            }
        }
        let mut line = credits.of_port(port, class);
        for key in &updates_of(groups, port)[turn.updates..] {
            line.learns(counts(groups, *key));
        }
        credits.end_line(port, class, at);
        at.end_line();
        shared.changed(class, turn.before, at.queue_length());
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

/// the packets of one class that come to a port
#[inline(always)]
fn line_of<'a, G: Copy>(groups: &'a Groups<Frame<G>>, port: u32, class: u8) -> &'a [Key] {
    match groups.kinds(port) >> class & 1 {
        0 => &[],
        _ => groups.keys(port, class.into()),
    }
}

/// the CF_Updates
#[inline(always)]
fn updates_of<'a, G: Copy>(groups: &'a Groups<Frame<G>>, port: u32) -> &'a [Key] {
    line_of(groups, port, CREDITS as u8)
}

/// what one of them says
#[inline(always)]
fn counts<G: Copy>(groups: &Groups<Frame<G>>, key: Key) -> CreditCounts {
    match groups.message(key.place()).0 {
        Frame::Control(Control::Credits(_, counts)) => *counts,
        _ => unreachable!("a CF_Update"),
    }
}

impl Turn {
    /// finds the packet that a port with a class sends next: when it has come, and with it the
    /// CF_Update that it waits for
    #[inline(always)]
    fn find_next<G: Copy>(
        &mut self,
        (packets, updates): (&[Key], &[Key]),
        groups: &Groups<Frame<G>>,
        at: &Port<G>,
        credits: &mut PortCredits,
    ) {
        let (mut ready, bytes) = match at.queue_length() {
            0 => match packets.get(self.taken) {
                Some(key) => (groups.time(*key), groups.message(key.place()).0.bytes()),
                None => {
                    self.ready = Time::MAX;
                    return;
                }
            },
            _ => (
                Time::ZERO,
                at.next_bytes(self.class.unwrap_or(0)).unwrap_or(0),
            ),
        };
        self.cost = credits.cost(bytes);
        while !credits.suffice(self.cost) {
            let Some(update) = updates.get(self.updates) else {
                ready = Time::MAX;
                break;
            };
            credits.learns(counts(groups, *update));
            ready = ready.max(groups.time(*update));
            self.updates += 1;
        }
        self.ready = ready;
    }

    /// all that such a port does up to `until`
    #[inline(always)]
    fn run<G: Copy>(
        mut self,
        (port, class): (u32, u8),
        until: Time,
        groups: &Groups<Frame<G>>,
        (at, mut credits): (&mut Port<G>, PortCredits),
        turns: &mut Turns,
        out: &mut impl Wire<Shim = G>,
    ) {
        let messages = (line_of(groups, port, class), updates_of(groups, port));
        let mut due = credits.first();
        loop {
            let start = at.free_at().max(self.ready);
            if due < start {
                if due > until {
                    self.due = due;
                    break;
                }
                let no_packet_until = until.min(Time::from_ps(start.as_ps() - 1));
                due = credits.run(no_packet_until, at, out);
                continue;
            }
            if start > until {
                self.due = start;
                break;
            }
            let from = if at.queue_length() > 0 {
                at.send_first(start, class, out);
                None
            } else {
                let place = messages.0[self.taken].place();
                self.taken += 1;
                let (Frame::Packet(packet), Some(headers)) = groups.message(place) else {
                    unreachable!("a packet");
                };
                at.send(start, class, (&mut { *packet }, headers), out);
                Some(groups.from(place).0)
            };
            let (from, free_at) = credits.sends(start, from, self.cost);
            match from == port {
                true => due = due.min(free_at),
                false => turns.expect(from, free_at),
            }
            self.find_next(messages, groups, at, &mut credits);
        }
        turns.by_port[port as usize] = self;
    }
}

/// a port with credits that is run by itself
struct CreditedRun<'a, H, S: Program<H>, R, A> {
    at: &'a mut Port<S::Shim>,
    credits: &'a mut Credits,
    shared: &'a mut Shared,
    turns: &'a mut Turns,
    wire: PortWire<'a, false, H, S, R, A>,
}

impl<H, S: Program<H>, R, A> CreditedRun<'_, H, S, R, A> {
    /// returns how many of `arrivals` it has taken
    #[inline(never)]
    fn run(mut self, arrivals: &mut SortedGroup<Frame<S::Shim>>, until: Time) -> usize {
        let port = self.wire.port;
        self.credits.settle(port);
        let mut taken = 0;
        loop {
            let message = arrivals.get(taken).map_or(Time::MAX, |(time, _)| time);
            let now = message.min(self.at.due());
            if now > until {
                (self.credits).catch_up(after(until), port, self.at, &mut self.wire);
                let due = message.min(self.at.due()).min(self.credits.next_of(port));
                self.turns.by_port[port as usize].due = due;
                return taken;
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
        let port = self.wire.port;
        (self.credits).catch_up(now, port, self.at, &mut self.wire);
        let before = self.at.queue_length();
        next(self.at, &mut self.wire);
        let after = self.at.queue_length();
        if after < before {
            let (class, _) = self.at.last_sent();
            self.shared.changed(class, before, after);
            self.shared.released(port, class);
            let from = self.credits.unqueues(now, port, class);
            self.credits.sent(now, port, self.at);
            self.leaves(now, from);
        }
    }

    /// what a packet that has left held comes free at port `from`
    #[inline(always)]
    fn leaves(&mut self, now: Time, from: Option<u32>) {
        if let Some(from) = from {
            self.turns.expect(from, now + self.credits.latency());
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
                let before = self.at.queue_length();
                let sent = (&mut packet, headers);
                let limit = |_, _| u64::MAX;
                (self.credits).catch_up(now, port, self.at, &mut self.wire);
                let admission =
                    (self.credits).admit(now, port, self.at, sent, limit, &mut self.wire);
                let after = self.at.queue_length();
                // less if a longer packet has been cut in its place
                self.shared.changed(class, before, after);
                if after > before {
                    self.credits.queues(port, class);
                    if admission == Admission::Accepted {
                        self.shared.stored((from, class), (port, class), bytes);
                    }
                }
                let from = self.credits.passes(now);
                self.leaves(now, from);
            }
            (&Frame::Control(Control::Credits(CreditUpdate::Freed, counts)), _) => {
                if self.credits.returned(port, self.at, counts) {
                    self.send(now, |at, wire| at.resume(now, wire));
                }
            }
            (&Frame::Control(Control::Pause { class, paused }), _) => {
                let pause = (class, paused);
                self.send(now, |at, wire| {
                    at.pause(now, HeldBy::FarEnd, pause, wire);
                });
            }
            (_, Some(headers)) => self.wire.free(headers),
            (_, None) => {}
        }
    }
}
