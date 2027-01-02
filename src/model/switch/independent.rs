//! a visit in which the ports of a switch have no effect on each other. each is run by itself, with
//! all that it sends and queues, and its state is in the cache once for all of that. if the
//! program looks at a port, that one is run up to the time of the look

use super::asic::Execution;
use super::data_plane::DataPlane;
use super::due_ports::DuePorts;
use super::hardware::Hardware;
use super::{InboxOf, OutboxOf, Part, Switch, Timer, TimersOf, undeliverable};
use crate::kernel::{
    Bucket, Delivery, Duration, Effects, Group, InEdge, Key, OutEdge, Slot, SortedGroup, Store,
    Time,
};
use crate::model::buffer::{Changes, NOWHERE, SENT, Shared};
use crate::model::cbfc::CreditUpdate;
use crate::model::packet::{Control, Descriptor, Fields, Frame};
use crate::model::port::{Admission, EgressHandler, HeldBy, Outage, Port, Scratch};
use crate::model::program::{EgressHop, EgressMetadata, HeadersOf, Program};
use crate::model::{Loss, Record, Wire};

/// `Bucket::kind` of what is no packet
const NO_PACKET: u32 = 63;

/// for fewer packets `Port::run_batch` takes longer than one call for each
const BATCH: usize = 4;

/// if a port gets so many on average, it takes less for all of them together than for one that
/// leaves at once and the others
pub(super) const MANY: usize = 8;

impl<H, S: Program<H>> Switch<H, S> {
    /// each packet is in the group of its port. the program has nothing to do but at egress.
    /// `SHARED`: the ports have a buffer in common, which only counts
    #[inline(always)]
    pub(super) fn run_ports<const SHARED: bool, I, R, A>(
        &mut self,
        inbox: &mut InboxOf<H, S, I>,
        out: &mut OutboxOf<H, S, R, A>,
    ) -> Time {
        let hardware = &mut self.data_plane.hardware;
        let part = &mut self.parts[inbox.part() as usize];
        let next = part.run_all::<SHARED, H, S, I, R, A>(hardware, inbox, out);
        hardware.settle::<SHARED>();
        next.min(self.timers.next())
    }

    /// the program does all that is its in order, and a port is run when the program looks at it.
    /// the rest of each follows at the end
    #[inline(never)]
    pub(super) fn run_program<const SHARED: bool, const FEW: bool, I, R, A>(
        &mut self,
        inbox: &mut InboxOf<H, S, I>,
        out: &mut OutboxOf<H, S, R, A>,
    ) -> Time {
        let Switch {
            data_plane,
            timers,
            parts,
        } = self;
        let until = inbox.until();
        inbox.sort();
        inbox.set_groups(data_plane.hardware.ports.len() + 1);
        let mut is_joined = false;
        while !out.has_violation() && !is_joined {
            let (message, timer) = (inbox.next_message(), timers.next());
            let now = message.min(timer);
            if now > until {
                break;
            }
            // at one time messages come before what ports send, and timers after
            let is_message = now == message;
            let mut run = Independent::<SHARED, FEW, H, S, I, R, A> {
                now,
                until: now.as_ps() - u64::from(is_message),
                arrived: None,
                inbox,
                timers,
                departures: &mut parts[0].departures,
                out,
                is_joined: false,
            };
            if !is_message {
                run.out.count_event(now);
                if let Some(timer) = run.timers.pop() {
                    data_plane.timer(now, timer, &mut run);
                }
            } else if let Some(key) = run.inbox.next_key() {
                run.receive(key, data_plane);
            }
            is_joined = run.is_joined;
        }
        if is_joined {
            return self.run_in_order(inbox, out);
        }
        let hardware = &mut data_plane.hardware;
        let next = parts[0].run_all::<SHARED, H, S, I, R, A>(hardware, inbox, out);
        hardware.settle::<SHARED>();
        next.min(timers.next())
    }
}

