//! RoCEv2, reliable connections: a flow is a queue pair, sent at a rate that congestion
//! control sets. after a loss go-back-N, or selective retransmission as in IRN. a host with
//! several ports sends each flow on one of those that lead to the receiver, by its id.
//! simplified: an ACK says that a packet arrived marked, where a NIC sends a CNP of its own

pub mod bolt;
mod congestion;
pub mod dcqcn;
pub mod dctcp;
pub mod hpcc;
pub mod powertcp;
pub mod swift;
pub mod timely;

pub use congestion::{CongestionControl, Feedback, FixedRate, Progress, Start};

use super::app::ReceivedFlow;
use super::checks::{check_class, check_control, check_range, check_sizes, check_wait};
use super::classes::{CLASSES, Classes};
use super::directory::HostId;
use super::host::{Flow, Nic, Transport, port_of, resolve};
use super::packet::{Address, Ecn, Packet};
use super::program::telemetry::{HopMetadata, TelemetryHeader};
use super::psn::PsnSet;
use crate::kernel::{Duration, Time};
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::hash::Hash;

#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// payload of a full packet
    pub mss: u32,
    /// what a data packet has besides, telemetry included
    pub header_size: u32,
    /// bytes of an ACK or a NACK
    pub ack_size: u32,
    /// of data, the first of `classes`. a flow that names none takes the one that the fewest
    /// have, so that a switch can pause it alone, as BFC does. the queues of the host then need
    /// `Queue::round_robin`, or flows in a lower class starve the others
    pub class: u8,
    pub classes: u8,
    pub ack_class: u8,
    /// a receiver acknowledges once this many payload bytes have come since the last ACK,
    /// and at the end of a flow. 1 for every packet. keep it within the window: a sender
    /// whose window is closed waits for an ACK, and none comes before the RTO
    pub ack_every: u64,
    /// minimum time between two NACKs for the same byte, with go-back-N
    pub nack_interval: Duration,
    /// a NACK says that a packet came marked: NICs slow down for one that comes out of order
    pub cnp_with_nack: bool,
    /// nothing newly acknowledged for this long: back to the first byte that is not.
    /// without it a flow that loses its last packet never ends
    pub rto: Option<Duration>,
    /// instead of go-back-N
    pub irn: Option<Irn>,
    /// an ACK that changes the rate moves the packet that waits. without it the gap after a
    /// packet is what the rate was as it left
    pub reschedule: bool,
}

/// IRN (Mittal et al., SIGCOMM 2018): the receiver keeps what comes after a gap and names it in
/// a NACK, for each such packet. the sender sends again only what is lost: the first packet not
/// acknowledged, and others once a later one is
#[derive(Clone, Copy, Debug)]
pub struct Irn {
    /// BDP-FC: a new packet leaves with fewer than this many in flight, counted from the first
    /// not acknowledged to the last sent
    pub bdp_cap: u32,
    /// with this many in flight, or fewer, the RTO is `rto_low`, and `Config::rto` with more
    pub rto_low_packets: u32,
    pub rto_low: Duration,
}

/// `C`: congestion control. each flow has a clone
#[derive(Clone)]
pub struct Roce<C: CongestionControl> {
    config: Config,
    congestion: C,
    sending: BTreeMap<u32, Box<Sending<C>>>,
    /// in the order of their first flows
    serving: Vec<Serving>,
    /// by port, one bit for each class of which a packet is there. the port picks the class, so
    /// one that is paused or out of credits holds up no other
    busy: Vec<u32>,
    receiving: BTreeMap<(HostId, u32), Receiving>,
    /// flows that have arrived, by their size: a packet that comes again is acknowledged
    arrived: BTreeMap<(HostId, u32), u64>,
}

#[derive(Clone)]
struct Sending<C> {
    flow: Flow,
    start: Time,
    /// first byte not acknowledged in order, and the next to send. with IRN, that is new
    unacknowledged: u64,
    next: u64,
    /// IRN: packets acknowledged, in order or not, and the recovery that goes on
    acknowledged: PsnSet,
    recovery: Option<Recovery>,
    /// the first byte of the packet that goes next, if one may: `Roce::schedule` sees to it
    ready: Option<u64>,
    /// packets sent, and timeouts
    sent: u64,
    timeouts: u32,
    congestion: C,
    /// the last packet: when it left, its bytes, and the gap its rate asked for
    last: (Time, u32, Duration),
    /// when an ACK last said something new, and when the timer goes off
    progress: Time,
    wake: Time,
    dst: Address,
    /// its place in `Roce::serving`
    serving: usize,
}

