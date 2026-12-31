//! all of a switch but its program: ports, routes, and the buffer that queues share

use super::asic::Execution;
use super::{InboxOf, OutboxOf, undeliverable};
use crate::kernel::{Duration, Group, OutEdge, Slot, Time};
use crate::model::buffer::Shared;
use crate::model::cbfc::{CreditCounts, CreditUpdate, Credits, PortsOf};
use crate::model::directory::{DeviceId, Directory};
use crate::model::loss::PacketLoss;
use crate::model::packet::{Address, Control, Descriptor, Fields, Frame, SwitchId};
use crate::model::port::{Admission, HeldBy, Outage, Port, Scratch};
use crate::model::port_set::PortSet;
use crate::model::program::{EgressHop, EgressMetadata, Program};
use crate::model::random::Random;
use crate::model::routes::Routes;
use crate::model::{Loss, Record, Wire};
use std::marker::PhantomData;
use std::sync::Arc;

/// what a switch is made of, with its number
pub(in crate::model) struct Specification<Shim> {
    pub number: u32,
    pub ports: Vec<Port<Shim>>,
    pub routes: Routes,
    pub buffer: Option<Box<Shared>>,
    pub credits: Option<Box<Credits>>,
    pub random: Random,
    pub turns: Box<[u16]>,
    /// the ports of the first part, if it has two
    pub up: Option<PortSet>,
    pub directory: Arc<Directory>,
}

#[derive(Clone)]
pub(super) struct Hardware<H, S: Program<H>> {
    pub number: u32,
    pub ports: Vec<Port<S::Shim>>,
    /// of the program, by port
    pub registers: Vec<S::Registers>,
    pub routes: Routes,
    /// by link that packets come in over, the last pick under `Multipath::RoundRobin`. then
    /// that for packets of the switch itself
    pub turns: Box<[u16]>,
    /// ports of this switch by number, for a packet whose destination attaches here
    pub local_ports: Vec<u32>,
    /// of a port, kept for its memory
    pub scratch: Scratch,
    pub buffer: Option<Box<Shared>>,
    pub credits: Option<Box<Credits>>,
    /// the classes with credits, a bit each
    pub credited: u32,
    /// a port leads to an optical circuit switch
    pub on_circuits: bool,
    /// per port: the program asked for `port_idle`
    pub notify: Vec<bool>,
    /// port and class of packets that have left their queues, for `Program::dequeued`
    pub dequeued: Vec<(u32, u8)>,
    /// per port, bit `c`: the program has paused class `c` at the far end. empty until it does
    paused: Vec<u32>,
    /// ports with an outage or a fault
    pub impaired: Vec<u32>,
    pub random: Random,
    /// for messages
    pub directory: Arc<Directory>,
    header: PhantomData<fn() -> H>,
}

/// what a port of a switch needs as it sends: the program's registers, and what is around it
pub(super) struct EgressPort<'a, H, S: Program<H>, E> {
    port: u32,
    registers: &'a mut [S::Registers],
    dequeued: &'a mut Vec<(u32, u8)>,
    credited: u32,
    out: &'a mut E,
}

impl<H, S: Program<H>> Hardware<H, S> {
    pub fn new(program: &S, specification: Specification<S::Shim>) -> Hardware<H, S> {
        let Specification {
            number,
            ports,
            routes,
            buffer,
            credits,
            random,
            turns,
            up: _,
            directory,
        } = specification;
        assert!(
            Port::are_numbered(ports.iter()),
            "port n of a switch has number n"
        );
        let all = 0..ports.len() as u32;
        let registers = |port| program.registers(SwitchId(number), port);
        Hardware {
            number,
            registers: all.clone().map(registers).collect(),
            local_ports: all.collect(),
            scratch: Scratch::default(),
            on_circuits: ports.iter().any(Port::is_on_circuits),
            notify: vec![false; ports.len()],
            dequeued: Vec::new(),
            paused: Vec::new(),
            impaired: Vec::new(),
            ports,
            routes,
            turns,
            buffer,
            credited: credits.as_ref().map_or(0, |credits| credits.classes()),
            credits,
            random,
            directory,
            header: PhantomData,
        }
    }