impl Part {
    /// runs each port to the end of the visit, with what is in its group. returns when the first is
    /// due after that
    #[inline(always)]
    pub(super) fn run_all<const SHARED: bool, H, S: Program<H>, I, R, A>(
        &mut self,
        hardware: &mut Hardware<H, S>,
        inbox: &mut InboxOf<H, S, I>,
        out: &mut OutboxOf<H, S, R, A>,
    ) -> Time {
        let Part {
            departures, others, ..
        } = self;
        let until = inbox.until();
        hardware.prefetch(inbox.count());
        let mut next = departures.run_without_messages(inbox, |port, none| {
            hardware.run_port::<SHARED, R, A>(port, none, until, out)
        });
        while let Some((port, mut arrivals)) = inbox.next_group() {
            if port as usize == hardware.ports.len() {
                hardware.drop_undeliverable(&mut arrivals, out);
                continue;
            }
            if others.as_ref().is_some_and(|others| others.contains(port)) {
                for mut delivery in arrivals.in_order().iter() {
                    match &mut delivery.message {
                        // this leaves at the port, and what follows has come in there
                        Frame::Packet(packet) => {
                            packet.stays();
                            out.pass_on(&delivery);
                        }
                        Frame::Control(Control::LinkSpeed { per_8_bytes }) => {
                            hardware.ports[port as usize].set_inbound_speed(*per_8_bytes);
                        }
                        Frame::Control(control) => {
                            unreachable!("{control:?} without a buffer or a circuit")
                        }
                    }
                }
                continue;
            }
            let due = hardware.run_port::<SHARED, R, A>(port, &mut arrivals, until, out);
            departures.set(port, due);
            next = next.min(due);
        }
        next
    }
}

impl<H, S: Program<H>> Hardware<H, S> {
    /// for fewer packets `Port::run_uncongested` takes longer than one call for each
    const LEAST: usize = if S::EVENTS.has_egress() { BATCH } else { 2 };

    /// gives each packet to the group of the port that it leaves at
    #[inline(always)]
    pub fn group<I>(&mut self, inbox: &mut InboxOf<H, S, I>) {
        let count = self.ports.len() as u32;
        // a packet that goes no further is of no port, and what is no packet is about the port
        // it comes in at
        inbox.group_by(
            count as usize + 1,
            #[inline(always)]
            |from, frame, notes| {
                let nowhere = (count, 0, 0);
                let (group, kind, size) = match frame {
                    Frame::Packet(packet) => match packet.goes_on() {
                        true => {
                            let ends = (packet.src(), packet.dst());
                            let port = self.routes.after(ends, packet.entropy_mut(), || {
                                &mut self.turns[from.edge().0 as usize]
                            });
                            match port {
                                Some(port) if port < count => {
                                    (port, packet.class().into(), packet.bytes())
                                }
                                _ => {
                                    packet.stays();
                                    nowhere
                                }
                            }
                        }
                        false => nowhere,
                    },
                    Frame::Control(Control::Credits(update, counts)) => {
                        match (*update, &self.credits) {
                            (CreditUpdate::Freed, Some(credits)) => {
                                credits.keep(from, *counts, notes);
                            }
                            (update, _) => {
                                self.credits(from.time(), from.edge(), (update, *counts));
                            }
                        }
                        return None;
                    }
                    Frame::Control(_) => (from.edge().0, NO_PACKET, 0),
                };
                Some(Bucket { group, kind, size })
            },
        );
    }

    /// all that a port does up to the end of the visit, with what comes in for it. returns when it
    /// is due after that
    #[inline(always)]
    fn run_port<const SHARED: bool, R, A>(
        &mut self,
        port: u32,
        arrivals: &mut Group<Frame<S::Shim>>,
        until: Time,
        out: &mut OutboxOf<H, S, R, A>,
    ) -> Time {
        let at = &mut self.ports[port as usize];
        let is_simple = at.is_plain() || at.takes_turns();
        if is_simple && arrivals.len() >= Self::LEAST {
            let before = at.queue_length();
            let handler = &mut Egress::<H, S>(&mut self.registers[port as usize], 0);
            let is_done = match &mut self.buffer {
                Some(shared) if SHARED && shared.takes_notes() => {
                    let arrivals = &*arrivals;
                    shared.rose(arrivals.size());
                    let changes = &mut Changes {
                        shared,
                        port,
                        arrivals,
                    };
                    at.run_uncongested(arrivals, until, out, handler, changes)
                }
                shared => {
                    let is_done = at.run_uncongested(arrivals, until, out, handler, &mut ());
                    if SHARED
                        && is_done
                        && let Some(shared) = shared
                    {
                        shared.count_all((port, at), (before, at.queue_length()), arrivals);
                    }
                    is_done
                }
            };
            if is_done {
                return at.due();
            }
        }
        self.run_port_to::<SHARED, R, A>(port, &mut arrivals.in_order(), until.as_ps(), out)
    }

