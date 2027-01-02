//! MPTCP (RFC 8684): a flow over several subflows, each with the sequence numbers, the window
//! and the loss recovery of a TCP connection. a subflow takes the next piece of the flow when
//! its window has room, so one on a faster path carries more. each has an entropy value of its
//! own, and hosts with several ports use them in turn.
//! simplified: no handshakes, all subflows are there from the start, and the flow as a whole
//! has no receive window

use super::congestion::{Algorithm, CongestionControl, Subflow};
use super::route::{Connection, Host};
use super::sender::Sender;
use super::{Flags, Rank, Receiver, Tcp, Tdn};
use crate::kernel::{Duration, Time};
use crate::model::app::ReceivedFlow;
use crate::model::checks::check_range;
use crate::model::classes::Classes;
use crate::model::directory::{Directory, HostId};
use crate::model::host::{Flow, Nic, Transport, ports_to, resolve};
use crate::model::packet::{Address, Ecn, Packet};
use crate::model::port::Admission;
use crate::model::program::Signal;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, VecDeque};

#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// of every subflow
    pub tcp: super::Config,
    /// of every flow
    pub subflows: u8,
    /// the entropy value of a flow's subflow, both by number, and so its path
    pub entropy: fn(u32, u8) -> u32,
    /// when the RTO of a subflow expires, others may send what it has in flight as well
    /// (RFC 8684, 3.3.6)
    pub reinjection: bool,
}

/// header of an MPTCP packet
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub struct Header {
    /// from 0 on
    pub subflow: u8,
    /// of the subflow. the last segment of a flow takes the sequence numbers of a full one
    pub tcp: super::Header,
    pub dss: Dss,
}

/// the data sequence signal: where the flow is
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Dss {
    Data {
        /// first payload byte carried
        seq: u64,
        len: u32,
        /// it carries the last byte of the flow
        fin: bool,
    },
    /// DATA_ACK: first byte not yet received
    Ack(u64),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub struct Timer {
    pub subflow: u8,
    pub tcp: super::Timer,
}

/// what a sender writes to the trace
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Record {
    Subflow(u8, super::Record),
    /// the last byte of a flow is acknowledged
    #[non_exhaustive]
    Completion {
        flow: u32,
        dst: HostId,
        size: u64,
        /// flow completion time: from `Transport::start` to the last DATA_ACK at the sender
        fct: Duration,
        /// of all subflows
        retransmits: u32,
        timeouts: u32,
    },
}

/// MPTCP at one host. `Algorithm::Lia` links the windows of the subflows. with any other each
/// has a window of its own (uncoupled)
#[derive(Clone)]
pub struct Mptcp<C = Algorithm> {
    config: Config,
    /// what every subflow starts with
    congestion: C,
    /// by `Flow::id`
    outgoing: BTreeMap<u32, Outgoing<C>>,
    /// by sender and `Flow::id`
    incoming: BTreeMap<(HostId, u32), Incoming>,
    /// the flows that have arrived, and their size
    arrived: BTreeMap<(HostId, u32), u64>,
    /// of the flow at hand. kept for its memory
    subflows: Vec<Subflow>,
}

#[derive(Clone)]
struct Outgoing<C> {
    flow: Flow,
    start: Time,
    /// first byte that no subflow has taken, and first byte not yet received
    next: u64,
    una: u64,
    /// pieces for any subflow but the one that has them in flight
    again: VecDeque<(u8, Piece)>,
    subflows: Vec<Lane<C>>,
}

#[derive(Clone)]
struct Lane<C> {
    sender: Subsender<C>,
    /// what its segments carry, from the first that is not acknowledged on
    pieces: VecDeque<Piece>,
    /// number of that segment, and of the first that no other subflow has been given
    first: u64,
    fresh: u64,
    /// port of this host
    port: u32,
    entropy: u32,
}

/// a subflow keeps its path
type Subsender<C> = Sender<C, ()>;

/// payload of one segment
#[derive(Clone, Copy)]
struct Piece {
    seq: u64,
    len: u32,
}

#[derive(Clone)]
struct Incoming {
    /// each with the port its segments come in at, and where from
    subflows: BTreeMap<u8, (Receiver, u32, Address)>,
    /// of the flow. nothing here is delayed
    data: Receiver,
}

/// the host below one subflow, whose TCP knows of one port
struct Below<'a, N> {
    nic: &'a mut N,
    subflow: u8,
    port: u32,
    end: End<'a>,
}