#[derive(Clone, Copy)]
struct Recovery {
    /// where it began: this packet is sent again whether or not a later one has arrived
    first: u64,
    /// it ends when all packets are acknowledged that were sent before it
    until: u64,
    /// packets before this one it has been through
    next: u64,
}

/// how the flows of one class at one port take turns
#[derive(Clone)]
struct Serving {
    port: u32,
    class: u8,
    /// the flow served last
    turn: u32,
    /// the minimum time a pending `Timer::Pace` is for
    wake: Option<Time>,
    /// by id, when each flow may send. `Time::MAX`: not before an ACK or a timeout
    flows: Vec<(u32, Time)>,
}

impl Serving {
    /// the place of a flow, or where it belongs
    fn find(&self, id: u32) -> Result<usize, usize> {
        self.flows.binary_search_by_key(&id, |flow| flow.0)
    }

    /// notes when a flow may send, after an event that may have changed it
    fn note(&mut self, id: u32, at: Time) {
        match self.find(id) {
            Ok(place) => self.flows[place].1 = at,
            Err(place) => self.flows.insert(place, (id, at)),
        }
    }

    /// the place of the flow whose turn it is, of those that may send, or the time when the first
    /// of them may
    #[inline(always)]
    fn next(&self, now: Time) -> Result<usize, Time> {
        // the flows after the one served last, then the others and that one
        let after = self.flows.partition_point(|flow| flow.0 <= self.turn);
        let mut turns = (after..self.flows.len()).chain(0..after);
        if let Some(place) = turns.find(|place| self.flows[*place].1 <= now) {
            return Ok(place);
        }
        Err((self.flows.iter().map(|flow| flow.1).min()).unwrap_or(Time::MAX))
    }
}

#[derive(Clone, Default)]
struct Receiving {
    /// next byte in order
    expected: u64,
    /// IRN: the packets that have come
    arrived: PsnSet,
    /// payload bytes since the last ACK, and whether one of their packets was marked
    unacknowledged: u64,
    marked: bool,
    /// the last NACK: for which byte, and when
    nack: Option<(u64, Time)>,
}