    /// what comes in for a port, and what it sends up to `until`, in ps
    #[inline(always)]
    fn run_port_to<const SHARED: bool, R, A>(
        &mut self,
        port: u32,
        arrivals: &mut SortedGroup<Frame<S::Shim>>,
        until: u64,
        out: &mut OutboxOf<H, S, R, A>,
    ) -> Time {
        let at = &mut self.ports[port as usize];
        let run = PortRun::<SHARED, H, S, R, A> {
            wire: PortWire {
                port,
                credited: 0,
                registers: &mut self.registers[port as usize],
                most: at.queue_length(),
                shared: self.buffer.as_deref_mut().filter(|_| SHARED),
                out,
            },
            at,
        };
        run.run(arrivals, until, &mut self.scratch)
    }
}

/// that of a program, with the registers of the port and the classes that have credits, a bit each
pub(super) struct Egress<'a, H, S: Program<H>>(pub &'a mut S::Registers, pub u32);

impl<H, S: Program<H>> EgressHandler<S::Shim, HeadersOf<H, S>> for Egress<'_, H, S> {
    const IS_EMPTY: bool = !S::EVENTS.has_egress();

    #[inline(always)]
    fn apply(
        &mut self,
        metadata: EgressMetadata,
        queue_length: impl FnMut() -> u64,
        (packet, headers): (&mut Fields<S::Shim>, Slot),
        store: &mut Store<HeadersOf<H, S>>,
    ) {
        if S::EVENTS.has_egress() {
            let hop = &mut EgressHop {
                metadata,
                queue_length,
                packet,
                headers,
                store,
            };
            hop.run::<S>(self.0, self.1);
        }
    }
}

/// an event of the program, while the ports are run by themselves
struct Independent<'a, 'i, const SHARED: bool, const FEW: bool, H, S: Program<H>, I, R, A> {
    now: Time,
    /// a port that the program looks at has sent all that was due by then, in ps
    until: u64,
    /// the packet that has come in, while the program has done nothing with it
    arrived: Option<(Key, Slot)>,
    inbox: &'a mut InboxOf<'i, H, S, I>,
    timers: &'a mut TimersOf<H, S>,
    departures: &'a mut DuePorts,
    out: &'a mut OutboxOf<H, S, R, A>,
    /// all ports are up to the event. what follows is in order
    is_joined: bool,
}

