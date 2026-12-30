//! forwards a packet toward the switch its destination attaches to.
//! simplified: switch latency is part of the delay of the links into it, so a packet
//! is enqueued the instant it arrives here

use super::buffer::{SENT, Shared};
use super::cbfc::{CreditCounts, CreditUpdate, Credits};
use super::cuts::Cuts;
use super::packet::{Address, Connections, Control, Descriptor, Frame, Headers, Packet, SwitchId};
use super::port::{Admission, Outage, Port, Room};
use super::program::{Asic, HeadersOf, Hop, PacketOf, Program};
use super::random::Random;
use super::routes::Routes;
use super::uplinks::{Ports, has};
use super::{Input, Loss, NO_PORT, Record, Wire};
use crate::kernel::{
    Delivery, Duration, Effects, Group, InEdge, InOrder, Inbox, OutEdge, Outbox, Slot, Sort, Store,
    Time, Timers,
};
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::marker::PhantomData;

/// a switch and the program it runs. what happens at one time comes in the order: inputs,
/// ports that may send by number, timers as they were set, and what comes in by link
#[derive(Clone)]
pub struct Switch<H, S: Program<H> = ()> {
    pipeline: Pipeline<H, S>,
    timers: Timers<Timer<S::Timer>>,
    /// one for each part (`uplinks`)
    sides: [Side; 2],
}

/// what a part of a switch keeps
#[derive(Clone)]
struct Side {
    dues: Dues,
    /// the ports that are not of this part. none: all are
    beyond: Option<Ports>,
    /// of the cables whose packets it hears: those of the other's ports, if there is another part
    cuts: Cuts,
}

/// `S`: of the program
#[derive(Clone)]
enum Timer<S> {
    Credits(u32, CreditUpdate),
    Program(S),
}

/// when ports next send
#[derive(Clone)]
struct Dues {
    /// a bit for each port that may have something to send. and in a visit port by port, for each
    /// of those that is still to be served
    waiting: Box<[u64]>,
    others: Box<[u64]>,
    /// of a visit in order of time: the ports that are due in it, the first on top. time, and
    /// port in the last 32 bits
    due: BinaryHeap<Reverse<u128>>,
    until: Time,
}

/// program and ports
#[derive(Clone)]
struct Pipeline<H, S: Program<H>> {
    program: S,
    chassis: Chassis<H, S>,
}

#[derive(Clone)]
struct Chassis<H, S: Program<H>> {
    number: u32,
    ports: Vec<Port>,
    egress: Vec<S::PortState>,
    routes: Routes,
    /// by link that packets come in over, the last pick under `Multipath::RoundRobin`. then
    /// that for packets of the switch itself
    turns: Box<[u16]>,
    /// ports of this switch by number, for a packet whose destination attaches here
    here: Vec<u32>,
    /// kept for their memory
    room: Room,
    buffer: Option<Box<Shared>>,
    credits: Option<Box<Credits>>,
    /// per port: the program asked for `port_idle`
    notify: Vec<bool>,
    /// port and class of packets that have left their queues, for `Program::dequeued`
    dequeued: Vec<(u32, u8)>,
    /// per port, bit `c`: the program has paused class `c` at the far end. empty until it does
    paused: Vec<u32>,
    random: Random,
    header: PhantomData<fn() -> H>,
}

/// what the parts of a switch have in common during an event
struct Bus<'a, H, S: Program<H>, R, A> {
    effects: EffectsOf<'a, H, S, R, A>,
    dues: &'a mut Dues,
}

// of a node in a network whose hosts have the inputs `I` and the records `R` and `A`
type InboxOf<'a, H, S, I> = Inbox<'a, Frame, Input<I, <S as Program<H>>::Input>>;
type OutboxOf<H, S, R, A> = Outbox<Frame, HeadersOf<H, S>, Record<R, A, <S as Program<H>>::Record>>;
type EffectsOf<'a, H, S, R, A> = Effects<
    'a,
    Frame,
    HeadersOf<H, S>,
    Timer<<S as Program<H>>::Timer>,
    Record<R, A, <S as Program<H>>::Record>,
>;

/// what a switch needs of the node it is part of
trait Out<H, S: Program<H>>: Wire {
    fn headers(&mut self) -> &mut Store<HeadersOf<H, S>>;
    /// `Wire::lost` with a lane for the record
    fn lost_at(&mut self, at: (Time, u32), loss: impl Fn() -> Loss);
    fn program_timer(&mut self, delay: Duration, timer: S::Timer);
    fn program_record(&mut self, record: impl Fn() -> S::Record);
}

impl<H, S: Program<H>, R, A> Out<H, S> for Bus<'_, H, S, R, A> {
    #[inline(always)]
    fn headers(&mut self) -> &mut Store<HeadersOf<H, S>> {
        self.effects.bodies()
    }

    #[inline(always)]
    fn lost_at(&mut self, (now, lane): (Time, u32), loss: impl Fn() -> Loss) {
        (self.effects.outbox()).record(now, lane, || Record::Loss(loss()));
    }

    fn program_timer(&mut self, delay: Duration, timer: S::Timer) {
        self.effects.timer(delay, Timer::Program(timer));
    }

    fn program_record(&mut self, record: impl Fn() -> S::Record) {
        self.effects.record(|| Record::Program(record()));
    }
}