enum End<'a> {
    Sender {
        pieces: &'a VecDeque<Piece>,
        first: u64,
        entropy: u32,
        /// the size of the flow
        size: u64,
    },
    /// first byte of the flow not yet received
    Receiver(u64),
}

impl<N> Below<'_, N> {
    fn wrap(&self, packet: Packet<super::Header>) -> Packet<Header> {
        let mut tcp = packet.header;
        let dss = match &self.end {
            End::Receiver(ack) => Dss::Ack(*ack),
            End::Sender {
                pieces,
                first,
                entropy,
                size,
            } => {
                let super::Header::Data {
                    seq, len, flags, ..
                } = &mut tcp
                else {
                    unreachable!("a sender sends data")
                };
                // a subflow goes on as long as its flow does
                *flags = Flags::new(false, flags.cwr());
                let len = u32::from(*len);
                let piece = pieces[(*seq / u64::from(len) - first) as usize];
                let dss = Dss::Data {
                    seq: piece.seq,
                    len: piece.len,
                    fin: piece.seq + u64::from(piece.len) == *size,
                };
                return Packet {
                    bytes: packet.bytes - len + piece.len,
                    entropy: *entropy,
                    ..packet.with(self.segment(tcp, dss))
                };
            }
        };
        packet.with(self.segment(tcp, dss))
    }

    fn segment(&self, tcp: super::Header, dss: Dss) -> Header {
        Header {
            subflow: self.subflow,
            tcp,
            dss,
        }
    }
}

impl<C: CongestionControl, N: Nic<Mptcp<C>>> Nic<Tcp<C>> for Below<'_, N> {
    const HAS_DUPLICATES: bool = N::HAS_DUPLICATES;

    fn now(&self) -> Time {
        self.nic.now()
    }
    fn host(&self) -> HostId {
        self.nic.host()
    }
    fn ports(&self) -> u32 {
        1
    }
    fn address(&self, _: u32) -> Address {
        self.nic.address(self.port)
    }
    fn directory(&self) -> &Directory {
        self.nic.directory()
    }
    fn send(&mut self, _: u32, packet: Packet<super::Header>) -> Admission {
        self.nic.send(self.port, self.wrap(packet))
    }
    fn reply(&mut self, _: u32, packet: Packet<super::Header>) -> Admission {
        self.nic.reply(self.port, self.wrap(packet))
    }
    fn signal(&self) -> Option<Signal> {
        self.nic.signal()
    }
    fn queue_length(&self, _: u32) -> u64 {
        self.nic.queue_length(self.port)
    }
    fn class_queue_length(&self, _: u32, class: u8) -> u64 {
        self.nic.class_queue_length(self.port, class)
    }
    fn is_up(&self, _: u32) -> bool {
        self.nic.is_up(self.port)
    }
    fn notify_idle(&mut self, _: u32) {
        self.nic.notify_idle(self.port);
    }
    fn notify_empty(&mut self, _: u32, classes: Classes) {
        self.nic.notify_empty(self.port, classes);
    }
    fn timer(&mut self, delay: Duration, tcp: super::Timer) {
        let subflow = self.subflow;
        self.nic.timer(delay, Timer { subflow, tcp });
    }
    fn record(&mut self, record: impl Fn() -> super::Record) {
        let subflow = self.subflow;
        self.nic.record(|| Record::Subflow(subflow, record()));
    }
    fn sent(&mut self, _: Flow) {}
    fn received(&mut self, _: ReceivedFlow) {}
}

impl<C: CongestionControl> Lane<C> {
    fn below<'a, N>(
        &'a mut self,
        (subflow, size): (u8, u64),
        nic: &'a mut N,
    ) -> (&'a mut Subsender<C>, Below<'a, N>) {
        let end = End::Sender {
            pieces: &self.pieces,
            first: self.first,
            entropy: self.entropy,
            size,
        };
        let port = self.port;
        let below = Below {
            nic,
            subflow,
            port,
            end,
        };
        (&mut self.sender, below)
    }

    fn seen(&self) -> Subflow {
        Subflow {
            window: self.sender.settled_window(),
            srtt: self.sender.srtt(),
        }
    }
}