/// `T`: what switches add on the way
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Header<T> {
    src: HostId,
    /// `Flow::id` at its sender
    flow: u32,
    kind: Kind,
    /// when the data packet left, which its ACK brings back
    left: Time,
    pub telemetry: T,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Kind {
    /// `size`: of the flow
    Data {
        offset: u64,
        payload: u32,
        size: u64,
        tag: u64,
    },
    /// next byte in order at the receiver, and whether a packet was marked
    Ack { expected: u64, marked: bool },
    /// the same, after a gap, for the packet of byte `arrived`
    Nack {
        expected: u64,
        marked: bool,
        arrived: u64,
    },
    /// a congestion notification, from a switch to the sender
    Notification,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Timer {
    /// a flow of this port may send now
    Pace(u32),
    Rto(u32),
}

/// written by a sender
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Record {
    /// the last byte of a flow is acknowledged
    #[non_exhaustive]
    Completion {
        flow: u32,
        dst: HostId,
        size: u64,
        /// flow completion time: from `Transport::start` to the last ACK at the sender
        fct: Duration,
        /// packets sent again
        retransmits: u32,
        /// RTO expirations
        timeouts: u32,
    },
    /// a NACK or a timeout sent the flow back to byte `to`. with IRN, recovery began there
    #[non_exhaustive]
    GoBackN { flow: u32, to: u64 },
}

impl<C: CongestionControl> Roce<C> {
    #[track_caller]
    pub fn new(config: Config, congestion: C) -> Roce<C> {
        check_sizes(config.mss, config.header_size);
        check_control("ack_size", config.ack_size);
        check_class("class", config.class);
        check_range("classes", config.classes, 1..=CLASSES as u8 - config.class);
        check_class("ack_class", config.ack_class);
        check_range("ack_every", config.ack_every, 1..);
        if let Some(rto) = config.rto {
            check_wait("rto", rto);
        }
        if let Some(irn) = config.irn {
            check_range("irn.bdp_cap", irn.bdp_cap, 1..);
            check_wait("irn.rto_low", irn.rto_low);
        }
        Roce {
            config,
            congestion,
            sending: BTreeMap::new(),
            serving: Vec::new(),
            busy: Vec::new(),
            receiving: BTreeMap::new(),
            arrived: BTreeMap::new(),
        }
    }

    /// congestion control of a flow not yet done with
    pub fn congestion(&self, flow: u32) -> Option<&C> {
        self.sending.get(&flow).map(|sending| &sending.congestion)
    }

    /// bytes of a flow it sends that are acknowledged
    pub fn snd_una(&self, flow: u32) -> Option<u64> {
        self.sending
            .get(&flow)
            .map(|sending| sending.unacknowledged)
    }

    /// for a new flow at `port` that names no class
    fn class(&self, port: u32) -> u8 {
        let Config { class, classes, .. } = self.config;
        let place = |class| self.place(port, class).map(|place| &self.serving[place]);
        let flows = |class: &u8| place(*class).map_or(0, |serving| serving.flows.len());
        let fewest = (class..class + classes).min_by_key(flows);
        fewest.expect("one class at least")
    }

    /// in `serving`
    #[inline(always)]
    fn place(&self, port: u32, class: u8) -> Option<usize> {
        let mut places = self.serving.iter();
        places.position(|serving| serving.port == port && serving.class == class)
    }

    /// gives the port the next packet of a flow in `place` that may send, or waits for the first
    /// that may
    fn serve<N: Nic<Roce<C>>>(&mut self, place: usize, nic: &mut N) {
        let now = nic.now();
        let serving = &mut self.serving[place];
        let (port, class) = (serving.port, serving.class);
        let busy = &mut self.busy[port as usize];
        if *busy >> class & 1 != 0 {
            return;
        }
        match serving.next(now) {
            Ok(next) => {
                let (id, at) = &mut serving.flows[next];
                serving.turn = *id;
                *busy |= 1 << class;
                let sending = self.sending.get_mut(id).expect("a flow not done with");
                sending.send((port, class), &self.config, nic);
                *at = sending.schedule(&self.config, now);
                nic.notify_empty(port, Classes::from_bits(*busy));
            }
            Err(at) => {
                if at < Time::MAX && serving.wake.is_none_or(|wake| wake > at || wake <= now) {
                    serving.wake = Some(at);
                    nic.timer(at - now, Timer::Pace(place as u32));
                }
            }
        }
    }

    fn data<N: Nic<Roce<C>>>(
        &mut self,
        port: u32,
        packet: Packet<Header<C::Telemetry>>,
        (offset, payload, size, tag): (u64, u32, u64, u64),
        nic: &mut N,
    ) {
        let (from, id) = (packet.header.src, packet.header.flow);
        let marked = packet.ecn == Ecn::Ce;
        let reply = |kind, telemetry| {
            let header = Header {
                src: nic.host(),
                flow: id,
                kind,
                left: packet.header.left,
                telemetry,
            };
            Packet {
                entropy: id,
                class: self.config.ack_class,
                ..Packet::new(packet.src, packet.dst, self.config.ack_size, header)
            }
        };
        let state = match self.receiving.entry((from, id)) {
            Entry::Occupied(state) => state.into_mut(),
            Entry::Vacant(state) => {
                if let Some(size) = self.arrived.get(&(from, id)) {
                    let kind = Kind::Ack {
                        expected: *size,
                        marked,
                    };
                    let ack = reply(kind, packet.header.telemetry.clone());
                    nic.reply(port, ack);
                    return;
                }
                state.insert(Receiving::default())
            }
        };
        state.marked |= marked;
        let now = nic.now();
        let selective = self.config.irn.is_some();
        if selective {
            state.arrived.insert(psn(offset, &self.config));
        }
        if offset > state.expected {
            let again = state.nack.is_some_and(|(byte, sent)| {
                !selective && byte == state.expected && now - sent < self.config.nack_interval
            });
            if !again {
                state.nack = Some((state.expected, now));
                let kind = Kind::Nack {
                    expected: state.expected,
                    marked: std::mem::take(&mut state.marked) || self.config.cnp_with_nack,
                    arrived: offset,
                };
                let nack = reply(kind, packet.header.telemetry.clone());
                nic.reply(port, nack);
            }
            return;
        }
        // one that comes again is acknowledged at once: the ACK it had may be lost
        let again = offset < state.expected;
        if !again {
            state.expected += u64::from(payload);
            state.unacknowledged += u64::from(payload);
            if selective {
                let next = state.arrived.next() * u64::from(self.config.mss);
                state.expected = next.min(size);
            }
        }
        let ended = state.expected == size;
        if again || ended || state.unacknowledged >= self.config.ack_every {
            state.unacknowledged = 0;
            let kind = Kind::Ack {
                expected: state.expected,
                marked: std::mem::take(&mut state.marked),
            };
            let ack = reply(kind, packet.header.telemetry.clone());
            nic.reply(port, ack);
        }
        if ended {
            self.receiving.remove(&(from, id));
            self.arrived.insert((from, id), size);
            nic.received(ReceivedFlow::new(from, id, tag));
        }
    }

    fn acknowledged<N: Nic<Roce<C>>>(
        &mut self,
        header: Header<C::Telemetry>,
        (expected, marked, arrived): (u64, bool, Option<u64>),
        nic: &mut N,
    ) {
        let (now, id) = (nic.now(), header.flow);
        let Some(sending) = self.sending.get_mut(&id) else {
            return;
        };
        let place = sending.serving;
        if expected > sending.unacknowledged {
            sending.unacknowledged = expected;
            sending.next = sending.next.max(expected);
            sending.progress = now;
        }
        if self.config.irn.is_some() && sending.selectively(arrived, &self.config) {
            sending.progress = now;
        }
        if sending.unacknowledged == sending.flow.size {
            let Sending { flow, start, .. } = **sending;
            let Sending { sent, timeouts, .. } = **sending;
            self.sending.remove(&id);
            let serving = &mut self.serving[place];
            if let Ok(place) = serving.find(id) {
                serving.flows.remove(place);
            }
            nic.record(|| Record::Completion {
                flow: flow.id,
                dst: flow.dst,
                size: flow.size,
                retransmits: (sent - u64::from(flow.packets(self.config.mss))) as u32,
                timeouts,
                fct: now - start,
            });
            return nic.sent(flow);
        }
        if arrived.is_some() && sending.recovery.is_none() {
            sending.recover(&self.config, nic);
        }
        sending.congestion.on_ack(&Feedback {
            now,
            acknowledged: sending.unacknowledged,
            next: sending.next,
            marked,
            rtt: now - header.left,
            telemetry: &header.telemetry,
        });
        // fewer packets are in flight, which may have brought the timeout closer
        if let Some(rto) = sending.rto(&self.config)
            && sending.due(rto) < sending.wake
        {
            sending.wake = sending.due(rto).max(now + Duration::from_ps(1));
            nic.timer(sending.wake - now, Timer::Rto(id));
        }
        let at = sending.schedule(&self.config, now);
        self.serving[place].note(id, at);
        self.serve(place, nic);
    }
}

/// the number of the packet that starts at byte `at`
fn psn(offset: u64, config: &Config) -> u64 {
    offset / u64::from(config.mss)
}

impl<C: CongestionControl> Sending<C> {
    /// when it may send its next packet
    fn schedule(&mut self, config: &Config, now: Time) -> Time {
        self.ready = self.next_packet(config);
        match self.ready {
            Some(_) => self.paced(now, config.reschedule),
            None => Time::MAX,
        }
    }

    fn send<N: Nic<Roce<C>>>(&mut self, (port, class): (u32, u8), config: &Config, nic: &mut N) {
        let Flow { id, size, tag, .. } = self.flow;
        let offset = self.ready.expect("it may send");
        let payload = (size - offset).min(config.mss.into()) as u32;
        let data = Header {
            src: nic.host(),
            flow: id,
            kind: Kind::Data {
                offset,
                payload,
                size,
                tag,
            },
            left: nic.now(),
            telemetry: self.congestion.stamp(Progress { offset, size }),
        };
        let packet = Packet {
            entropy: id,
            class,
            ecn: Ecn::Ect,
            ..Packet::new(
                self.dst,
                nic.address(port),
                config.header_size + payload,
                data,
            )
        };
        self.sent += 1;
        if offset == self.next {
            self.next += u64::from(payload);
        } else if let Some(recovery) = &mut self.recovery {
            recovery.next += 1;
        }
        let gap = self.congestion.rate(nic.now()).time(packet.bytes.into());
        self.last = (nic.now(), packet.bytes, gap);
        nic.send(port, packet);
    }

    /// the first byte of the packet it may send: one that is lost, or a new one if its window
    /// is open
    fn next_packet(&mut self, config: &Config) -> Option<u64> {
        if let Some(recovery) = &mut self.recovery {
            while self.acknowledged.has(recovery.next) {
                recovery.next += 1;
            }
            let next = recovery.next;
            if next < self.acknowledged.end() || next == recovery.first {
                return Some(next * u64::from(config.mss));
            }
        }
        let flight = self.next - self.unacknowledged;
        let open = (self.congestion.window()).is_none_or(|window| flight < window)
            && (config.irn).is_none_or(|irn| self.in_flight(config) < irn.bdp_cap.into());
        (self.next < self.flow.size && open).then_some(self.next)
    }

    /// IRN: takes in an ACK, or a NACK for the packet of byte `arrived`. whether that is news
    fn selectively(&mut self, arrived: Option<u64>, config: &Config) -> bool {
        while self.acknowledged.next() * u64::from(config.mss) < self.unacknowledged {
            self.acknowledged.insert(self.acknowledged.next());
        }
        let ended = |recovery: &Recovery| self.acknowledged.next() >= recovery.until;
        if self.recovery.as_ref().is_some_and(ended) {
            self.recovery = None;
        }
        arrived.is_some_and(|arrived| self.acknowledged.insert(psn(arrived, config)))
    }

    fn rto(&self, config: &Config) -> Option<Duration> {
        let few = (config.irn).filter(|irn| self.in_flight(config) <= irn.rto_low_packets.into());
        few.map(|irn| irn.rto_low).or(config.rto)
    }

    /// when the timer goes off, if nothing is sent or acknowledged until then
    fn due(&self, rto: Duration) -> Time {
        self.progress.max(self.last.0) + rto
    }

    /// in packets
    fn in_flight(&self, config: &Config) -> u64 {
        (self.next - self.unacknowledged).div_ceil(config.mss.into())
    }

    /// when its rate lets it send the next packet
    fn paced(&mut self, now: Time, reschedule: bool) -> Time {
        let (left, bytes, gap) = self.last;
        match reschedule {
            true => left + self.congestion.rate(now).time(bytes.into()),
            false => left + gap,
        }
    }

    /// after a NACK or a timeout
    fn recover<N: Nic<Roce<C>>>(&mut self, config: &Config, nic: &mut N) {
        let (flow, to) = (self.flow.id, self.unacknowledged);
        match config.irn {
            None => self.next = to,
            Some(_) => {
                let first = psn(to, config);
                self.recovery = Some(Recovery {
                    first,
                    until: first + self.in_flight(config),
                    next: first,
                });
            }
        }
        self.congestion.on_loss(nic.now());
        nic.record(|| Record::GoBackN { flow, to });
    }
}

impl<C: CongestionControl> Transport for Roce<C> {
    type Header = Header<C::Telemetry>;
    type Timer = Timer;
    type Record = Record;

    const USES_FLOW_CLASS: bool = true;
    const USES_FLOW_PORT: bool = true;
    const HANDLES_INIT: bool = false;

    fn max_ports(&self) -> Option<u32> {
        Some(u32::MAX)
    }

    fn start<N: Nic<Roce<C>>>(&mut self, flow: Flow, nic: &mut N) {
        // `psn` and `sent` count them
        let _ = flow.packets(self.config.mss);
        let port = port_of(&flow, nic);
        let dst = resolve(nic, port, flow.dst);
        self.busy.resize(nic.ports() as usize, 0);
        let class = flow.class.unwrap_or_else(|| self.class(port));
        assert!(
            usize::from(class) < CLASSES,
            "flow {} is in class {class}, and a port has {CLASSES} at most",
            flow.id
        );
        let place = self.place(port, class).unwrap_or_else(|| {
            self.serving.push(Serving {
                port,
                class,
                turn: 0,
                wake: None,
                flows: Vec::new(),
            });
            self.serving.len() - 1
        });
        let start = nic.now();
        let mut congestion = self.congestion.clone();
        congestion.start(&Start {
            now: start,
            mss: self.config.mss,
            mtu: self.config.mss + self.config.header_size,
        });
        let mut sending = Sending {
            flow,
            start,
            unacknowledged: 0,
            next: 0,
            acknowledged: PsnSet::default(),
            recovery: None,
            ready: None,
            sent: 0,
            timeouts: 0,
            congestion,
            last: (start, 0, Duration::ZERO),
            progress: start,
            wake: Time::MAX,
            dst,
            serving: place,
        };
        if let Some(rto) = sending.rto(&self.config) {
            sending.wake = start + rto;
            nic.timer(rto, Timer::Rto(flow.id));
        }
        let at = sending.schedule(&self.config, start);
        self.sending.insert(flow.id, Box::new(sending));
        self.serving[place].note(flow.id, at);
        self.serve(place, nic);
    }

    fn receive<N: Nic<Roce<C>>>(
        &mut self,
        port: u32,
        packet: Packet<Header<C::Telemetry>>,
        nic: &mut N,
    ) {
        match packet.header.kind {
            Kind::Data {
                offset,
                payload,
                size,
                tag,
            } => self.data(port, packet, (offset, payload, size, tag), nic),
            Kind::Ack { expected, marked } => {
                self.acknowledged(packet.header, (expected, marked, None), nic);
            }
            Kind::Nack {
                expected,
                marked,
                arrived,
            } => {
                self.acknowledged(packet.header, (expected, marked, Some(arrived)), nic);
            }
            Kind::Notification => {
                let Header {
                    flow,
                    left,
                    telemetry,
                    ..
                } = packet.header;
                if let Some(sending) = self.sending.get_mut(&flow) {
                    (sending.congestion).on_notification(nic.now(), left, &telemetry);
                    let place = sending.serving;
                    let at = sending.schedule(&self.config, nic.now());
                    self.serving[place].note(flow, at);
                    self.serve(place, nic);
                }
            }
        }
    }

    fn timer<N: Nic<Roce<C>>>(&mut self, timer: Timer, nic: &mut N) {
        let now = nic.now();
        match timer {
            Timer::Pace(place) => self.serve(place as usize, nic),
            Timer::Rto(id) => {
                // unless another goes off sooner now
                let sending = self
                    .sending
                    .get_mut(&id)
                    .filter(|sending| sending.wake == now);
                let Some((sending, rto)) = sending.and_then(|sending| {
                    let rto = sending.rto(&self.config)?;
                    Some((sending, rto))
                }) else {
                    return;
                };
                let place = sending.serving;
                let flight = sending.next > sending.unacknowledged;
                let due = sending.due(rto);
                let expired = flight && due <= now;
                if expired {
                    sending.timeouts += 1;
                    sending.progress = now;
                    sending.recover(&self.config, nic);
                }
                sending.wake = if flight && !expired { due } else { now + rto };
                nic.timer(sending.wake - now, Timer::Rto(id));
                if expired {
                    let at = sending.schedule(&self.config, now);
                    self.serving[place].note(id, at);
                    self.serve(place, nic);
                }
            }
        }
    }

    fn port_idle<N: Nic<Roce<C>>>(&mut self, port: u32, nic: &mut N) {
        let mut left = self.busy[port as usize];
        // of one class alone it is known that its packet has gone
        let one = left & left.wrapping_sub(1) == 0;
        while left != 0 {
            let class = left.trailing_zeros() as u8;
            left &= left - 1;
            if one || nic.class_queue_length(port, class) == 0 {
                self.busy[port as usize] &= !(1 << class);
                let place = self.place(port, class).expect("it had a packet");
                self.serve(place, nic);
            }
        }
        let busy = self.busy[port as usize];
        if !one && busy != 0 {
            nic.notify_empty(port, Classes::from_bits(busy));
        }
    }
}

impl<T> Header<T> {
    pub fn is_data(&self) -> bool {
        matches!(self.kind, Kind::Data { .. })
    }

    /// of what a switch sends to the sender of this one. its congestion control gets
    /// `telemetry`
    pub fn notification(&self, telemetry: T) -> Header<T> {
        Header {
            src: self.src,
            flow: self.flow,
            kind: Kind::Notification,
            left: self.left,
            telemetry,
        }
    }
}

impl<T: TelemetryHeader> TelemetryHeader for Header<T> {
    #[inline(always)]
    fn add_hop(&mut self, port: u64, hop: HopMetadata) {
        if let Kind::Data { .. } = self.kind {
            self.telemetry.add_hop(port, hop);
        }
    }
}