impl<H, S: Program<H>, R, A> Wire for Bus<'_, H, S, R, A> {
    #[inline(always)]
    fn send(
        &mut self,
        times: (Time, Duration),
        edge: OutEdge,
        frame: &Frame,
        headers: Option<Slot>,
    ) {
        self.effects.outbox().send(times, edge, frame, headers);
    }

    #[inline(always)]
    fn due(&mut self, at: Time, port: u32) {
        self.dues.set(at, port);
    }

    fn credit_update(&mut self, delay: Duration, port: u32, update: CreditUpdate) {
        self.effects.timer(delay, Timer::Credits(port, update));
    }

    fn lost(&mut self, now: Time, loss: impl Fn() -> Loss) {
        self.lost_at((now, 0), loss);
    }

    #[inline(always)]
    fn free(&mut self, headers: Slot) {
        self.headers().take(headers);
    }
}

/// why a packet goes no further, which has its TTL as it came
#[cold]
fn astray(packet: &Descriptor) -> Loss {
    let (dst, src) = (packet.dst(), packet.src());
    match packet.ttl() {
        1 => Loss::TtlExceeded { dst, src },
        _ => Loss::Unroutable { dst },
    }
}

/// what a switch is made of, with its number
pub(super) struct Made {
    pub number: u32,
    pub ports: Vec<Port>,
    pub routes: Routes,
    pub buffer: Option<Box<Shared>>,
    pub credits: Option<Box<Credits>>,
    pub random: Random,
    pub turns: Box<[u16]>,
    /// the ports of the first part, if it has two
    pub up: Option<Ports>,
}

/// the switch below its program, for one call
struct Below<'a, H, S: Program<H>, O> {
    now: Time,
    /// the port and class the packet being handled came in with
    from: (u32, u8),
    chassis: &'a mut Chassis<H, S>,
    out: &'a mut O,
}

/// what a port of a switch needs: the outbox, and the program for a packet that leaves
struct Egress<'a, H, S: Program<H>, O> {
    port: u32,
    state: &'a mut [S::PortState],
    dequeued: &'a mut Vec<(u32, u8)>,
    out: &'a mut O,
}

impl<H, S: Program<H>> Switch<H, S> {
    pub(super) fn new(program: S, made: Made) -> Switch<H, S> {
        let Made {
            number,
            ports,
            routes,
            buffer,
            credits,
            random,
            turns,
            up,
        } = made;
        assert!(
            Port::are_numbered(ports.iter()),
            "port n of a switch has number n"
        );
        let egress = |port| program.port_state(SwitchId(number), port);
        let egress = (0..ports.len() as u32).map(egress).collect();
        let side = |beyond| Side {
            dues: Dues {
                waiting: vec![0; ports.len().div_ceil(64)].into(),
                others: vec![0; ports.len().div_ceil(64)].into(),
                due: BinaryHeap::new(),
                until: Time::ZERO,
            },
            beyond,
            cuts: Cuts::default(),
        };
        let down = up
            .as_ref()
            .map(|up| up.iter().map(|ports| !ports).collect());
        let sides = [side(down), side(up)];
        let chassis = Chassis {
            number,
            egress,
            here: (0..ports.len() as u32).collect(),
            room: Room::default(),
            notify: vec![false; ports.len()],
            dequeued: Vec::new(),
            paused: Vec::new(),
            ports,
            routes,
            turns,
            buffer,
            credits,
            random,
            header: PhantomData,
        };
        Switch {
            pipeline: Pipeline { program, chassis },
            timers: Timers::default(),
            sides,
        }
    }

    /// the part that has a port
    pub(super) fn part(&self, port: u32) -> u32 {
        let is_beyond = |ports: &Ports| {
            ports
                .get(port as usize / 64)
                .is_some_and(|_| has(ports, port))
        };
        u32::from(self.sides[0].beyond.as_ref().is_some_and(is_beyond))
    }

    pub fn ports(&self) -> &[Port] {
        &self.pipeline.chassis.ports
    }

    pub fn program(&self) -> &S {
        &self.pipeline.program
    }

    /// credits that `port` has used at the far end of its link, for packets of `class`. none
    /// if that class has no credits
    pub fn credits_used(&self, port: u32, class: u8) -> Option<u32> {
        let credits = self.pipeline.chassis.credits.as_ref()?;
        credits.used(port, class)
    }

    /// whether its shared buffer, if it has one, counts what its ports have queued
    pub(super) fn counts_right(&self) -> bool {
        let Chassis { buffer, ports, .. } = &self.pipeline.chassis;
        buffer.as_ref().is_none_or(|shared| shared.counts(ports))
    }

    /// most bytes its shared buffer has held. none if it has none
    pub fn buffer_peak(&self) -> Option<u64> {
        let buffer = self.pipeline.chassis.buffer.as_ref();
        buffer.map(|shared| shared.peak())
    }

    #[inline(always)]
    pub(super) fn visit<I, R, A>(
        &mut self,
        inbox: &mut InboxOf<H, S, I>,
        out: &mut OutboxOf<H, S, R, A>,
    ) -> Time {
        let cuts = &self.sides[inbox.part() as usize].cuts;
        if !S::STAGES.port_by_port() || !inbox.can_divide() || cuts.matter(inbox.since()) {
            return self.in_order(inbox, out);
        }
        // ports that share nothing need no common order of events
        let Some(shared) = &mut self.pipeline.chassis.buffer else {
            return self.by_port::<false, I, R, A>(inbox, out);
        };
        let mut bytes = 0;
        let mut is_plain = true;
        for delivery in inbox.messages() {
            match &delivery.message {
                Frame::Packet(packet) => {
                    bytes += u64::from(packet.bytes());
                    shared.longest = shared.longest.max(packet.bytes());
                }
                Frame::Control(Control::Pause { .. }) => {}
                // a port that drops all it has queued gives that back in `in_order` alone
                Frame::Control(
                    Control::LossOfSignal { .. } | Control::Credits(..) | Control::Connect(_),
                ) => is_plain = false,
            }
        }
        match is_plain && shared.leaves_ports_apart(bytes) {
            true => self.by_port::<true, I, R, A>(inbox, out),
            false => self.in_order(inbox, out),
        }
    }