impl<const SHARED: bool, const FEW: bool, H, S: Program<H>, I, R, A>
    Independent<'_, '_, SHARED, FEW, H, S, I, R, A>
{
    /// a packet leaves at an idle port. a function for itself, as the loop of a busy switch needs
    /// all registers
    #[inline(never)]
    fn pass(&mut self, hardware: &mut Hardware<H, S>, port: u32, packet: Descriptor<S::Shim>) {
        // one that waits for its shaper goes first if that lets it
        self.catch_up(hardware, port);
        hardware.enqueue(self.now, (port, u64::MAX), packet, self);
    }

    /// `port` has something to do before the event
    #[inline(never)]
    fn run_behind(&mut self, hardware: &mut Hardware<H, S>, port: u32) {
        let mut arrivals = self.inbox.group(port);
        let arrivals = &mut arrivals.in_order();
        let due = hardware.run_port_to::<SHARED, R, A>(port, arrivals, self.until, self.out);
        self.inbox.clear_group();
        self.departures.set(port, due);
    }

    /// a message that has come to the switch
    #[inline(always)]
    fn receive(&mut self, key: Key, data_plane: &mut DataPlane<H, S>) {
        let (from, headers, frame) = self.inbox.message_at(key.place());
        match (frame, headers) {
            (Frame::Packet(packet), Some(headers)) => {
                // the copy first: a load right after a store to a part of it takes long
                let mut fields = *packet;
                if fields.goes_on() {
                    self.arrived = Some((key, headers));
                    let packet = Descriptor {
                        fields,
                        headers,
                        from: (from.0, fields.class()),
                    };
                    return data_plane.handle(self.now, packet, self);
                }
                self.free(headers);
                self.lost(self.now, || undeliverable(&fields));
            }
            (Frame::Control(Control::Pause { .. }), _) => {
                let bucket = Bucket {
                    group: from.0,
                    kind: NO_PACKET,
                    size: 0,
                };
                self.inbox.assign(key, bucket);
            }
            _ => {
                let delivery = self.inbox.delivery(key);
                data_plane.receive_control(&delivery, self);
            }
        }
    }
}

impl<const SHARED: bool, const FEW: bool, H, S: Program<H>, I, R, A> Execution<H, S>
    for Independent<'_, '_, SHARED, FEW, H, S, I, R, A>
{
    #[inline(always)]
    fn headers(&mut self) -> &mut Store<HeadersOf<H, S>> {
        &mut self.out.bodies
    }

    fn lost_at(&mut self, (now, lane): (Time, u32), loss: impl Fn() -> Loss) {
        self.out.record(now, lane, || Record::Loss(loss()));
    }

    fn timer(&mut self, delay: Duration, timer: Timer<S::Timer>) {
        Effects::new(self.now, self.timers, self.out).timer(delay, timer);
    }

    fn record(&mut self, record: impl Fn() -> S::Record) {
        Effects::new(self.now, self.timers, self.out).record(|| Record::Program(record()));
    }

    #[inline(always)]
    fn catch_up(&mut self, hardware: &mut Hardware<H, S>, port: u32) {
        let has_arrivals = self.inbox.has_messages(port);
        if has_arrivals || self.departures.due(port).as_ps() <= self.until {
            self.run_behind(hardware, port);
        }
    }

    fn join(&mut self, hardware: &mut Hardware<H, S>) {
        if self.is_joined {
            return;
        }
        for port in 0..hardware.ports.len() as u32 {
            self.catch_up(hardware, port);
        }
        hardware.settle::<SHARED>();
        self.is_joined = true;
    }

    /// the buffer counts what the switch itself sends in order alone
    #[inline(always)]
    fn prepare(&mut self, hardware: &mut Hardware<H, S>, port: u32) {
        match SHARED {
            true => self.join(hardware),
            false => {
                self.catch_up(hardware, port);
                // a port does not say that it has less to send
                self.departures.set(port, Time::ZERO);
            }
        }
    }

    /// it stays where it came in, unless it can leave at once
    #[inline(always)]
    fn defer(
        &mut self,
        hardware: &mut Hardware<H, S>,
        port: u32,
        packet: Descriptor<S::Shim>,
    ) -> Option<Descriptor<S::Shim>> {
        if FEW && !self.inbox.has_messages(port) && hardware.ports[port as usize].is_idle(self.now)
        {
            self.pass(hardware, port, packet);
            return None;
        }
        let arrived = self.arrived.filter(|_| !self.is_joined);
        let Some((key, _)) = arrived.filter(|(_, headers)| *headers == packet.headers) else {
            return Some(packet);
        };
        let (_, _, frame) = self.inbox.message_at(key.place());
        let as_it_came = |fields: &Fields<_>| {
            (fields.class(), fields.bytes()) == (packet.class(), packet.bytes())
        };
        // PFC counts it for the class it came in with, and the bound on the buffer has its bytes
        if SHARED && !matches!(frame, Frame::Packet(fields) if as_it_came(fields)) {
            return Some(packet);
        }
        *frame = Frame::Packet(packet.fields);
        self.arrived = None;
        let bucket = Bucket {
            group: port,
            kind: packet.class().into(),
            size: packet.bytes(),
        };
        self.inbox.assign(key, bucket);
        None
    }
}