impl<C: CongestionControl> Outgoing<C> {
    /// the next piece for a subflow, if there is one
    fn take(&mut self, subflow: u8, mss: u32) -> Option<Piece> {
        let una = self.una;
        (self.again).retain(|(_, piece)| piece.seq + u64::from(piece.len) > una);
        let again = self.again.iter().position(|(of, _)| *of != subflow);
        if let Some((_, piece)) = again.and_then(|at| self.again.remove(at)) {
            return Some(piece);
        }
        let len = u64::from(mss).min(self.flow.size - self.next) as u32;
        let seq = self.next;
        self.next += u64::from(len);
        (len > 0).then_some(Piece { seq, len })
    }

    /// has a subflow send what its window has room for
    fn push<N: Nic<Mptcp<C>>>(&mut self, subflow: u8, config: &super::Config, nic: &mut N) {
        let at = (subflow, self.flow.size);
        while self.subflows[usize::from(subflow)]
            .sender
            .is_short_of_data(config)
            && let Some(piece) = self.take(subflow, config.mss)
        {
            let lane = &mut self.subflows[usize::from(subflow)];
            lane.pieces.push_back(piece);
            lane.sender.extend(config.mss.into());
            let (sender, mut below) = lane.below(at, nic);
            let (nic, paths) = (&mut below, &mut ());
            sender.fill(config, false, &mut Host { nic, paths });
        }
    }

    /// what `subflow` has in flight goes to the others too, once
    fn reinject<N: Nic<Mptcp<C>>>(&mut self, subflow: u8, config: &super::Config, nic: &mut N) {
        let lane = &mut self.subflows[usize::from(subflow)];
        let known = lane.fresh.saturating_sub(lane.first) as usize;
        let pieces = lane.pieces.iter().skip(known);
        self.again.extend(pieces.map(|piece| (subflow, *piece)));
        lane.fresh = lane.first + lane.pieces.len() as u64;
        for other in (0..self.subflows.len() as u8).filter(|other| *other != subflow) {
            self.push(other, config, nic);
        }
    }
}

impl Config {
    /// with reinjection, and an entropy value for each of 256 subflows of a flow
    pub const fn new(tcp: super::Config, subflows: u8) -> Config {
        Config {
            tcp,
            subflows,
            entropy: |flow, subflow| flow << 8 | u32::from(subflow),
            reinjection: true,
        }
    }
}

impl<C: CongestionControl> Mptcp<C> {
    /// every subflow starts with a copy of `congestion`
    #[track_caller]
    pub fn new(config: Config, congestion: C) -> Mptcp<C> {
        let tcp = &config.tcp;
        tcp.check();
        check_range("subflows", config.subflows, 1..);
        let alien = [
            (
                tcp.persistent_connections.is_some(),
                "persistent_connections",
            ),
            (tcp.handshake.is_some(), "a handshake"),
            (tcp.tdns > 1, "more tdns than 1"),
            (tcp.rank != Rank::None, "a rank"),
            (tcp.probe_mode_after.is_some(), "probe_mode_after"),
            (!tcp.demotion_thresholds.is_empty(), "demotion_thresholds"),
            (tcp.protective_reroute, "protective_reroute"),
        ];
        for (is_set, name) in alien {
            assert!(!is_set, "tcp has {name}, which MPTCP is not written for");
        }
        Mptcp {
            config,
            congestion,
            outgoing: BTreeMap::new(),
            incoming: BTreeMap::new(),
            arrived: BTreeMap::new(),
            subflows: Vec::new(),
        }
    }

    /// in bytes, of a flow it sends, by subflow
    pub fn cwnd(&self, flow: u32) -> impl Iterator<Item = u64> {
        self.lanes(flow).map(|lane| lane.sender.path.cwnd)
    }

    /// bytes acknowledged by each subflow of a flow it sends
    pub fn subflow_una(&self, flow: u32) -> impl Iterator<Item = u64> {
        self.lanes(flow).map(|lane| lane.sender.snd_una)
    }

    fn lanes(&self, flow: u32) -> impl Iterator<Item = &Lane<C>> {
        let outgoing = self.outgoing.get(&flow).into_iter();
        outgoing.flat_map(|outgoing| &outgoing.subflows)
    }

    /// bytes of a flow it sends that have arrived with no gap before them
    pub fn snd_una(&self, flow: u32) -> Option<u64> {
        Some(self.outgoing.get(&flow)?.una)
    }