    /// does all of one port before the next, whose state is then in the cache once for all
    /// packets that leave there. `SHARED`: they have a buffer in common, which only counts
    #[inline(always)]
    fn by_port<const SHARED: bool, I, R, A>(
        &mut self,
        inbox: &mut InboxOf<H, S, I>,
        out: &mut OutboxOf<H, S, R, A>,
    ) -> Time {
        let until = inbox.until();
        let Side { dues, beyond, .. } = &mut self.sides[inbox.part() as usize];
        let chassis = &mut self.pipeline.chassis;
        let ports = chassis.ports.len() as u32;
        let (routes, turns) = (&chassis.routes, &mut chassis.turns);
        // a packet that goes no further is of no port, and what is no packet is about the port
        // it comes in at
        inbox.divide(ports as usize + 1, |from, frame| {
            let (nowhere, no_packet) = ((ports, 0, 0), (from.edge().0, NO_PACKET, 0));
            let (group, kind, size) = match frame {
                Frame::Packet(packet) => match packet.goes_on() {
                    true => {
                        let (ends, entropy) = ((packet.src(), packet.dst()), packet.entropy());
                        let port =
                            routes.after(ends, entropy, || &mut turns[from.edge().0 as usize]);
                        match port {
                            Some(port) if port < ports => {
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
                Frame::Control(_) => no_packet,
            };
            Sort { group, kind, size }
        });
        dues.others.copy_from_slice(&dues.waiting);
        if inbox.count() >= chassis.ports.len() {
            chassis.touch();
        }
        let mut next = Time::MAX;
        while let Some((port, mut arrivals)) = inbox.next_group() {
            if port == ports {
                chassis.drop_astray(&mut arrivals, out);
                continue;
            }
            let (word, bit) = (port as usize / 64, 1 << (port % 64));
            if beyond.as_ref().is_some_and(|ports| ports[word] & bit != 0) {
                for mut delivery in arrivals.in_order().iter() {
                    if let Frame::Packet(packet) = &mut delivery.message {
                        packet.stays();
                    }
                    out.pass_on(&delivery);
                }
                continue;
            }
            dues.others[word] &= !bit;
            let due = chassis.serve::<SHARED, _, _>(port, &mut arrivals, until, out);
            dues.waits(port, due);
            next = next.min(due);
        }
        for word in 0..dues.others.len() {
            let mut left = dues.others[word];
            while left != 0 {
                let port = word as u32 * 64 + left.trailing_zeros();
                left &= left - 1;
                let due = chassis.serve::<SHARED, _, _>(port, &mut inbox.no_group(), until, out);
                dues.waits(port, due);
                next = next.min(due);
            }
        }
        if SHARED && let Some(shared) = &mut chassis.buffer {
            shared.settle();
        }
        next.min(self.timers.next())
    }

    fn in_order<I, R, A>(
        &mut self,
        inbox: &mut InboxOf<H, S, I>,
        out: &mut OutboxOf<H, S, R, A>,
    ) -> Time {
        let Switch {
            pipeline,
            timers,
            sides,
        } = self;
        let Side { dues, beyond, cuts } = &mut sides[inbox.part() as usize];
        let until = inbox.until();
        inbox.sort();
        dues.begin(until, &pipeline.chassis.ports);
        while !out.has_violation() {
            let (input, timer, message) = (inbox.next_input(), timers.next(), inbox.next_message());
            let due = dues.next();
            let now = input.min(due).min(timer).min(message);
            if now > until {
                break;
            }
            if now == input {
                let bus = &mut Bus {
                    effects: Effects::new(now, timers, out),
                    dues,
                };
                match inbox.input() {
                    Some((_, Input::Program(input))) => pipeline.input(now, input, bus),
                    Some((_, Input::LinkDown { port, outage })) => {
                        let Some(at) = pipeline.chassis.ports.get(port as usize) else {
                            continue;
                        };
                        let sends = beyond.as_ref().is_none_or(|beyond| !has(beyond, port));
                        // in a switch of two parts the other hears what comes in there
                        let hears = beyond.is_none() || !sends;
                        if let (Outage::CableCut { until }, true) = (outage, hears) {
                            cuts.begin(now, at, port, until);
                        }
                        if sends {
                            pipeline.link_down(now, port, outage, bus);
                        }
                    }
                    _ => {}
                }
            } else if now == message {
                let Some(delivery) = inbox.message() else {
                    continue;
                };
                if cuts.matter(now)
                    && let (Frame::Packet(packet), Some(headers)) =
                        (&delivery.message, delivery.body)
                    && let port = delivery.from.0
                    && let Some(at) = pipeline.chassis.ports.get(port as usize)
                    && cuts.hit(now, at, port, packet.bytes())
                {
                    out.bodies.take(headers);
                    out.record(now, 0, || Record::Loss(Loss::corrupted(packet)));
                    continue;
                }
                if let Some(beyond) = beyond
                    && pipeline.chassis.leaves_by(&delivery, beyond)
                {
                    out.pass_on(&delivery);
                    continue;
                }
                let bus = &mut Bus {
                    effects: Effects::new(now, timers, out),
                    dues,
                };
                pipeline.receive(&delivery, bus);
            } else if now == due {
                let port = dues.take();
                let bus = &mut Bus {
                    effects: Effects::new(now, timers, out),
                    dues,
                };
                pipeline.tx_done(now, port, bus);
            } else {
                out.count_event(now);
                let set = timers.pop();
                let bus = &mut Bus {
                    effects: Effects::new(now, timers, out),
                    dues,
                };
                match set {
                    Some(Timer::Credits(port, update)) => {
                        pipeline.chassis.due(now, port, update, bus);
                    }
                    Some(Timer::Program(timer)) => pipeline.timer(now, timer, bus),
                    None => {}
                }
            }
        }
        dues.end(&pipeline.chassis.ports).min(timers.next())
    }
}

impl Dues {
    /// `port` is next due at this time
    #[inline(always)]
    fn waits(&mut self, port: u32, due: Time) {
        let (word, bit) = (port as usize / 64, port % 64);
        self.waiting[word] = self.waiting[word] & !(1 << bit) | u64::from(due < Time::MAX) << bit;
    }

    /// a visit in order of time begins
    fn begin(&mut self, until: Time, ports: &[Port]) {
        self.until = until;
        self.due.clear();
        for port in Dues::ports(&self.waiting) {
            let due = ports[port as usize].due();
            if due <= until {
                self.due.push(Dues::key(due, port));
            }
        }
    }

    #[inline(always)]
    fn key(time: Time, port: u32) -> Reverse<u128> {
        Reverse(u128::from(time.as_ps()) << u32::BITS | u128::from(port))
    }

    /// when the first port is due after it
    fn end(&mut self, ports: &[Port]) -> Time {
        let mut next = Time::MAX;
        for word in 0..self.waiting.len() {
            let mut rest = self.waiting[word];
            while rest != 0 {
                let bit = rest & rest.wrapping_neg();
                rest ^= bit;
                let due = ports[word * 64 + bit.trailing_zeros() as usize].due();
                if due == Time::MAX {
                    self.waiting[word] ^= bit;
                }
                next = next.min(due);
            }
        }
        next
    }

    fn ports(waiting: &[u64]) -> impl Iterator<Item = u32> {
        (0..).zip(waiting).flat_map(|(word, bits)| {
            let mut rest = *bits;
            std::iter::from_fn(move || {
                let bit = rest.trailing_zeros();
                rest &= rest.wrapping_sub(1);
                (bit < u64::BITS).then_some(word * u64::BITS + bit)
            })
        })
    }

    /// `port` is due at `time`
    #[inline(always)]
    fn set(&mut self, time: Time, port: u32) {
        self.waiting[port as usize / 64] |= 1 << (port % 64);
        if time <= self.until {
            self.due.push(Dues::key(time, port));
        }
    }

    /// when the first is due in this visit
    #[inline(always)]
    fn next(&self) -> Time {
        let time = |Reverse(key): &Reverse<u128>| Time::from_ps((key >> u32::BITS) as u64);
        self.due.peek().map_or(Time::MAX, time)
    }

    /// takes it
    #[inline(always)]
    fn take(&mut self) -> u32 {
        self.due.pop().map_or(NO_PORT, |Reverse(key)| key as u32)
    }
}

/// `Sort::kind` of what is no packet. those of packets are their classes
const NO_PACKET: u32 = 63;

/// for fewer packets `Port::sweep` takes longer than one call for each
const MANY: usize = 4;

/// a port that is served on its own. `SHARED`: it counts what it holds in a buffer
struct Alone<'a, const SHARED: bool, H, S: Program<H>, R, A> {
    at: &'a mut Port,
    lane: Lane<'a, SHARED, H, S, R, A>,
}

impl<const SHARED: bool, H, S: Program<H>, R, A> Alone<'_, SHARED, H, S, R, A> {
    /// all that the port does in a visit. returns when it is due after that
    #[inline(never)]
    fn visit(mut self, arrivals: &mut InOrder<Frame>, until: Time, room: &mut Room) -> Time {
        let are_many = arrivals.len() >= MANY && self.at.is_plain();
        let before = self.lane.most;
        let mut next = 0;
        loop {
            if are_many {
                next = (self.at).sweep(arrivals, next, until, room, &mut self.lane);
            }
            let Some(delivery) = arrivals.delivery(next) else {
                break;
            };
            self.catch_up(delivery.time.as_ps());
            self.receive(&delivery, arrivals.rank(next).into());
            next += 1;
        }
        self.catch_up(until.as_ps().saturating_add(1));
        if SHARED && let Some(shared) = &mut self.lane.shared {
            shared.rose(self.lane.most - before);
        }
        self.at.due()
    }

    /// sends all that is due before `end`, in ps
    #[inline(always)]
    fn catch_up(&mut self, end: u64) {
        loop {
            let due = self.at.due();
            if due.as_ps() >= end {
                return;
            }
            let before = self.at.queue_length();
            self.at.tx_done(due, &mut self.lane);
            self.sent((due, SENT), before);
        }
    }

    /// `rank`: `Group::rank`
    #[inline(always)]
    fn receive(&mut self, delivery: &Delivery<Frame>, rank: u64) {
        let (now, from) = (delivery.time, delivery.from.0);
        let (at, lane) = (&mut *self.at, &mut self.lane);
        let before = at.queue_length();
        match (&delivery.message, delivery.body) {
            (Frame::Packet(packet), Some(headers)) => {
                let class = packet.class();
                let admission = at.admit(now, class, (packet, headers), |_, _| u64::MAX, lane);
                if SHARED && let Some(shared) = &mut lane.shared {
                    let (class, bytes) = (packet.class(), packet.bytes());
                    let after = at.queue_length();
                    shared.count((now, rank), before, after);
                    lane.most = lane.most.max(after);
                    if admission == Admission::Accepted && after > before {
                        shared.stored((from, class), (lane.port, class), bytes);
                    }
                }
            }
            (&Frame::Control(Control::Pause { class, paused }), _) => {
                at.pause(now, class, paused, lane);
                self.sent((now, rank), before);
            }
            (&Frame::Control(Control::LossOfSignal { until, packets }), _) => {
                let until = until.into();
                at.link_down(now, Outage::Disabled { until, packets }, lane);
            }
            (_, Some(headers)) => lane.free(headers),
            (_, None) => {}
        }
    }

    /// the queues held `before` bytes. a packet may have left them since
    #[inline(always)]
    fn sent(&mut self, when: (Time, u64), before: u64) {
        let after = self.at.queue_length();
        if SHARED
            && after < before
            && let Some(shared) = &mut self.lane.shared
        {
            let (class, _) = self.at.last_sent();
            shared.count(when, before, after);
            shared.released(self.lane.port, class);
        }
    }
}

/// what a port needs that is served on its own
struct Lane<'a, const SHARED: bool, H, S: Program<H>, R, A> {
    port: u32,
    state: &'a mut S::PortState,
    shared: Option<&'a mut Shared>,
    /// bytes that the queues of the port held in this visit
    most: u64,
    out: &'a mut OutboxOf<H, S, R, A>,
}

impl<const SHARED: bool, H, S: Program<H>, R, A> Wire for Lane<'_, SHARED, H, S, R, A> {
    const EGRESS: bool = S::STAGES.has_egress();
    const SHARES: bool = SHARED;