impl<const SHARED: bool, const FEW: bool, H, S: Program<H>, I, R, A> Wire
    for Independent<'_, '_, SHARED, FEW, H, S, I, R, A>
{
    type Shim = S::Shim;

    fn send(
        &mut self,
        times: (Time, Duration),
        edge: OutEdge,
        frame: &Frame<S::Shim>,
        headers: Option<Slot>,
    ) {
        self.out.send(times, edge, frame, headers);
    }

    #[inline(always)]
    fn due(&mut self, at: Time, port: u32) {
        self.departures.set(port, at);
    }

    fn lost(&mut self, now: Time, loss: impl Fn() -> Loss) {
        self.lost_at((now, 0), loss);
    }

    #[inline(always)]
    fn free(&mut self, headers: Slot) {
        self.out.bodies.take(headers);
    }
}

/// a port that is run by itself. `SHARED`: it counts what it holds in a buffer
struct PortRun<'a, const SHARED: bool, H, S: Program<H>, R, A> {
    at: &'a mut Port<S::Shim>,
    wire: PortWire<'a, SHARED, H, S, R, A>,
}

/// what such a port needs
pub(super) struct PortWire<'a, const SHARED: bool, H, S: Program<H>, R, A> {
    pub port: u32,
    /// as in `Egress`
    credited: u32,
    registers: &'a mut S::Registers,
    shared: Option<&'a mut Shared>,
    /// bytes that the queues of the port held in this visit
    most: u64,
    out: &'a mut OutboxOf<H, S, R, A>,
}

impl<const SHARED: bool, H, S: Program<H>, R, A> PortRun<'_, SHARED, H, S, R, A> {
    /// takes all that comes in, and sends all that is due up to `until`. returns when the port is
    /// due after that
    #[inline(never)]
    fn run(
        mut self,
        arrivals: &mut SortedGroup<Frame<S::Shim>>,
        until: u64,
        scratch: &mut Scratch,
    ) -> Time {
        let are_many = arrivals.len() >= BATCH && self.at.is_plain();
        let before = self.wire.most;
        let mut next = 0;
        loop {
            if are_many {
                next = (self.at).run_batch(arrivals, next, until, scratch, &mut self.wire);
            }
            let Some(delivery) = arrivals.delivery(next) else {
                break;
            };
            self.send_until(delivery.time.as_ps());
            self.receive(&delivery, arrivals.rank(next).into());
            next += 1;
        }
        self.send_until(until.saturating_add(1));
        if SHARED && let Some(shared) = &mut self.wire.shared {
            shared.rose(self.wire.most - before);
        }
        self.at.due()
    }

    /// sends all that is due before `end`, in ps
    #[inline(always)]
    fn send_until(&mut self, end: u64) {
        loop {
            let due = self.at.due();
            if due.as_ps() >= end {
                return;
            }
            let before = self.at.queue_length();
            self.at.tx_done(due, &mut self.wire);
            self.count_sent((due, SENT | u64::from(self.wire.port)), before);
        }
    }

    /// `rank`: `Group::rank`
    #[inline(always)]
    fn receive(&mut self, delivery: &Delivery<Frame<S::Shim>>, rank: u64) {
        let (now, from) = (delivery.time, delivery.from.0);
        let (at, wire) = (&mut *self.at, &mut self.wire);
        let before = at.queue_length();
        match (&delivery.message, delivery.body) {
            (Frame::Packet(packet), Some(headers)) => {
                let mut packet = *packet;
                if at.is_lost_on_its_way(now, &packet, headers, wire) {
                    return;
                }
                let (class, bytes) = (packet.class(), packet.bytes());
                let packet = (&mut packet, headers);
                let admission = at.admit(now, class, packet, |_, _| u64::MAX, wire);
                let after = at.queue_length();
                if SHARED
                    && after != before
                    && let Some(shared) = &mut wire.shared
                {
                    let slot = match admission == Admission::Accepted && after > before {
                        true => shared.holds((from, class), (wire.port, class), bytes),
                        false => NOWHERE,
                    };
                    shared.count((now, rank), slot, after as i64 - before as i64);
                    wire.most = wire.most.max(after);
                }
            }
            (&Frame::Control(Control::Pause { class, paused }), _) => {
                at.pause(now, HeldBy::FarEnd, (class, paused), wire);
                self.count_sent((now, rank), before);
            }
            (&Frame::Control(Control::LinkSpeed { per_8_bytes }), _) => {
                at.set_inbound_speed(per_8_bytes);
            }
            (&Frame::Control(Control::LossOfSignal { until, packets }), _) => {
                let until = until.into();
                at.link_down(now, Outage::Disabled { until, packets }, wire);
            }
            (_, Some(headers)) => wire.free(headers),
            (_, None) => {}
        }
    }

    /// the queues held `before` bytes. a packet may have left them since
    #[inline(always)]
    fn count_sent(&mut self, when: (Time, u64), before: u64) {
        let after = self.at.queue_length();
        if SHARED
            && after < before
            && let Some(shared) = &mut self.wire.shared
        {
            let class = self.at.last_class();
            let left = shared.lets_go(self.wire.port, class);
            let slot = left.map_or(NOWHERE, |(slot, _)| slot);
            shared.count(when, slot, after as i64 - before as i64);
        }
    }
}