    fn on_data<N: Nic<Mptcp<C>>>(&mut self, port: u32, packet: Packet<Header>, nic: &mut N) {
        let Header { subflow, tcp, dss } = packet.header;
        let (Dss::Data { seq, len, fin }, super::Header::Data { flow, tag, .. }) = (dss, tcp)
        else {
            return;
        };
        let Some(src) = nic.directory().host(packet.src) else {
            return;
        };
        let (config, key) = (&self.config, (src, flow));
        let end = seq + u64::from(len);
        let mut below = Below {
            nic,
            subflow,
            port,
            end: End::Receiver(0),
        };
        let incoming = match self.incoming.entry(key) {
            Entry::Occupied(known) => known.into_mut(),
            Entry::Vacant(new) => match self.arrived.get(&key) {
                // all of the flow is here, so all of the subflow
                Some(size) => {
                    below.end = End::Receiver(*size);
                    acknowledge(&config.tcp, &packet, &mut below);
                    return;
                }
                None => new.insert(Incoming {
                    subflows: BTreeMap::new(),
                    data: Receiver::new(0),
                }),
            },
        };
        if fin {
            incoming.data.fin = Some(end);
        }
        incoming.data.take(seq, end);
        let received = incoming.data.rcv_nxt;
        below.end = End::Receiver(received);
        let new = (Receiver::new(packet.entropy), port, packet.src);
        let at = incoming.subflows.entry(subflow).or_insert(new);
        (at.1, at.2) = (port, packet.src);
        let segment = packet.with(tcp);
        let paths = &mut ();
        let mut host = Host {
            nic: &mut below,
            paths,
        };
        at.0.on_data(&config.tcp, &segment, Tdn(0), &mut host);
        if incoming.data.fin == Some(received) {
            // no ACK is delayed any longer
            for (subflow, (receiver, port, src)) in &mut incoming.subflows {
                (host.nic.subflow, host.nic.port) = (*subflow, *port);
                if let Some(delayed) = &mut receiver.delayed {
                    delayed.due = Nic::<Mptcp<C>>::now(&*host.nic.nic);
                    receiver.on_delayed_ack(&config.tcp, (*src, flow), Tdn(0), &mut host);
                }
            }
            self.incoming.remove(&key);
            self.arrived.insert(key, received);
            nic.received(ReceivedFlow::new(src, flow, tag));
        }
    }

    fn on_ack<N: Nic<Mptcp<C>>>(&mut self, packet: Packet<Header>, nic: &mut N) {
        let Header { subflow, tcp, dss } = packet.header;
        let (Dss::Ack(ack), super::Header::Ack { flow, .. }) = (dss, tcp) else {
            return;
        };
        let Some(outgoing) = self.outgoing.get_mut(&flow) else {
            return;
        };
        let config = &self.config.tcp;
        self.subflows.clear();
        (self.subflows).extend(outgoing.subflows.iter().map(Lane::seen));
        outgoing.una = outgoing.una.max(ack);
        let lane = &mut outgoing.subflows[usize::from(subflow)];
        lane.sender.path.congestion.on_subflows(&self.subflows);
        let (sender, mut below) = lane.below((subflow, outgoing.flow.size), nic);
        let (nic_below, paths) = (&mut below, &mut ());
        let mut host = Host {
            nic: nic_below,
            paths,
        };
        sender.on_ack(config, tcp, &mut host);
        while lane.first < lane.sender.snd_una / u64::from(config.mss) {
            lane.pieces.pop_front();
            lane.first += 1;
        }
        if outgoing.una < outgoing.flow.size {
            return outgoing.push(subflow, config, nic);
        }
        let of = |count: fn(&Subsender<C>) -> u32| {
            let counts = outgoing.subflows.iter().map(|lane| count(&lane.sender));
            counts.sum()
        };
        let done = Record::Completion {
            flow,
            dst: outgoing.flow.dst,
            size: outgoing.flow.size,
            fct: nic.now() - outgoing.start,
            retransmits: of(|sender| sender.retransmits),
            timeouts: of(|sender| sender.timeouts),
        };
        nic.record(|| done);
        nic.sent(outgoing.flow);
        self.outgoing.remove(&flow);
    }
}