    #[inline(always)]
    fn send(
        &mut self,
        times: (Time, Duration),
        edge: OutEdge,
        frame: &Frame,
        headers: Option<Slot>,
    ) {
        self.out.send(times, edge, frame, headers);
    }

    fn credit_update(&mut self, _: Duration, _: u32, _: CreditUpdate) {
        unreachable!("ports with credits share a buffer");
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
            shared.count((now, rank.into()), before, after);
            self.most = self.most.max(after);
            let bytes = (after - before) as u32;
            shared.stored((from.0, class), (self.port, class), bytes);
        }
    }

    #[inline(always)]
    fn leaves(&mut self, now: Time, class: u8, (before, after): (u64, u64)) {
        if SHARED && let Some(shared) = &mut self.shared {
            shared.count((now, SENT), before, after);
            shared.released(self.port, class);
        }
    }

    #[inline(always)]
    fn egress(&mut self, hop: impl FnOnce(&Descriptor) -> Hop, packet: &Descriptor, headers: Slot) {
        if S::STAGES.has_egress() {
            let headers = self.out.bodies.get_mut(headers);
            if let Some((header, shim)) = headers.transport() {
                S::egress(self.state, &hop(packet), header, shim);
            }
        }
    }
}

impl<H, S: Program<H>> Pipeline<H, S> {
    fn parts<'a, O>(
        &'a mut self,
        now: Time,
        from: (u32, u8),
        out: &'a mut O,
    ) -> (&'a mut S, Below<'a, H, S, O>) {
        let chassis = &mut self.chassis;
        let below = Below {
            now,
            from,
            chassis,
            out,
        };
        (&mut self.program, below)
    }

    #[inline(always)]
    fn receive(&mut self, delivery: &Delivery<Frame>, out: &mut impl Out<H, S>) {
        let (now, from) = (delivery.time, delivery.from.0);
        let (Frame::Packet(packet), Some(headers)) = (&delivery.message, delivery.body) else {
            return self.receive_control(delivery, out);
        };
        let credits = self.chassis.credits.is_some();
        if credits {
            self.chassis.arrives(from, (packet.class(), packet.bytes()));
        }
        let way = (from, packet.class());
        let mut packet = *packet;
        if !packet.goes_on() {
            out.free(headers);
            out.lost(now, || astray(&packet));
        } else if S::STAGES.port_by_port() {
            // the program has nothing to do with it here
            self.chassis.forward(now, way, (packet, headers), out);
        } else {
            let headers = out.headers().take(headers);
            let (program, mut asic) = self.parts(now, way, out);
            match headers {
                Headers::Message(message) => {
                    asic.from = NOWHERE;
                    program.message(from, message, &mut asic);
                }
                headers => program.ingress(from, packet.with(headers), &mut asic),
            }
        }
        if credits {
            self.chassis.passed(now, out);
        }
        self.dequeued(now, out);
    }

    /// what is no packet
    #[inline(never)]
    fn receive_control(&mut self, delivery: &Delivery<Frame>, out: &mut impl Out<H, S>) {
        let (now, from) = (delivery.time, delivery.from.0);
        match delivery.message {
            Frame::Control(Control::Pause { class, paused }) => {
                self.chassis.pause(now, from, (class, paused), out);
                self.dequeued(now, out);
            }
            Frame::Control(Control::LossOfSignal { until, packets }) => {
                let until = until.into();
                self.link_down(now, from, Outage::Disabled { until, packets }, out);
            }
            Frame::Control(Control::Credits(update, counts)) => {
                self.credits(now, from, (update, counts), out);
            }
            Frame::Packet(_) | Frame::Control(Control::Connect(_)) => {}
        }
        if let Some(headers) = delivery.body {
            out.free(headers);
        }
    }

    fn credits(
        &mut self,
        now: Time,
        from: u32,
        (update, counts): (CreditUpdate, CreditCounts),
        out: &mut impl Out<H, S>,
    ) {
        match update {
            CreditUpdate::Consumed => self.chassis.synchronized(now, from, counts, out),
            CreditUpdate::Freed => {
                // the edges for control ordered sets come after those for packets
                let port = from - self.chassis.ports.len() as u32;
                let freed = self.chassis.returned(now, port, counts, out);
                self.freed(now, port, freed, out);
                self.dequeued(now, out);
            }
        }
    }

    fn tx_done(&mut self, now: Time, port: u32, out: &mut impl Out<H, S>) {
        let freed = self.chassis.tx_done(now, port, out);
        self.freed(now, port, freed, out);
        self.dequeued(now, out);
    }

    fn timer(&mut self, now: Time, timer: S::Timer, out: &mut impl Out<H, S>) {
        let (program, mut asic) = self.parts(now, NOWHERE, out);
        program.timer(timer, &mut asic);
        self.dequeued(now, out);
    }

    fn input(&mut self, now: Time, input: S::Input, out: &mut impl Out<H, S>) {
        let (program, mut asic) = self.parts(now, NOWHERE, out);
        program.input(input, &mut asic);
        self.dequeued(now, out);
    }

    fn link_down(&mut self, now: Time, port: u32, outage: Outage, out: &mut impl Out<H, S>) {
        let freed = self.chassis.link_down(now, port, outage, out);
        self.freed(now, port, freed || outage.drops(now), out);
        let (program, mut asic) = self.parts(now, NOWHERE, out);
        program.link_changed(port, &mut asic);
        self.dequeued(now, out);
    }

    /// the program hears of what has left, and of what leaves as it does so
    #[inline(always)]
    fn dequeued(&mut self, now: Time, out: &mut impl Out<H, S>) {
        if !S::STAGES.has_dequeued() {
            return;
        }
        let mut next = 0;
        while let Some(&(port, class)) = self.chassis.dequeued.get(next) {
            next += 1;
            let (program, mut asic) = self.parts(now, NOWHERE, out);
            program.dequeued(port, class, &mut asic);
        }
        self.chassis.dequeued.clear();
    }

    #[inline(always)]
    fn freed(&mut self, now: Time, port: u32, freed: bool, out: &mut impl Out<H, S>) {
        let at = port as usize;
        if !freed || !self.chassis.notify[at] || self.chassis.ports[at].queue_length() > 0 {
            return;
        }
        // the last packet may have started just now
        if !self.chassis.ports[at].call_back(now, out) {
            self.chassis.notify[at] = false;
            let (program, mut asic) = self.parts(now, NOWHERE, out);
            program.port_idle(port, &mut asic);
        }
    }
}