impl<'a, H, S: Program<H>, R, A> PortWire<'a, false, H, S, R, A> {
    pub fn new(
        (port, credited): (u32, u32),
        registers: &'a mut S::Registers,
        out: &'a mut OutboxOf<H, S, R, A>,
    ) -> PortWire<'a, false, H, S, R, A> {
        PortWire {
            port,
            credited,
            registers,
            shared: None,
            most: 0,
            out,
        }
    }
}

impl<const SHARED: bool, H, S: Program<H>, R, A> Wire for PortWire<'_, SHARED, H, S, R, A> {
    type Shim = S::Shim;
    const EGRESS: bool = S::EVENTS.has_egress();
    const SHARES: bool = SHARED;

    #[inline(always)]
    fn send(
        &mut self,
        times: (Time, Duration),
        edge: OutEdge,
        frame: &Frame<S::Shim>,
        headers: Option<Slot>,
    ) {
        self.out.send(times, edge, frame, headers);
    }

    #[inline(always)]
    fn lost(&mut self, now: Time, loss: impl Fn() -> Loss) {
        (self.out).record(now, 1 + self.port, || Record::Loss(loss()));
    }

    #[inline(always)]
    fn free(&mut self, headers: Slot) {
        self.out.bodies.take(headers);
    }

    #[inline(always)]
    fn waits(
        &mut self,
        (now, rank): (Time, u32),
        (from, class): (InEdge, u8),
        (before, after): (u64, u64),
    ) {
        if SHARED && let Some(shared) = &mut self.shared {
            let bytes = (after - before) as u32;
            let slot = shared.holds((from.0, class), (self.port, class), bytes);
            shared.count((now, rank.into()), slot, bytes.into());
            self.most = self.most.max(after);
        }
    }

    #[inline(always)]
    fn leaves(&mut self, now: Time, class: u8, (before, after): (u64, u64)) {
        if SHARED && let Some(shared) = &mut self.shared {
            let left = shared.lets_go(self.port, class);
            let slot = left.map_or(NOWHERE, |(slot, _)| slot);
            let when = (now, SENT | u64::from(self.port));
            shared.count(when, slot, after as i64 - before as i64);
        }
    }

    #[inline(always)]
    fn egress(
        &mut self,
        metadata: EgressMetadata,
        queue_length: impl FnMut() -> u64,
        packet: &mut Fields<S::Shim>,
        headers: Slot,
    ) {
        let store = &mut self.out.bodies;
        Egress::<H, S>(self.registers, self.credited).apply(
            metadata,
            queue_length,
            (packet, headers),
            store,
        );
    }
}