/// answers a segment of a flow that has arrived in full
fn acknowledge<C: CongestionControl>(
    config: &super::Config,
    packet: &Packet<Header>,
    nic: &mut impl Nic<Tcp<C>>,
) {
    let super::Header::Data {
        flow, seq, len, ts, ..
    } = packet.header.tcp
    else {
        return;
    };
    let ack = super::Header::Ack {
        flow,
        ack: seq + u64::from(len),
        sack: (0, 0),
        ts_echo: ts,
        ece: packet.ecn == Ecn::Ce,
        tdn: Tdn(0),
    };
    let paths = &mut ();
    let to = (packet.src, flow, packet.entropy);
    super::send_ack(config, to, ack, &mut Host { nic, paths });
}

impl<C: CongestionControl> Transport for Mptcp<C> {
    type Header = Header;
    type Timer = Timer;
    type Record = Record;

    const USES_FLOW_CLASS: bool = true;
    const HANDLES_INIT: bool = false;

    fn max_ports(&self) -> Option<u32> {
        Some(u32::MAX)
    }

    fn start<N: Nic<Mptcp<C>>>(&mut self, flow: Flow, nic: &mut N) {
        let (config, count) = (&self.config.tcp, u32::from(self.config.subflows));
        let ports = ports_to(nic, flow.dst);
        let start = nic.now();
        let mut lane = |subflow: u32| {
            let port = ports.get(subflow as usize % ports.len().max(1));
            let port = port.copied().unwrap_or(0);
            let dst = resolve(nic, port, flow.dst);
            // it gets its data piece by piece
            let nothing = Flow { size: 0, ..flow };
            let congestion = self.congestion.clone();
            let entropy = (self.config.entropy)(flow.id, subflow as u8);
            let mut below = Below {
                nic,
                subflow: subflow as u8,
                port,
                end: End::Receiver(0),
            };
            let (nic, paths) = (&mut below, &mut ());
            let connection = Connection::new(&nothing, dst, config, &mut Host { nic, paths });
            let now = Nic::<Mptcp<C>>::now(&*below.nic);
            Lane {
                sender: Sender::new(config, congestion, (nothing, dst), connection, now),
                pieces: VecDeque::new(),
                first: 0,
                fresh: 0,
                port,
                entropy,
            }
        };
        let mut outgoing = Outgoing {
            flow,
            start,
            next: 0,
            una: 0,
            again: VecDeque::new(),
            subflows: (0..count).map(&mut lane).collect(),
        };
        for subflow in 0..self.config.subflows {
            outgoing.push(subflow, config, nic);
        }
        self.outgoing.insert(flow.id, outgoing);
    }

    fn receive<N: Nic<Mptcp<C>>>(&mut self, port: u32, packet: Packet<Header>, nic: &mut N) {
        match packet.header.dss {
            Dss::Data { .. } => self.on_data(port, packet, nic),
            Dss::Ack(_) => self.on_ack(packet, nic),
        }
    }

    fn timer<N: Nic<Mptcp<C>>>(&mut self, Timer { subflow, tcp }: Timer, nic: &mut N) {
        let config = &self.config.tcp;
        match tcp {
            super::Timer::Rto { flow } | super::Timer::Pace { flow } => {
                let Some(outgoing) = self.outgoing.get_mut(&flow) else {
                    return;
                };
                let lane = &mut outgoing.subflows[usize::from(subflow)];
                let before = lane.sender.timeouts;
                let (sender, mut below) = lane.below((subflow, outgoing.flow.size), nic);
                let paths = &mut ();
                let mut host = Host {
                    nic: &mut below,
                    paths,
                };
                match tcp {
                    super::Timer::Pace { .. } => sender.on_pace_timer(config, &mut host),
                    _ => sender.on_timer(config, &mut host),
                }
                let expired = lane.sender.timeouts > before;
                outgoing.push(subflow, config, nic);
                if expired && self.config.reinjection {
                    outgoing.reinject(subflow, config, nic);
                }
            }
            super::Timer::DelayedAck { src, flow } => {
                let from = nic.directory().host(src);
                let Some(incoming) = from.and_then(|from| self.incoming.get_mut(&(from, flow)))
                else {
                    return;
                };
                let Some((receiver, port, _)) = incoming.subflows.get_mut(&subflow) else {
                    return;
                };
                let mut below = Below {
                    nic,
                    subflow,
                    port: *port,
                    end: End::Receiver(incoming.data.rcv_nxt),
                };
                let (nic, paths) = (&mut below, &mut ());
                receiver.on_delayed_ack(config, (src, flow), Tdn(0), &mut Host { nic, paths });
            }
        }
    }
}