const NOWHERE: (u32, u8) = (NO_PORT, 0);

impl<H, S: Program<H>> Chassis<H, S> {
    /// all that a port does in a visit port by port, with what comes in for it. returns when it is
    /// due after that. `SHARED`: the ports have a buffer in common, which only counts
    #[inline(always)]
    fn serve<const SHARED: bool, R, A>(
        &mut self,
        port: u32,
        arrivals: &mut Group<Frame>,
        until: Time,
        out: &mut OutboxOf<H, S, R, A>,
    ) -> Time {
        let at = &mut self.ports[port as usize];
        if arrivals.is_empty() && at.due() > until {
            return at.due();
        }
        let is_plain = !SHARED && !S::STAGES.has_egress() && at.is_plain();
        if is_plain && arrivals.len() > 1 && at.calm(arrivals, until, out) {
            return at.due();
        }
        let alone = Alone::<SHARED, H, S, R, A> {
            lane: Lane {
                port,
                state: &mut self.egress[port as usize],
                most: at.queue_length(),
                shared: self.buffer.as_deref_mut().filter(|_| SHARED),
                out,
            },
            at,
        };
        alone.visit(&mut arrivals.in_order(), until, &mut self.room)
    }

    /// reads something of all that the ports are going to need. in a large network that is out of
    /// the cache, and comes from memory all at once if a visit asks for all before it needs the
    /// first
    #[inline(never)]
    fn touch(&self) {
        let queued: u64 = self.ports.iter().map(Port::queue_length).sum();
        let waits = self.ports.iter().filter(|port| port.queue_length() > 0);
        std::hint::black_box((queued, waits.map(Port::touch).sum::<u64>()));
    }