    /// whether no port has an effect on another in this visit. if they share a buffer, a bound
    /// on what it holds has to show that no threshold is reached
    #[inline(always)]
    pub fn leaves_ports_apart<I>(&mut self, inbox: &InboxOf<H, S, I>) -> bool {
        let Some(shared) = &mut self.buffer else {
            return true;
        };
        let credits = self.credits.as_ref();
        if credits.is_some_and(|credits| credits.may_synchronize(inbox.until())) {
            return false;
        }
        let mut bytes = 0;
        let credited = shared.credited();
        for delivery in inbox.messages() {
            match &delivery.message {
                Frame::Packet(packet) => {
                    if credited == 0 || credited >> packet.class() & 1 == 0 {
                        bytes += u64::from(packet.bytes());
                    }
                    shared.longest = shared.longest.max(packet.bytes());
                }
                Frame::Control(
                    Control::Pause { .. }
                    | Control::Credits(CreditUpdate::Freed, _)
                    | Control::LinkSpeed { .. },
                ) => {}
                // a port that drops all it has queued gives that back in order alone
                Frame::Control(
                    Control::LossOfSignal { .. } | Control::Credits(..) | Control::Connect(_),
                ) => return false,
            }
        }
        shared.leaves_ports_apart(bytes)
    }

    /// the program is told as a circuit of a port goes down or comes up
    #[inline(always)]
    pub fn hears_of_circuits(&self) -> bool {
        S::EVENTS.has_link_changed() && self.on_circuits
    }

    /// whether something is among those that have come of which the program hears without `ingress`:
    /// a message for the switch itself, or a loss of signal. a message that `group` finds no port
    /// for counts as well
    pub fn has_news<I>(&self, inbox: &InboxOf<H, S, I>) -> bool {
        let goes_on = |to: Address| !self.routes.next_hops(to.switch()).is_empty();
        inbox.messages().any(|delivery| match &delivery.message {
            Frame::Packet(packet) => {
                packet.is_message() && (self.is_local(packet.dst()) || !goes_on(packet.dst()))
            }
            Frame::Control(control) => matches!(control, Control::LossOfSignal { .. }),
        })
    }

    /// a packet to `dst` goes no further
    #[inline(always)]
    pub fn is_local(&self, dst: Address) -> bool {
        dst.is_link_local() || dst == Address::of(SwitchId(self.number))
    }

    /// reads something of all that the ports are going to need. in a large network that is out of
    /// the cache, and comes from memory all at once if a visit asks for all before it needs the
    /// first
    #[inline(never)]
    pub fn prefetch(&self) {
        let queued: u64 = self.ports.iter().map(Port::queue_length).sum();
        let waits = self.ports.iter().filter(|port| port.queue_length() > 0);
        std::hint::black_box((queued, waits.map(Port::prefetch).sum::<u64>()));
    }

    /// packets that no port gets: without a route, or with a TTL that is used up
    pub fn drop_undeliverable<R, A>(
        &mut self,
        arrivals: &mut Group<Frame<S::Shim>>,
        out: &mut OutboxOf<H, S, R, A>,
    ) {
        for delivery in arrivals.in_order().iter() {
            if let Some(headers) = delivery.body {
                out.bodies.take(headers);
            }
            if let Frame::Packet(packet) = &delivery.message {
                out.record(delivery.time, 0, || Record::Loss(undeliverable(packet)));
            }
        }
    }

    /// whether the frame is a packet that leaves at one of `ports`
    pub fn leaves_at(&self, ports: &PortSet, frame: &Frame<S::Shim>, from: u32) -> bool {
        let Frame::Packet(mut packet) = *frame else {
            return false;
        };
        if !packet.goes_on() {
            return false;
        }
        let mut turn = self.turns[from as usize];
        let ends = (packet.src(), packet.dst());
        let port = (self.routes).after(ends, packet.entropy_mut(), || &mut turn);
        port.is_some_and(|port| (port as usize) < self.ports.len() && ports.contains(port))
    }