    /// packets that no port gets: without a route, or with a TTL that is used up
    fn drop_astray<R, A>(&mut self, arrivals: &mut Group<Frame>, out: &mut OutboxOf<H, S, R, A>) {
        for delivery in arrivals.in_order().iter() {
            if let Some(headers) = delivery.body {
                out.bodies.take(headers);
            }
            if let Frame::Packet(packet) = &delivery.message {
                out.record(delivery.time, 0, || Record::Loss(astray(packet)));
            }
        }
    }

    /// sends `packet` on as a switch without a program does
    #[inline(always)]
    fn forward(
        &mut self,
        now: Time,
        from: (u32, u8),
        (mut packet, headers): (Descriptor, Slot),
        out: &mut impl Out<H, S>,
    ) {
        let ends = (packet.src(), packet.dst());
        match self.route(from.0, ends, packet.entropy()) {
            Some(port) => {
                self.enqueue(now, (from, port, u64::MAX), (&packet, headers), out);
            }
            None => {
                out.free(headers);
                out.lost(now, || Loss::Unroutable { dst: ends.1 });
            }
        }
    }

    /// whether it is a packet that goes to one of `ports`
    fn leaves_by(&self, delivery: &Delivery<Frame>, ports: &Ports) -> bool {
        let Frame::Packet(mut packet) = delivery.message else {
            return false;
        };
        if !packet.goes_on() {
            return false;
        }
        let mut turn = self.turns[delivery.from.0 as usize];
        let ends = (packet.src(), packet.dst());
        let toward = self.routes.after(ends, packet.entropy(), || &mut turn);
        toward.is_some_and(|port| (port as usize) < self.ports.len() && has(ports, port))
    }

    /// the port a packet that came in at port `from` leaves at
    #[inline(always)]
    fn route(&mut self, from: u32, ends: (Address, Address), entropy: &mut u32) -> Option<u32> {
        let turns = &mut self.turns;
        let toward = self.routes.after(ends, entropy, || {
            let own = turns.len() - 1;
            &mut turns[(from as usize).min(own)]
        });
        toward.filter(|port| (*port as usize) < self.ports.len())
    }

    /// queues at port `to` a packet that came in at `from`, if its queue then holds
    /// `threshold` bytes at most
    #[inline(always)]
    fn enqueue(
        &mut self,
        now: Time,
        (from, to, threshold): ((u32, u8), u32, u64),
        (packet, headers): (&Descriptor, Slot),
        out: &mut impl Out<H, S>,
    ) -> Admission {
        let port = &mut self.ports[to as usize];
        let wire = &mut Egress::<H, S, _> {
            port: to,
            state: &mut self.egress,
            dequeued: &mut self.dequeued,
            out,
        };
        let (class, bytes) = (packet.class(), packet.bytes());
        // not of the class that a trimmed packet is queued in
        let within = |of| if of == class { threshold } else { u64::MAX };
        let Some(shared) = &mut self.buffer else {
            return port.admit(now, class, (packet, headers), |of, _| within(of), wire);
        };
        let before = port.queue_length();
        shared.longest = shared.longest.max(bytes);
        let limit = |class, held| shared.limit(class, held).min(within(class));
        let admission = match &mut self.credits {
            None => port.admit(now, class, (packet, headers), limit, wire),
            Some(credits) => credits.admit(now, to, port, (packet, headers), limit, wire),
        };
        let after = port.queue_length();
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
        out: &mut impl Out<H, S>,
    ) {
        let programs = self.paused.get(port as usize).copied().unwrap_or(0);
        if programs >> class & 1 == 0 {
            let pause = Control::Pause { class, paused };
            self.ports[port as usize].control(now, pause, None, out);
        }
    }