    /// the port a packet that came in at port `from` leaves at
    #[inline(always)]
    pub fn route(&mut self, from: u32, ends: (Address, Address), entropy: &mut u32) -> Option<u32> {
        let turns = &mut self.turns;
        let port = self.routes.after(ends, entropy, || {
            let own = turns.len() - 1;
            &mut turns[(from as usize).min(own)]
        });
        match port.filter(|port| (*port as usize) < self.ports.len()) {
            None => self.routes.to_other(ends, *entropy, &self.directory),
            port => port,
        }
    }

    /// where a device attaches
    pub fn attachment(&self, device: DeviceId) -> Option<Address> {
        self.directory.attachment(SwitchId(self.number), device)
    }

    fn egress_port<'a, E>(
        (registers, dequeued): (&'a mut [S::Registers], &'a mut Vec<(u32, u8)>),
        (port, credited): (u32, u32),
        out: &'a mut E,
    ) -> EgressPort<'a, H, S, E> {
        EgressPort {
            port,
            registers,
            dequeued,
            credited,
            out,
        }
    }

    /// queues a packet at port `to`, if its queue then holds `threshold` bytes at most
    #[inline(always)]
    pub fn enqueue(
        &mut self,
        now: Time,
        (to, threshold): (u32, u64),
        Descriptor {
            fields: mut packet,
            headers,
            from,
        }: Descriptor<S::Shim>,
        out: &mut impl Execution<H, S>,
    ) -> Admission {
        let port = &mut self.ports[to as usize];
        let registers = (&mut self.registers[..], &mut self.dequeued);
        let wire = &mut Hardware::<H, S>::egress_port(registers, (to, self.credited), out);
        let (class, bytes) = (packet.class(), packet.bytes());
        // not of the class that a trimmed packet is queued in
        let within = |of| if of == class { threshold } else { u64::MAX };
        let packet = (&mut packet, headers);
        let Some(shared) = &mut self.buffer else {
            return port.admit(now, class, packet, |of, _| within(of), wire);
        };
        let before = port.queue_length();
        shared.longest = shared.longest.max(bytes);
        let limit = |class, held| shared.limit(class, held).min(within(class));
        let mut credits = self.credits.as_mut();
        let own = credits
            .as_mut()
            .map(|credits| credits.before_packet(now, to, port, packet.0));
        let admission = port.admit(now, class, packet, limit, wire);
        let after = port.queue_length();
        if let Some((credits, own)) = credits.zip(own) {
            credits.after(now, to, port, own);
            if after > before {
                credits.queues(to, class);
            }
        }
        shared.changed(class, before, after);
        if admission == Admission::Accepted
            && after > before
            && shared.stored(from, (to, class), bytes)
        {
            self.pause_by_pfc(now, from, true, out);
        }
        admission
    }

    /// PFC pauses a class at the far end of a port, or lets it go on. the program may have
    /// paused it too: the far end hears of the first pause to begin and of the last to end
    #[cold]
    fn pause_by_pfc(
        &mut self,
        now: Time,
        (port, class): (u32, u8),
        paused: bool,
        out: &mut impl Execution<H, S>,
    ) {
        let programs = self.paused.get(port as usize).copied().unwrap_or(0);
        if programs >> class & 1 == 0 {
            let pause = Control::Pause { class, paused };
            self.ports[port as usize].control(now, pause, None, out);
        }
    }

    /// the same for the program
    #[cold]
    pub fn pause_by_program(
        &mut self,
        now: Time,
        (port, class): (u32, u8),
        paused: bool,
        out: &mut impl Execution<H, S>,
    ) {
        self.paused.resize(self.ports.len(), 0);
        let programs = &mut self.paused[port as usize];
        *programs = *programs & !(1 << class) | u32::from(paused) << class;
        let shared = self.buffer.as_ref();
        if !shared.is_some_and(|shared| shared.pauses(port, class)) {
            let pause = Control::Pause { class, paused };
            self.ports[port as usize].control(now, pause, None, out);
        }
    }

    #[inline(always)]
    pub fn tx_done(&mut self, now: Time, port: u32, out: &mut impl Execution<H, S>) -> bool {
        self.dequeue(now, port, out, |port, wire| port.tx_done(now, wire))
    }

    /// a class of `port` is paused, or goes on
    pub fn pause(
        &mut self,
        now: Time,
        (port, by): (u32, HeldBy),
        pause: (u8, bool),
        out: &mut impl Execution<H, S>,
    ) {
        self.dequeue(now, port, out, |port, wire| {
            port.pause(now, by, pause, wire)
        });
        if self.notify[port as usize] {
            self.ports[port as usize].call_back(now, out);
        }
    }

    /// `next` may send one packet of `port`: what it held of the shared buffer is free
    #[inline(always)]
    fn dequeue<E: Execution<H, S>, R>(
        &mut self,
        now: Time,
        port: u32,
        out: &mut E,
        next: impl FnOnce(&mut Port<S::Shim>, &mut EgressPort<H, S, E>) -> R,
    ) -> R {
        let at = &mut self.ports[port as usize];
        let registers = (&mut self.registers[..], &mut self.dequeued);
        let wire = &mut Hardware::<H, S>::egress_port(registers, (port, self.credited), out);
        let Some(shared) = &mut self.buffer else {
            return next(at, wire);
        };
        let before = at.queue_length();
        let mut credits = self.credits.as_mut();
        let own = credits
            .as_mut()
            .map(|credits| credits.before(now, port, at));
        let done = next(at, wire);
        let after = at.queue_length();
        let class = at.last_class();
        if let Some((credits, own)) = credits.zip(own) {
            credits.after(now, port, at, own);
            if after < before {
                credits.unqueues(now, port, class);
            }
        }
        if after < before {
            shared.changed(class, before, after);
            if let Some(from) = shared.released(port, class) {
                self.pause_by_pfc(now, from, false, out);
            }
        }
        done
    }

    /// a packet has come in at port `from`
    pub fn arrives(&mut self, from: u32, (class, bytes): (u8, u32)) {
        if let Some(credits) = &mut self.credits {
            credits.arrives(from, class, bytes);
        }
    }

    /// that packet is handled: unless it is queued it has left the buffer
    pub fn passes(&mut self, now: Time) {
        if let Some(credits) = &mut self.credits {
            credits.passes(now);
        }
    }

    /// `Credits::tell`
    #[inline(always)]
    pub fn tell<R, A>(&mut self, until: Time, out: &mut OutboxOf<H, S, R, A>) -> Time {
        let credits = self.credits.as_mut();
        credits.map_or(Time::MAX, |credits| credits.tell(until, out))
    }

    /// when a CC_Update leaves
    #[inline(always)]
    pub fn cc_update(&self) -> Time {
        let credits = self.credits.as_ref();
        credits.map_or(Time::MAX, |credits| credits.cc_update())
    }

    /// `Credits::synchronize`
    #[cold]
    pub fn synchronize(&mut self, now: Time, out: &mut impl Wire<Shim = S::Shim>) {
        if let Some(credits) = &mut self.credits {
            credits.synchronize(now, &mut self.ports, out);
        }
    }

    /// a CF_Update has come to `port`. whether the port may send
    pub fn returned(
        &mut self,
        now: Time,
        port: u32,
        counts: CreditCounts,
        out: &mut impl Execution<H, S>,
    ) -> bool {
        let at = &mut self.ports[port as usize];
        let credits = self.credits.as_mut();
        credits.is_some_and(|credits| credits.returned(port, at, counts))
            && self.dequeue(now, port, out, |port, wire| port.resume(now, wire))
    }

    /// a CC_Update has come in at port `from`
    pub fn synchronized(&mut self, now: Time, from: u32, counts: CreditCounts) {
        if let Some(credits) = &mut self.credits {
            credits.synchronized(now, from, counts);
        }
    }

    pub fn begin_loss(&mut self, port: u32, until: Time, loss: PacketLoss) {
        self.impaired.push(port);
        self.ports[port as usize].begin_loss(until, loss);
        if let Some(credits) = &mut self.credits {
            credits.may_lose = true;
        }
    }

    pub fn begin_cut(&mut self, now: Time, port: u32, until: Time) {
        self.impaired.push(port);
        let at = &mut self.ports[port as usize];
        let Some(credits) = &mut self.credits else {
            return at.begin_cut(now, until);
        };
        let before = credits.before(now, port, at);
        at.begin_cut(now, until);
        credits.after(now, port, at, before);
        credits.may_lose = true;
    }

    /// `Port::recover` of the ports that are impaired, before a visit from `since` on
    #[cold]
    pub fn recover(&mut self, since: Time) {
        let ports = &mut self.ports;
        self.impaired
            .retain(|port| !ports[*port as usize].recover(since));
        if let Some(credits) = &mut self.credits {
            let lossy = || ports.iter().any(Port::loses_packets);
            credits.may_lose = !self.impaired.is_empty() || lossy();
        }
    }

    pub fn link_down(
        &mut self,
        now: Time,
        port: u32,
        outage: Outage,
        out: &mut impl Execution<H, S>,
    ) -> bool {
        self.impaired.push(port);
        if !outage.drops(now) {
            return self.dequeue(now, port, out, |port, wire| {
                port.link_down(now, outage, wire)
            });
        }
        let at = &mut self.ports[port as usize];
        if let Some(shared) = &mut self.buffer {
            for class in 0..at.classes() as u8 {
                shared.changed(class, at.class_queue_length(class), 0);
            }
        }
        if S::EVENTS.has_dequeued() {
            for class in 0..at.classes() as u8 {
                let lost = std::iter::repeat_n((port, class), at.packets(class));
                self.dequeued.extend(lost);
            }
        }
        let registers = (&mut self.registers[..], &mut self.dequeued);
        let wire = &mut Hardware::<H, S>::egress_port(registers, (port, self.credited), out);
        let mut credits = self.credits.as_mut();
        let own = credits
            .as_mut()
            .map(|credits| credits.before(now, port, at));
        let freed = at.link_down(now, outage, wire);
        if let Some((credits, own)) = credits.zip(own) {
            credits.after(now, port, at, own);
            credits.empties(now, port);
        }
        if let Some(shared) = &mut self.buffer {
            let lifted: Vec<_> = std::iter::from_fn(|| shared.emptied(port)).collect();
            for from in lifted {
                self.pause_by_pfc(now, from, false, out);
            }
        }
        freed
    }
}