    /// the same for the program
    #[cold]
    fn pause_by_program(
        &mut self,
        now: Time,
        (port, class): (u32, u8),
        paused: bool,
        out: &mut impl Out<H, S>,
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
    fn tx_done(&mut self, now: Time, port: u32, out: &mut impl Out<H, S>) -> bool {
        self.dequeue(now, port, out, |port, wire| port.tx_done(now, wire))
    }

    fn pause(
        &mut self,
        now: Time,
        port: u32,
        (class, paused): (u8, bool),
        out: &mut impl Out<H, S>,
    ) {
        self.dequeue(now, port, out, |port, wire| {
            port.pause(now, class, paused, wire)
        });
        if self.notify[port as usize] {
            self.ports[port as usize].call_back(now, out);
        }
    }

    /// `next` may send one packet of `port`: what it held of the shared buffer is free
    #[inline(always)]
    fn dequeue<O: Out<H, S>, R>(
        &mut self,
        now: Time,
        port: u32,
        out: &mut O,
        next: impl FnOnce(&mut Port, &mut Egress<H, S, O>) -> R,
    ) -> R {
        let at = &mut self.ports[port as usize];
        let wire = &mut Egress::<H, S, _> {
            port,
            state: &mut self.egress,
            dequeued: &mut self.dequeued,
            out,
        };
        let Some(shared) = &mut self.buffer else {
            return next(at, wire);
        };
        let before = at.queue_length();
        let done = next(at, wire);
        let after = at.queue_length();
        if after < before {
            let (class, _) = at.last_sent();
            shared.changed(class, before, after);
            if let Some(credits) = &mut self.credits
                && let Some(freed) = credits.dequeued(now, port, at, wire)
                && let Some(from) = self.ports.get_mut(freed.0 as usize)
            {
                credits.free(now, freed, from, wire);
            }
            if let Some(from) = shared.released(port, class) {
                self.pause_by_pfc(now, from, false, out);
            }
        }
        done
    }

    /// a packet has come in at port `from`
    fn arrives(&mut self, from: u32, (class, bytes): (u8, u32)) {
        if let Some(credits) = &mut self.credits {
            credits.arrives(from, class, bytes);
        }
    }

    /// that packet is handled: unless it is queued it has left the buffer
    fn passed(&mut self, now: Time, out: &mut impl Out<H, S>) {
        if let Some(credits) = &mut self.credits
            && let Some(freed) = credits.passed()
        {
            credits.free(now, freed, &mut self.ports[freed.0 as usize], out);
        }
    }

    /// a CF_Update has come to `port`. whether the port may send
    fn returned(
        &mut self,
        now: Time,
        port: u32,
        counts: CreditCounts,
        out: &mut impl Out<H, S>,
    ) -> bool {
        if let Some(credits) = &mut self.credits {
            credits.returned(port, &mut self.ports[port as usize], counts);
        }
        self.dequeue(now, port, out, |port, wire| port.resume(now, wire))
    }

    /// a CC_Update has come in at port `from`
    fn synchronized(
        &mut self,
        now: Time,
        from: u32,
        counts: CreditCounts,
        out: &mut impl Out<H, S>,
    ) {
        if let Some(credits) = &mut self.credits {
            credits.synchronized(now, from, &mut self.ports[from as usize], counts, out);
        }
    }

    fn due(&mut self, now: Time, port: u32, update: CreditUpdate, out: &mut impl Out<H, S>) {
        if let Some(credits) = &mut self.credits {
            credits.due(now, port, update, &mut self.ports[port as usize], out);
        }
    }

    fn link_down(
        &mut self,
        now: Time,
        port: u32,
        outage: Outage,
        out: &mut impl Out<H, S>,
    ) -> bool {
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
        if S::STAGES.has_dequeued() {
            for class in 0..at.classes() as u8 {
                let lost = std::iter::repeat_n((port, class), at.packets(class));
                self.dequeued.extend(lost);
            }
        }
        let wire = &mut Egress::<H, S, _> {
            port,
            state: &mut self.egress,
            dequeued: &mut self.dequeued,
            out,
        };
        let freed = at.link_down(now, outage, wire);
        if let Some(credits) = &mut self.credits {
            while let Some(freed) = credits.emptied(port) {
                if let Some(from) = self.ports.get_mut(freed.0 as usize) {
                    credits.free(now, freed, from, wire);
                }
            }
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

impl<H, S: Program<H>, O: Out<H, S>> Wire for Egress<'_, H, S, O> {
    #[inline(always)]
    fn send(
        &mut self,
        times: (Time, Duration),
        edge: OutEdge,
        frame: &Frame,
        headers: Option<Slot>,
    ) {
        self.out.send(times, edge, frame, headers);
    }

    #[inline(always)]
    fn due(&mut self, at: Time, port: u32) {
        self.out.due(at, port);
    }

    fn credit_update(&mut self, delay: Duration, port: u32, update: CreditUpdate) {
        self.out.credit_update(delay, port, update);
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
    fn egress(&mut self, hop: impl FnOnce(&Descriptor) -> Hop, packet: &Descriptor, headers: Slot) {
        if !S::STAGES.has_egress() {
            return;
        }
        let hop = hop(packet);
        if S::STAGES.has_dequeued() {
            self.dequeued.push((hop.port, hop.class));
        }
        let headers = self.out.headers().get_mut(headers);
        if let Some((header, shim)) = headers.transport() {
            S::egress(&mut self.state[hop.port as usize], &hop, header, shim);
        }
    }
}

impl<H, S: Program<H>, O: Out<H, S>> Below<'_, H, S, O> {
    #[inline(always)]
    fn enqueue(&mut self, way: ((u32, u8), u32, u64), packet: PacketOf<H, S>) -> Admission {
        let (packet, headers) = packet.split();
        let headers = self.out.headers().put(headers);
        (self.chassis).enqueue(self.now, way, (&packet, headers), self.out)
    }
}

impl<H, S: Program<H>, O: Out<H, S>> Asic<H, S> for Below<'_, H, S, O> {
    fn now(&self) -> Time {
        self.now
    }

    fn switch(&self) -> SwitchId {
        SwitchId(self.chassis.number)
    }

    fn next_hops(&self, dst: Address) -> &[u32] {
        let chassis = &self.chassis;
        if dst.switch().0 != chassis.number {
            return chassis.routes.next_hops(dst.switch().0);
        }
        let port = dst.port() as usize;
        chassis.here.get(port..=port).unwrap_or(&[])
    }

    fn ports(&self) -> &[Port] {
        &self.chassis.ports
    }

    fn port_state(&self, port: u32) -> &S::PortState {
        &self.chassis.egress[port as usize]
    }

    #[inline(always)]
    fn forward(&mut self, mut packet: PacketOf<H, S>) {
        match self.route(&mut packet) {
            Some(port) => {
                self.send(port, packet);
            }
            None => self.unroutable(packet),
        }
    }

    #[inline(always)]
    fn route(&mut self, packet: &mut PacketOf<H, S>) -> Option<u32> {
        let ends = (packet.src, packet.dst);
        (self.chassis).route(self.from.0, ends, &mut packet.entropy)
    }

    fn unroutable(&mut self, packet: PacketOf<H, S>) {
        (self.out).lost(self.now, || Loss::Unroutable { dst: packet.dst });
    }

    fn drop(&mut self, packet: PacketOf<H, S>) {
        self.out.lost(self.now, || Loss::Dropped {
            dst: packet.dst,
            src: packet.src,
            bytes: packet.bytes,
        });
    }

    #[inline(always)]
    fn send(&mut self, port: u32, packet: PacketOf<H, S>) -> Admission {
        self.send_within(port, packet, u64::MAX)
    }

    #[inline(always)]
    fn send_within(&mut self, port: u32, packet: PacketOf<H, S>, threshold: u64) -> Admission {
        self.enqueue((self.from, port, threshold), packet)
    }

    fn pause(&mut self, port: u32, class: u8) {
        (self.chassis).pause_by_program(self.now, (port, class), true, self.out);
    }

    fn resume(&mut self, port: u32, class: u8) {
        (self.chassis).pause_by_program(self.now, (port, class), false, self.out);
    }

    fn free_buffer(&self) -> Option<u64> {
        Some(self.chassis.buffer.as_ref()?.free())
    }

    fn originate(&mut self, packet: Packet<H>) {
        let mut packet = packet.seal(S::Shim::default());
        match self.route(&mut packet) {
            Some(port) => {
                self.enqueue((NOWHERE, port, u64::MAX), packet);
            }
            None => self.unroutable(packet),
        }
    }

    fn send_message(&mut self, port: u32, class: u8, bytes: u32, message: S::Message) {
        let here = Address::new(SwitchId(self.chassis.number), port);
        let packet = Packet {
            class,
            ..Packet::new(here, here, bytes, Headers::Message(message))
        };
        self.enqueue((NOWHERE, port, u64::MAX), packet);
    }

    fn connect(&mut self, port: u32, connections: Connections) {
        let port = &mut self.chassis.ports[port as usize];
        if port.is_up(self.now) {
            let command = Control::Connect(connections.len() as u32);
            let connections = self.out.headers().put(Headers::Connect(connections));
            port.control(self.now, command, Some(connections), self.out);
        }
    }

    fn notify_idle(&mut self, port: u32) {
        let chassis = &mut self.chassis;
        chassis.notify[port as usize] = true;
        chassis.ports[port as usize].call_back(self.now, self.out);
    }

    fn timer(&mut self, delay: Duration, timer: S::Timer) {
        self.out.program_timer(delay, timer);
    }

    fn random(&mut self) -> &mut Random {
        &mut self.chassis.random
    }

    fn record(&mut self, record: impl Fn() -> S::Record) {
        self.out.program_record(record);
    }
}