impl<G: Copy> PortsOf<G> for Vec<Port<G>> {
    #[inline(always)]
    fn port(&mut self, number: u32) -> &mut Port<G> {
        &mut self[number as usize]
    }
}

impl<H, S: Program<H>, E: Execution<H, S>> Wire for EgressPort<'_, H, S, E> {
    type Shim = S::Shim;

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
    fn due(&mut self, at: Time, port: u32) {
        self.out.due(at, port);
    }

    #[inline(always)]
    fn lost(&mut self, now: Time, loss: impl Fn() -> Loss) {
        self.out.lost_at((now, 1 + self.port), loss);
    }

    #[inline(always)]
    fn free(&mut self, headers: Slot) {
        self.out.free(headers);
    }

    #[inline(always)]
    fn egress(
        &mut self,
        metadata: EgressMetadata,
        queue_length: impl FnMut() -> u64,
        packet: &mut Fields<S::Shim>,
        headers: Slot,
    ) {
        if S::EVENTS.has_dequeued() {
            self.dequeued.push((metadata.port, packet.class()));
        }
        if S::EVENTS.has_egress() {
            let registers = &mut self.registers[metadata.port as usize];
            let hop = &mut EgressHop {
                metadata,
                queue_length,
                packet,
                headers,
                store: self.out.headers(),
            };
            hop.run::<S>(registers, self.credited);
        }
    }
}
