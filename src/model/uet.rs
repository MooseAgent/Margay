//! the Ultra Ethernet transport (UE 1.1), its unordered delivery (RUD), with what MRC adds
//! against failed paths and ports.
//! everything one host sends another is one PDC, one flow after the other (3.5.8.1). PDS numbers
//! its packets and repairs loss: coalesced ACKs with a SACK bitmap, a NACK for a packet that
//! arrives trimmed, an RTO. CMS limits what it sends, by a window at the sender (NSCC),
//! credit from the receiver (RCCC) or both, and a `PathSelection` gives each packet an entropy
//! value (EV), which picks the path. with several ports it sends on every plane: an idle port
//! takes the next packet.
//! simplified: a PDC is there from its first packet on and never fails, and a receiver
//! answers at once, so its service time is zero. every PDC has a CCC of its own.
//! not written: TFC, ROD

mod ccc;
mod congestion;
pub mod nscc;
pub mod rccc;

pub use congestion::{CongestionControl, Feedback, NackCause, Start};
pub use nscc::Nscc;

use super::app::ReceivedFlow;
use super::checks::{
    DAY, check_class, check_control, check_range, check_sizes, check_span, check_wait,
};
use super::classes::{CLASSES, Classes};
use super::directory::{Directory, HostId};
use super::host::{Flow, Nic, Transport, ports_to, resolve};
use super::packet::{Address, Ecn, Packet, Trim};
use super::paths::{self, Endpoint, Fate, Kind, Outgoing, PathSelection, Probed, Route, Spray};
use super::peers::{Peer, Peers};
use super::program::telemetry::{HopMetadata, TelemetryHeader};
use super::psn::{PsnSet, nearest};
use crate::bits::{lowest, ones};
use crate::kernel::{Duration, Time};
use ccc::Ccc;
use rccc::Pacer;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::convert::Infallible;
use std::marker::PhantomData;
use std::sync::Arc;

/// `presets::ue_1_1` has the standard's defaults
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Config {
    /// payload bytes of a full packet
    pub mss: u32,
    /// header bytes of a packet with data, and all of any other packet
    pub header_size: u32,
    /// traffic class of data, and of data sent again. everything else goes in class 0. a flow with
    /// a class of its own has all its data in that
    pub class: u8,
    pub rtx_class: u8,
    /// receivers give credit. the port that faces one is not to mark then (3.6.14)
    pub rccc: Option<rccc::Config>,
    /// PSN of the first packet of a PDC, the same at all hosts. the standard has a random one
    pub start_psn: u32,
    /// a receiver ACKs once this many bytes have arrived since its last ACK
    pub ack_gen_trigger: u32,
    /// and counts a packet for at least this many
    pub ack_gen_min_pkt_add: u32,
    /// a packet with no ACK or NACK this long after it was sent is taken for lost
    pub rto: Duration,
    /// times the RTO may double while packets time out and nothing is acknowledged
    pub rto_doublings: u32,
    /// `None`: only a NACK and the RTO find a loss
    pub early_loss: Option<EarlyLoss>,
    /// how often a sender tries a port that the receiver says is down. longer than an RTT
    pub probe_interval: Duration,
}

impl Config {
    /// nominal bytes of a full packet
    fn packet(&self) -> u32 {
        self.mss + self.header_size
    }

    /// the class of data that is sent again, of flows in a class
    fn rtx_class_of(&self, class: u8) -> u8 {
        match class == self.class {
            true => self.rtx_class,
            false => class,
        }
    }
}

/// how a loss is found before its RTO (3.5.15.4, which leaves the method open)
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct EarlyLoss {
    /// a packet is lost if a SACK lacks it that was caused by one sent this much later.
    /// longer than the delays of two paths differ
    pub reordering_window: Duration,
    /// a sender with packets not acknowledged asks for a SACK this long after the last one
    /// left, and again after as long
    pub tail_loss_time: Duration,
}

/// header of a PDS packet. `src` is the host that sent it. with the host it is for and `class`,
/// the traffic class of the data, it names the PDC. a PSN counts the packets of a PDC from
/// `Config::start_psn` on, and goes on from 0 after 2^32 - 1. `M`: `PathSelection::Message`. `T`:
/// `CongestionControl::Telemetry`
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Header<M = Infallible, T = ()> {
    Request(Request<T>),
    Ack(Ack<T>),
    Nack(Nack<T>),
    Probe(Probe),
    Credit(Credit),
    CreditRequest(CreditRequest),
    /// of no PDC
    Paths(paths::Header<M>),
}

/// the path of a packet, as its sender names it. the answer returns it
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub struct Path {
    /// at the sender and at the receiver: the plane
    pub port: u8,
    /// index of the EV
    pub ev: u16,
}

/// data
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub struct Request<T = ()> {
    pub src: HostId,
    pub class: u8,
    pub psn: u32,
    /// `Flow::id`, and how many packets that flow has
    pub flow: u32,
    pub packets: u32,
    pub payload: u32,
    pub path: Path,
    /// the entropy value it left with. with source routing switches use it up
    pub entropy: u32,
    /// RCCC: all the credit its sender wants so far, in units of 256 bytes
    pub credit_target: u32,
    /// asks for an ACK at once
    pub ack_request: bool,
    /// sent before
    pub is_retransmission: bool,
    /// `Flow::tag`
    pub tag: u64,
    pub telemetry: T,
}

/// the packet that caused an answer
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub struct Trigger {
    /// its PSN, or `Probe::sent`
    pub psn: u32,
    pub path: Path,
    /// it came with ECN-CE
    pub marked: bool,
    pub is_retransmission: bool,
    /// it is a probe
    pub is_probe: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub struct Ack<T = ()> {
    pub src: HostId,
    pub class: u8,
    pub trigger: Trigger,
    /// every PSN below has arrived
    pub cack_psn: u32,
    /// a multiple of 64. bit `i` of `sack_bitmap`: PSN `sack_psn + i` has arrived
    pub sack_psn: u32,
    pub sack_bitmap: u64,
    /// bytes arrived on the PDC, in units of 256, rounded up
    pub rcvd_bytes: u32,
    /// a bit per port of `src`: its link is down
    pub down: u16,
    /// what the packet that caused it had collected, and nothing if that was a probe
    pub telemetry: T,
}

/// `trigger` arrived trimmed
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub struct Nack<T = ()> {
    pub src: HostId,
    pub class: u8,
    pub trigger: Trigger,
    /// trimmed by the port that faces the receiver
    pub last_hop: bool,
    /// as of an `Ack`
    pub telemetry: T,
}

/// asks for an ACK, and so whether its path works. it has no PSN
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub struct Probe {
    pub src: HostId,
    pub class: u8,
    /// when it left, in ns and modulo 2^32
    pub sent: u32,
    /// the SACK is to have this PSN
    pub psn: u32,
    pub path: Path,
    pub entropy: u32,
}

/// Credit CP
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub struct Credit {
    pub src: HostId,
    pub class: u8,
    /// all that `src` has given the PDC so far, in units of 256 bytes
    pub given: u32,
}

/// Credit Request CP
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub struct CreditRequest {
    pub src: HostId,
    pub class: u8,
    /// as in a `Request`
    pub credit_target: u32,
    pub entropy: u32,
}

/// `T`: `PathSelection::Timer`
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Timer<T = Infallible> {
    /// of the PDC to a host: an RTO or `EarlyLoss::tail_loss_time` is over
    Loss { dst: HostId, class: u8 },
    /// of the PDC to a host: `Config::probe_interval` is over
    Probe { dst: HostId, class: u8 },
    /// the next Credit CP of a class may leave
    Credit { class: u8 },
    /// of the path selection, for the PDC to `dst` at a port
    Connection {
        dst: HostId,
        class: u8,
        port: u8,
        timer: T,
    },
    /// of the path selection, for none
    Paths(T),
}

/// written by a sender when every packet of a flow is acknowledged
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub struct Completion {
    pub flow: u32,
    pub dst: HostId,
    pub size: u64,
    /// flow completion time: from `Transport::start` to the last ACK at the sender
    pub fct: Duration,
    /// packets sent again
    pub retransmits: u32,
    /// packets NACKed: they arrived trimmed
    pub trimmed: u32,
    /// packets taken for lost after an RTO
    pub timeouts: u32,
    /// packets taken for lost by `EarlyLoss`
    pub missed: u32,
}

/// UET at one host
#[derive(Clone)]
pub struct Uet<C: CongestionControl = Nscc, P: PathSelection = Spray> {
    config: Arc<Config>,
    /// for the next PDC
    congestion: C,
    paths: P,
    /// the PDCs it sends on, by receiver and class
    senders: Peers<Sender<C, P>>,
    /// the PDCs it receives on, by sender and class
    receivers: Peers<Receiver>,
    /// the credit for them, by class
    granting: Vec<Granting>,
    /// by class, the first of the port first
    serving: Vec<Serving>,
    /// a bit per port: its link is down
    down: u16,
}

/// how the PDCs of one class take turns
#[derive(Clone)]
struct Serving {
    class: u8,
    /// those that may send, in the order of their turns
    ready: VecDeque<Peer>,
    /// the port whose turn it is
    turn: u32,
    /// a bit per port: it has a packet of theirs, and will say when that has left
    busy: u16,
    /// a bit per port: that packet is in the class of what is sent again
    again: u16,
}

/// the credit for the PDCs of one class
#[derive(Clone)]
struct Granting {
    class: u8,
    pacer: Pacer,
    /// a `Timer::Credit` is pending
    pacing: bool,
}

#[derive(Clone)]
struct Sender<C, P: PathSelection> {
    /// the receiver
    peer: Peer,
    /// flows not acknowledged in full, in the order of their ids
    flows: VecDeque<Sending>,
    /// so many of these have sent each packet once. the next is in progress
    begun: usize,
    acked: PsnSet,
    /// lowest PSN not acknowledged: the packet of `sent[0]`
    una: u64,
    /// the packets from `una` on that were sent
    sent: VecDeque<Sent>,
    /// to send again, lowest first
    rtx: BTreeSet<u64>,
    /// of the packets that left once the lowest PSN that may be in flight. they left in the
    /// order of their PSNs
    fresh: u64,
    /// the transmissions of those sent again, oldest first: when, and which PSN
    again: VecDeque<(Time, u64)>,
    /// when the last packet or probe left
    last: Time,
    /// when the `Timer::Loss` that counts is due. others may still come
    timer: Option<Time>,
    /// how often the RTO is doubled now
    backoff: u32,
    ccc: Ccc<C>,
    /// the receiver's count when last heard
    rcvd_bytes: u32,
    planes: Box<[Plane<P>]>,
    /// a bit per plane: the receiver's link is down there, as it last said
    peer_down: u16,
    /// in `Uet::ready`
    queued: bool,
    /// a `Timer::Probe` is pending
    probing: bool,
}

#[derive(Clone)]
struct Plane<P: PathSelection> {
    /// where the receiver attaches
    to: Address,
    /// the number of its port there, if it has one
    there: Option<u32>,
    /// of the path selection. none on a port that does not lead to the receiver
    connection: Option<P::Connection>,
}

/// what the path selection of a host may do, in a call about a connection or about none
struct HostEndpoint<'a, C, N> {
    nic: &'a mut N,
    config: &'a Config,
    of: Option<Of>,
    transport: PhantomData<C>,
}

fn endpoint<'a, C, N>(
    nic: &'a mut N,
    config: &'a Config,
    of: Option<Of>,
) -> HostEndpoint<'a, C, N> {
    HostEndpoint {
        nic,
        config,
        of,
        transport: PhantomData,
    }
}

/// a PDC at a port
#[derive(Clone, Copy)]
struct Of {
    peer: Peer,
    port: u32,
    to: Address,
    una: u64,
    has_data: bool,
}

/// a flow at its sender
#[derive(Clone)]
struct Sending {
    flow: Flow,
    start: Time,
    /// the PSN of its first packet, those of the others follow. `u64::MAX`: none has left
    first: u64,
    packets: u32,
    /// packets that left at least once
    sent: u32,
    acked: u32,
    retransmits: u32,
    trimmed: u32,
    timeouts: u32,
    missed: u32,
}

#[derive(Clone, Copy)]
struct Sent {
    /// of its last transmission, as is `path`
    at: Time,
    path: Path,
    /// times sent again: 2 stands for more
    again: u8,
    /// in `Sender::rtx`
    lost: bool,
}

impl Sending {
    /// bytes that its packet number `packet` carries
    #[inline(always)]
    fn payload(&self, packet: u64, mss: u32) -> u32 {
        let before = packet * u64::from(mss);
        (self.flow.size - before).min(mss.into()) as u32
    }
}

#[derive(Clone)]
struct Receiver {
    arrived: PsnSet,
    /// the flow of the last packet, and how many of its packets have arrived. and the others with
    /// packets still to come
    flow: (u32, u32),
    flows: BTreeMap<u32, u32>,
    /// nominal bytes of the packets accepted
    rcvd_bytes: u64,
    ack_gen_count: u64,
    /// word of `arrived` for the next SACK
    sack: u64,
    /// an ACK was asked for while packets were missing. the packets to come may not ask
    owed: bool,
}

/// how much further than `before` a count is that wraps, unless it is an earlier one
fn since(count: u32, before: u32) -> Option<u32> {
    let ahead = count.wrapping_sub(before);
    (ahead < 1 << 31).then_some(ahead)
}

/// a time as a probe and its answer carry it
fn stamp(time: Time) -> u32 {
    (time.as_ps() / 1_000) as u32
}

/// the last time up to `now` with this stamp, to the nanosecond
fn stamped(stamp: u32, now: Time) -> Time {
    let ago = self::stamp(now).wrapping_sub(stamp);
    Time::from_ps((now.as_ps() / 1_000 - u64::from(ago)) * 1_000)
}

/// the place of `port` in a set of ports
fn bit(port: u32) -> u16 {
    1u16.checked_shl(port).expect("at most 16 ports")
}

impl<M, T: TelemetryHeader> TelemetryHeader for Header<M, T> {
    #[inline(always)]
    fn add_hop(&mut self, port: u64, hop: HopMetadata) {
        if let Header::Request(request) = self {
            request.telemetry.add_hop(port, hop);
        }
    }
}

/// a packet without data
fn control<M, T>(
    config: &Config,
    (src, dst): (Address, Address),
    entropy: u32,
    header: Header<M, T>,
) -> Packet<Header<M, T>> {
    Packet {
        entropy,
        ..Packet::new(dst, src, config.header_size, header)
    }
}

impl<C: CongestionControl, P: PathSelection, N: Nic<Uet<C, P>>> Endpoint<P>
    for HostEndpoint<'_, C, N>
{
    fn now(&self) -> Time {
        self.nic.now()
    }

    fn host(&self) -> HostId {
        self.nic.host()
    }

    fn directory(&self) -> &Directory {
        self.nic.directory()
    }

    fn has_data(&self) -> bool {
        self.of.is_some_and(|of| of.has_data)
    }

    /// for a PDC a Probe CP, whose ACK has a SACK too
    fn probe(&mut self, port: u32, to: HostId, path: paths::Path) -> Time {
        let now = self.nic.now();
        match self.of {
            Some(of) if of.peer.host() == to && of.port == port => {
                of.probe(path, of.una, self.config, self.nic);
                stamped(stamp(now), now)
            }
            _ => {
                let probe = paths::Header::Probe(paths::Probe {
                    path: path.index,
                    port: port as u8,
                    sent: now,
                    connection: None,
                    marked: None,
                });
                let class = self.config.class;
                self.send(
                    port,
                    to,
                    (path.entropy, self.config.header_size, class),
                    probe,
                );
                now
            }
        }
    }

    fn send_message(
        &mut self,
        port: u32,
        to: HostId,
        path: paths::Path,
        bytes: u32,
        message: P::Message,
    ) {
        let message = paths::Header::Message(message);
        self.send(port, to, (path.entropy, bytes, 0), message);
    }

    fn timer(&mut self, delay: Duration, timer: P::Timer) {
        let timer = match self.of {
            Some(Of { peer, port, .. }) => Timer::Connection {
                dst: peer.host(),
                class: peer.class(),
                port: port as u8,
                timer,
            },
            None => Timer::Paths(timer),
        };
        self.nic.timer(delay, timer);
    }
}

impl<C: CongestionControl, N> HostEndpoint<'_, C, N> {
    fn send<P: PathSelection>(
        &mut self,
        port: u32,
        to: HostId,
        (entropy, bytes, class): (u32, u32, u8),
        header: paths::Header<P::Message>,
    ) where
        N: Nic<Uet<C, P>>,
    {
        let dst = resolve(self.nic, port, to);
        let packet = Packet {
            entropy,
            class,
            ecn: header.ecn(),
            ..Packet::new(dst, self.nic.address(port), bytes, Header::Paths(header))
        };
        self.nic.send(port, packet);
    }
}

impl Of {
    /// asks for an ACK whose SACK has `psn`. in the class of data, so that the probe stays behind
    /// what left before it
    fn probe<C: CongestionControl, P: PathSelection>(
        &self,
        path: paths::Path,
        psn: u64,
        config: &Config,
        nic: &mut impl Nic<Uet<C, P>>,
    ) {
        let class = self.peer.class();
        let probe = Probe {
            src: nic.host(),
            class,
            sent: stamp(nic.now()),
            psn: psn as u32,
            path: Path {
                port: self.port as u8,
                ev: path.index,
            },
            entropy: path.entropy,
        };
        let ends = (nic.address(self.port), self.to);
        let packet = Packet {
            class,
            ..control(config, ends, path.entropy, Header::Probe(probe))
        };
        nic.send(self.port, packet);
    }
}

impl<C: CongestionControl, P: PathSelection> Sender<C, P> {
    fn new<N: Nic<Uet<C, P>>>(
        peer: Peer,
        flow: u32,
        (config, congestion, paths): (&Config, C, &mut P),
        nic: &mut N,
    ) -> Sender<C, P> {
        let dst = peer.host();
        let leads = ports_to(nic, dst);
        let planes: Box<[Plane<P>]> = (0..nic.ports())
            .map(|port| {
                let to = nic.remote_address(port, dst);
                let mut addresses = nic.directory().addresses(dst).iter();
                let there = addresses.position(|at| Some(*at) == to);
                let connection = to.filter(|_| leads.contains(&port)).map(|to| {
                    let route = Route {
                        host: dst,
                        port,
                        from: nic.address(port),
                        to,
                        flow,
                    };
                    let of = Some(Of {
                        peer,
                        port,
                        to,
                        una: config.start_psn.into(),
                        has_data: true,
                    });
                    paths.connect(route, &mut endpoint::<C, N>(nic, config, of))
                });
                Plane {
                    to: to.unwrap_or(Address::LINK),
                    there: there.map(|port| port as u32),
                    connection,
                }
            })
            .collect();
        assert!(
            !leads.is_empty(),
            "a flow from host {} to host {}, which share no network",
            nic.host().0,
            dst.0
        );
        Sender {
            peer,
            flows: VecDeque::new(),
            begun: 0,
            acked: PsnSet::before(config.start_psn.into()),
            una: config.start_psn.into(),
            sent: VecDeque::new(),
            rtx: BTreeSet::new(),
            fresh: 0,
            again: VecDeque::new(),
            last: Time::ZERO,
            timer: None,
            backoff: 0,
            ccc: Ccc::new(config, congestion),
            rcvd_bytes: 0,
            planes,
            peer_down: 0,
            queued: false,
            probing: false,
        }
    }

    /// the PSN of one of its packets, or of one before them, that an answer carries
    fn psn(&self, carried: u32) -> u64 {
        nearest(carried, self.una)
    }

    fn slot(&mut self, psn: u64) -> Option<&mut Sent> {
        self.sent.get_mut(psn.checked_sub(self.una)? as usize)
    }

    /// `psn`, if it was sent and is not acknowledged
    fn unacked(&mut self, psn: u64) -> Option<Sent> {
        let acked = self.acked.has(psn);
        self.slot(psn).copied().filter(|_| !acked)
    }

    fn in_flight(&mut self, psn: u64) -> Option<Sent> {
        self.unacked(psn).filter(|sent| !sent.lost)
    }

    /// when the packet left that caused an answer, if there is only one it can be
    /// (3.6.13.1)
    fn sent_at(&mut self, trigger: &Trigger, now: Time) -> Option<Time> {
        if trigger.is_probe {
            return Some(stamped(trigger.psn, now));
        }
        let sent = self.unacked(self.psn(trigger.psn))?;
        (sent.again == u8::from(trigger.is_retransmission)).then_some(sent.at)
    }

    /// the oldest transmission in flight. forgets what is older
    fn oldest(&mut self) -> Option<(Time, u64)> {
        self.fresh = self.fresh.max(self.una);
        let fresh = loop {
            let Some(sent) = self.sent.get((self.fresh - self.una) as usize) else {
                break None;
            };
            if sent.again == 0 && !sent.lost && !self.acked.has(self.fresh) {
                break Some((sent.at, self.fresh));
            }
            self.fresh += 1;
        };
        while let Some((at, psn)) = self.again.front().copied() {
            if self.in_flight(psn).is_some_and(|sent| sent.at == at) {
                // at one time those sent again go first
                let is_first = fresh.is_none_or(|(first, _)| at <= first);
                return is_first.then_some((at, psn)).or(fresh);
            }
            self.again.pop_front();
        }
        fresh
    }

    /// a bit per plane from `down`, a bit for each port of the receiver
    fn planes_down(&self, down: u16) -> u16 {
        if down == 0 {
            return 0;
        }
        let planes = (0..).zip(&self.planes);
        let is_down = |plane: &Plane<P>| plane.there.is_some_and(|there| down & bit(there) != 0);
        let down = planes.filter(|(_, plane)| is_down(plane));
        down.fold(0, |bits, (port, _)| bits | bit(port))
    }

    /// may send on plane `port`: it leads there, and its link is up at both ends
    fn uses(&self, port: u32, down: u16) -> bool {
        let plane = self.planes.get(port as usize);
        (down | self.peer_down) & bit(port) == 0
            && plane.is_some_and(|plane| plane.connection.is_some())
    }

    /// the PDC at `port`, for a call about it
    fn at(&self, port: u32) -> Of {
        Of {
            peer: self.peer,
            port,
            to: self.planes[port as usize].to,
            una: self.una,
            has_data: !self.flows.is_empty(),
        }
    }

    /// the path of a packet without data that leaves at `port`, if there is one
    fn control_path<N: Nic<Uet<C, P>>>(
        &mut self,
        port: u32,
        (config, paths): (&Config, &mut P),
        nic: &mut N,
    ) -> Option<paths::Path> {
        let of = Some(self.at(port));
        let packet = Outgoing {
            flow: self.flows.front().map_or(0, |sending| sending.flow.id),
            bytes: config.header_size,
            kind: Kind::Control,
            alone: self.sent.is_empty(),
        };
        let connection = self.planes[port as usize].connection.as_mut()?;
        paths.next(connection, packet, &mut endpoint::<C, N>(nic, config, of))
    }

    /// one packet on plane `port`: the lowest to send again, else the next of the flow
    /// whose turn it is. `busy` PDCs have something to send. returns whether it was sent before.
    /// none if there is no path for it
    #[inline(always)]
    fn transmit<N: Nic<Uet<C, P>>>(
        &mut self,
        (port, busy): (u32, usize),
        (config, paths): (&Config, &mut P),
        nic: &mut N,
    ) -> Option<bool> {
        let (now, again) = (nic.now(), self.rtx.first().copied());
        let is_retransmission = again.is_some();
        let (of, alone) = (Some(self.at(port)), self.sent.is_empty());
        let place = again.map_or(self.begun, |psn| self.place(psn));
        let sending = (self.flows.get_mut(place)).expect("asked by `can_send`");
        let packet = again.map_or(sending.sent.into(), |psn| psn - sending.first);
        let payload = sending.payload(packet, config.mss);
        let bytes = config.header_size + payload;
        let (flow, packets) = (sending.flow, sending.packets);
        let plane = &mut self.planes[port as usize];
        let (dst, connection) = (plane.to, plane.connection.as_mut()?);
        let packet = Outgoing {
            flow: flow.id,
            bytes,
            kind: match is_retransmission {
                true => Kind::Retransmission,
                false => Kind::Data,
            },
            alone,
        };
        let paths::Path { index: ev, entropy } =
            paths.next(connection, packet, &mut endpoint::<C, N>(nic, config, of))?;
        let mut sent = Sent {
            at: now,
            path: Path {
                port: port as u8,
                ev,
            },
            again: 0,
            lost: false,
        };
        let path = sent.path;
        let mut last = false;
        let psn = match again {
            Some(psn) => {
                self.rtx.pop_first();
                let before = &mut self.sent[(psn - self.una) as usize];
                sent.again = (before.again + 1).min(2);
                *before = sent;
                self.again.push_back((now, psn));
                sending.retransmits += 1;
                psn
            }
            None => {
                let psn = self.una + self.sent.len() as u64;
                sending.first = sending.first.min(psn);
                sending.sent += 1;
                last = sending.sent == packets;
                self.begun += usize::from(last);
                self.sent.push_back(sent);
                psn
            }
        };
        self.last = now;
        let due = now + self.timeout(config);
        if self.timer.is_none_or(|timer| due < timer) {
            self.watch(config, nic);
        }
        let (ask, credit_target) = self.ccc.on_send(config, bytes.into(), busy);
        let class = self.peer.class();
        let request = Request {
            src: nic.host(),
            class,
            psn: psn as u32,
            flow: flow.id,
            packets,
            payload,
            path,
            entropy,
            credit_target,
            ack_request: is_retransmission || last || ask,
            is_retransmission,
            tag: flow.tag,
            telemetry: C::Telemetry::default(),
        };
        let packet = Packet {
            entropy,
            class: match is_retransmission {
                true => config.rtx_class_of(class),
                false => class,
            },
            ecn: Ecn::Ect,
            trim: Trim::Trimmable,
            ..Packet::new(dst, nic.address(port), bytes, Header::Request(request))
        };
        nic.send(port, packet);
        Some(is_retransmission)
    }

    /// the place in `flows` of the flow of a packet that is not acknowledged. most often it is the
    /// first
    #[inline(always)]
    fn place(&self, psn: u64) -> usize {
        match self.flows.get(1) {
            Some(second) if second.first <= psn => self.find(psn),
            _ => 0,
        }
    }

    #[inline(never)]
    fn find(&self, psn: u64) -> usize {
        self.flows.partition_point(|sending| sending.first <= psn) - 1
    }

    /// of a packet that is not acknowledged, with its header
    fn bytes(&self, psn: u64, config: &Config) -> u32 {
        let sending = &self.flows[self.place(psn)];
        config.header_size + sending.payload(psn - sending.first, config.mss)
    }

    /// what the ACK says has arrived. returns the flows that have now arrived in full
    fn acknowledge(&mut self, ack: &Ack<C::Telemetry>, config: &Config) -> Vec<Sending> {
        let (next, cack) = (self.acked.next(), self.psn(ack.cack_psn));
        let mut complete = Vec::new();
        let mut word = next / 64;
        while word * 64 < cack {
            self.arrived((word, lowest(cack - word * 64)), config, &mut complete);
            word += 1;
        }
        if !ack.trigger.is_probe {
            let psn = self.psn(ack.trigger.psn);
            self.arrived((psn / 64, 1 << (psn % 64)), config, &mut complete);
        }
        let sack = self.psn(ack.sack_psn) / 64;
        self.arrived((sack, ack.sack_bitmap), config, &mut complete);
        let next = self.acked.next();
        self.sent.drain(..(next - self.una) as usize);
        self.una = next;
        complete
    }

    /// the packets of a word of PSNs that have a bit have arrived, some of them long since
    fn arrived(&mut self, (word, bits): (u64, u64), config: &Config, complete: &mut Vec<Sending>) {
        let mut news = self.acked.insert_word(word, bits);
        if news != 0 && !self.rtx.is_empty() {
            self.not_lost((word, news), config);
        }
        while news != 0 {
            let place = self.place(word * 64 + u64::from(news.trailing_zeros()));
            let next = self.flows.get(place + 1).map_or(u64::MAX, |next| next.first);
            let own = news & lowest(next - word * 64);
            news &= !own;
            let sending = &mut self.flows[place];
            sending.acked += own.count_ones();
            if sending.acked == sending.packets {
                self.begun -= 1;
                complete.extend(self.flows.remove(place));
            }
        }
    }

    /// of these some may be taken for lost. they were not, and the bytes that the receiver counts
    /// leave the window a second time
    #[inline(never)]
    fn not_lost(&mut self, (word, arrived): (u64, u64), config: &Config) {
        for psn in ones(arrived).map(|bit| word * 64 + bit as u64) {
            if self.rtx.remove(&psn) {
                let bytes = self.bytes(psn, config).into();
                self.ccc.remove(bytes);
                self.ccc.on_spurious_loss(bytes);
            }
        }
    }

    /// `psn`, sent and not acknowledged, is to be sent again. returns its flow
    fn repeat(&mut self, psn: u64, config: &Config) -> &mut Sending {
        self.slot(psn).expect("it was sent").lost = true;
        self.rtx.insert(psn);
        self.ccc.add(self.bytes(psn, config).into());
        let place = self.place(psn);
        &mut self.flows[place]
    }

    /// takes `psn`, which is in flight, for lost. returns its flow
    fn lose<N: Nic<Uet<C, P>>>(
        &mut self,
        psn: u64,
        (config, paths): (&Config, &mut P),
        down: u16,
        nic: &mut N,
    ) -> &mut Sending {
        let path = self.slot(psn).expect("it is in flight").path;
        let bytes = self.bytes(psn, config);
        self.ccc.on_loss(nic.now(), bytes.into());
        // a link that is down at one end says nothing of the paths between
        if (down | self.peer_down) & bit(path.port.into()) == 0 {
            let fate = (Fate::Lost, bytes.into(), None);
            self.feedback(path, fate, (config, paths), nic);
        }
        self.repeat(psn, config)
    }

    /// tells the path selection what has become of a packet on `path`
    #[inline(always)]
    fn feedback<N: Nic<Uet<C, P>>>(
        &mut self,
        path: Path,
        (fate, bytes, rtt): (Fate, u64, Option<Duration>),
        (config, paths): (&Config, &mut P),
        nic: &mut N,
    ) {
        let port = path.port.into();
        let of = Some(self.at(port));
        if let Some(connection) = &mut self.planes[port as usize].connection {
            let feedback = paths::Feedback {
                path: path.ev,
                fate,
                bytes,
                rtt,
            };
            paths.feedback(connection, feedback, &mut endpoint::<C, N>(nic, config, of));
        }
    }

    /// tells the path selection of the answer to a probe on `path`
    fn probed<N: Nic<Uet<C, P>>>(
        &mut self,
        path: Path,
        sent: Time,
        (config, paths): (&Config, &mut P),
        nic: &mut N,
    ) {
        let port = path.port.into();
        let of = Some(self.at(port));
        let probed = Probed {
            host: self.peer.host(),
            port,
            path: path.ev,
            sent,
            marked: false,
        };
        let connection = self.planes[port as usize].connection.as_mut();
        paths.probed(connection, probed, &mut endpoint::<C, N>(nic, config, of));
    }

    /// takes for lost what the SACK lacks and left a reordering window before `trigger`, when
    /// the packet left that caused it
    fn infer_lost<N: Nic<Uet<C, P>>>(
        &mut self,
        ack: &Ack<C::Telemetry>,
        trigger: Time,
        (config, paths): (&Config, &mut P),
        down: u16,
        nic: &mut N,
    ) {
        let Some(EarlyLoss {
            reordering_window, ..
        }) = config.early_loss
        else {
            return;
        };
        let sack = self.psn(ack.sack_psn);
        let mut lacks = !ack.sack_bitmap;
        while lacks != 0 {
            let psn = sack + u64::from(lacks.trailing_zeros());
            lacks &= lacks - 1;
            match self.in_flight(psn) {
                Some(sent) if sent.at + reordering_window <= trigger => {
                    self.lose(psn, (config, paths), down, nic).missed += 1;
                }
                // those that follow left later still
                Some(sent) if sent.again == 0 => return,
                _ => {}
            }
        }
    }

    fn rto(&self, config: &Config) -> Duration {
        config.rto.times(1 << self.backoff)
    }

    /// from a packet that leaves now to the first `Timer::Loss` it needs
    fn timeout(&self, config: &Config) -> Duration {
        let rto = self.rto(config);
        (config.early_loss).map_or(rto, |early| rto.min(early.tail_loss_time))
    }

    /// sets `Timer::Loss` for when the next RTO or tail loss time is over, or credit is asked
    /// for again, unless it is set for as early
    fn watch<N: Nic<Uet<C, P>>>(&mut self, config: &Config, nic: &mut N) {
        let (oldest, rto) = (self.oldest(), self.rto(config));
        let expiry = oldest.map(|(at, _)| at + rto);
        let next = expiry.into_iter().chain(self.ccc.ask_again(rto)).min();
        let Some(rto) = next else {
            return;
        };
        let tail = config.early_loss.filter(|_| oldest.is_some());
        let tail = tail.map_or(rto, |early| self.last + early.tail_loss_time);
        let next = rto.min(tail).max(nic.now() + Duration::from_ps(1));
        if self.timer.is_none_or(|timer| next < timer) {
            self.timer = Some(next);
            let (dst, class) = (self.peer.host(), self.peer.class());
            nic.timer(next - nic.now(), Timer::Loss { dst, class });
        }
    }

    /// asks for every word of the SACK that may have news, each on another plane
    fn ask<N: Nic<Uet<C, P>>>(
        &mut self,
        (config, paths): (&Config, &mut P),
        down: u16,
        nic: &mut N,
    ) {
        self.last = nic.now();
        let ports = 0..self.planes.len() as u32;
        let ports: Vec<u32> = ports.filter(|port| self.uses(*port, down)).collect();
        let last = self.una + self.sent.len() as u64 - 1;
        let words = (self.una / 64..=last / 64).filter(|word| self.acked.word(*word) != u64::MAX);
        let words: Vec<(u64, u32)> = words.zip(ports.iter().copied().cycle()).collect();
        for (word, port) in words {
            if let Some(path) = self.control_path(port, (config, paths), nic) {
                self.at(port).probe(path, word * 64, config, nic);
            }
        }
    }

    /// a probe for every port the receiver says is down
    fn retry<N: Nic<Uet<C, P>>>(
        &mut self,
        (config, paths): (&Config, &mut P),
        down: u16,
        nic: &mut N,
    ) {
        for port in (0..self.planes.len() as u32)
            .filter(|port| (self.peer_down & !down) & bit(*port) != 0)
            .collect::<Vec<u32>>()
        {
            if let Some(path) = self.control_path(port, (config, paths), nic) {
                self.at(port).probe(path, self.una, config, nic);
            }
        }
    }

    /// a Credit Request CP, if one is due
    fn seek_credit<N: Nic<Uet<C, P>>>(
        &mut self,
        (config, paths): (&Config, &mut P),
        (down, busy): (u16, usize),
        nic: &mut N,
    ) {
        if config.rccc.is_none() {
            return;
        }
        let rto = self.rto(config);
        let was_dry = self.ccc.ask_again(rto).is_some();
        if let Some(credit_target) = self.ccc.ask(config, nic.now(), rto, busy)
            && let Some(port) = (0..self.planes.len() as u32).find(|port| self.uses(*port, down))
            && let Some(paths::Path { entropy, .. }) = self.control_path(port, (config, paths), nic)
        {
            let request = CreditRequest {
                src: nic.host(),
                class: self.peer.class(),
                credit_target,
                entropy,
            };
            let ends = (nic.address(port), self.planes[port as usize].to);
            nic.send(
                port,
                control(config, ends, entropy, Header::CreditRequest(request)),
            );
        }
        if !was_dry && self.ccc.ask_again(rto).is_some() {
            self.watch(config, nic);
        }
    }

    /// probes go on while a port is down at the receiver and there is something to send
    fn keep_probing<N: Nic<Uet<C, P>>>(&mut self, config: &Config, nic: &mut N) {
        let is_down = self.peer_down != 0;
        if is_down && !self.flows.is_empty() && !std::mem::replace(&mut self.probing, true) {
            let (dst, class) = (self.peer.host(), self.peer.class());
            nic.timer(config.probe_interval, Timer::Probe { dst, class });
        }
    }
}

impl<C: CongestionControl, P: PathSelection> Uet<C, P> {
    /// every PDC has a copy of `congestion`, and all of them have `paths` in common
    #[track_caller]
    pub fn new(config: Config, congestion: C, paths: P) -> Uet<C, P> {
        check_sizes(config.mss, config.header_size);
        check_control("header_size", config.header_size);
        check_class("class", config.class);
        check_class("rtx_class", config.rtx_class);
        if let Some(rccc) = &config.rccc {
            rccc.check();
        }
        check_wait("rto", config.rto);
        let most = (DAY.as_ps() / config.rto.as_ps()).ilog2();
        check_range("rto_doublings", config.rto_doublings, ..=most);
        if let Some(early) = config.early_loss {
            let (window, tail) = (early.reordering_window, early.tail_loss_time);
            check_span("early_loss.reordering_window", window);
            check_wait("early_loss.tail_loss_time", tail);
        }
        check_wait("probe_interval", config.probe_interval);
        Uet {
            config: Arc::new(config),
            congestion,
            paths,
            senders: Peers::default(),
            receivers: Peers::default(),
            granting: Vec::new(),
            serving: Vec::new(),
            down: 0,
        }
    }

    /// the congestion control toward `dst`, once a flow has started there. this and what follows is
    /// of the PDC in `Config::class`
    pub fn congestion(&self, dst: HostId) -> Option<&C> {
        let sender = self.senders.get(Peer::new(dst, self.config.class))?;
        Some(sender.ccc.congestion())
    }

    /// bytes of the packets that have arrived from `src`, headers included, none twice
    pub fn rcvd_bytes(&self, src: HostId) -> u64 {
        self.receivers
            .get(Peer::new(src, self.config.class))
            .map_or(0, |receiver| receiver.rcvd_bytes)
    }

    /// the path selection of this host
    pub fn paths(&self) -> &P {
        &self.paths
    }

    /// what it keeps of the PDC toward `dst`, for each plane that leads there
    pub fn connections(&self, dst: HostId) -> impl Iterator<Item = &P::Connection> {
        let planes = self.senders.get(Peer::new(dst, self.config.class));
        let planes = planes.map(|sender| sender.planes.iter());
        (planes.into_iter().flatten()).filter_map(|plane| plane.connection.as_ref())
    }

    /// how many PDCs of a class have something to send, with one that is about to
    fn busy(&self, class: u8) -> usize {
        let mut serving = self.serving.iter().filter(|serving| serving.class == class);
        serving.next().map_or(0, |serving| serving.ready.len()) + 1
    }

    /// puts a PDC in line for a port if it may send and is not in line, and gives each idle port
    /// the next packet of the PDC whose turn it is
    fn wake<N: Nic<Uet<C, P>>>(&mut self, peer: Peer, nic: &mut N) {
        if let Some(sender) = self.senders.get_mut(peer)
            && !sender.queued
        {
            let mut serving = self.serving.iter_mut();
            let ready = serving.find(|serving| serving.class == peer.class());
            let ready = &mut ready.expect("it has a flow, or had one").ready;
            if sender.ccc.can_send(&self.config) {
                sender.queued = true;
                ready.push_back(peer);
            }
            let busy = ready.len() + 1;
            sender.seek_credit((&self.config, &mut self.paths), (self.down, busy), nic);
        }
        self.pump(nic);
    }

    #[inline(always)]
    fn pump<N: Nic<Uet<C, P>>>(&mut self, nic: &mut N) {
        match self.serving.len() {
            1 => self.serve::<false, N>(0, nic),
            _ => self.pump_all(nic),
        }
    }

    /// each class has one packet at a port, which picks the class
    #[inline(never)]
    fn pump_all<N: Nic<Uet<C, P>>>(&mut self, nic: &mut N) {
        for at in 0..self.serving.len() {
            self.serve::<true, N>(at, nic);
        }
    }

    /// `MORE`: than one class
    fn serve<const MORE: bool, N: Nic<Uet<C, P>>>(&mut self, at: usize, nic: &mut N) {
        let ports = nic.ports();
        // a division takes as long as all the rest of it
        let wrap = |port| if port < ports { port } else { port - ports };
        let turn = self.serving[at].turn;
        for step in 0..ports {
            let port = wrap(turn + step);
            let serving = &mut self.serving[at];
            if (serving.busy | self.down) & bit(port) != 0 {
                continue;
            }
            for _ in 0..serving.ready.len() {
                let Some(sender) =
                    (serving.ready.pop_front()).and_then(|peer| self.senders.get_mut(peer))
                else {
                    break;
                };
                let may = sender.ccc.can_send(&self.config) && sender.uses(port, self.down);
                let sent = match may {
                    true => {
                        let busy = serving.ready.len() + 1;
                        let with = (&*self.config, &mut self.paths);
                        sender.transmit((port, busy), with, nic)
                    }
                    false => None,
                };
                if let (true, Some(again)) = (MORE, sent) {
                    serving.again &= !bit(port);
                    serving.again |= if again { bit(port) } else { 0 };
                }
                sender.queued = sender.ccc.can_send(&self.config);
                if sender.queued {
                    serving.ready.push_back(sender.peer);
                }
                if sent.is_some() {
                    serving.busy |= bit(port);
                    serving.turn = wrap(port + 1);
                    match MORE {
                        true => self.listen(port, nic),
                        false => nic.notify_idle(port),
                    }
                    break;
                }
            }
        }
    }

    /// the class in which `serving` has a packet at `port`
    fn class_at(&self, serving: &Serving, port: u32) -> u8 {
        match serving.again & bit(port) != 0 {
            true => self.config.rtx_class_of(serving.class),
            false => serving.class,
        }
    }

    /// `port_idle` with several classes
    #[inline(never)]
    fn packet_left<N: Nic<Uet<C, P>>>(&mut self, port: u32, nic: &mut N) {
        for at in 0..self.serving.len() {
            let class = self.class_at(&self.serving[at], port);
            if nic.class_queue_length(port, class) == 0 {
                self.serving[at].busy &= !bit(port);
            }
        }
        self.pump_all(nic);
        self.listen(port, nic);
    }

    /// has `port` say when the packet of one of the classes has left
    #[inline(never)]
    fn listen<N: Nic<Uet<C, P>>>(&self, port: u32, nic: &mut N) {
        let there = self.serving.iter();
        let there = there.filter(|serving| serving.busy & bit(port) != 0);
        let classes = there.fold(0, |classes, serving| {
            classes | 1 << self.class_at(serving, port)
        });
        if classes != 0 {
            nic.notify_empty(port, Classes::from_bits(classes));
        }
    }

    /// `header` back to where a packet came from, with that packet's entropy value: on the
    /// plane it came on, or with that link down on another
    fn reply<N: Nic<Uet<C, P>>>(
        &self,
        (peer, port, to): (HostId, u32, Address),
        entropy: u32,
        header: Header<P::Message, C::Telemetry>,
        nic: &mut N,
    ) {
        let up = |port: &u32| self.down & bit(*port) == 0;
        let (port, dst) = if up(&port) {
            (port, to)
        } else {
            let mut others = ports_to(nic, peer).into_iter().filter(up);
            let other = |port| Some((port, nic.remote_address(port, peer)?));
            match others.find_map(other) {
                Some(other) => other,
                None => return,
            }
        };
        let ends = (nic.address(port), dst);
        nic.reply(port, control(&self.config, ends, entropy, header));
    }

    /// `packet`, whose header is `request`
    #[inline(always)]
    fn request<N: Nic<Uet<C, P>>>(
        &mut self,
        port: u32,
        packet: &Packet<Header<P::Message, C::Telemetry>>,
        request: &Request<C::Telemetry>,
        nic: &mut N,
    ) {
        let (src, back) = (nic.host(), (request.src, port, packet.src));
        let trigger = Trigger {
            psn: request.psn,
            path: request.path,
            marked: packet.ecn == Ecn::Ce,
            is_retransmission: request.is_retransmission,
            is_probe: false,
        };
        let (start, class) = (self.config.start_psn, request.class);
        let peer = Peer::new(request.src, class);
        let receiver = (self.receivers).get_or_make(peer, || Receiver::new(start));
        let first = receiver.rcvd_bytes == 0;
        let psn = receiver.psn(request.psn);
        let duplicate = receiver.arrived.has(psn);
        if packet.trim.is_trimmed() && !duplicate {
            let last_hop = packet.trim == Trim::TrimmedLastHop;
            let nack = Nack {
                src,
                class,
                trigger,
                last_hop,
                telemetry: request.telemetry,
            };
            return self.reply(back, request.entropy, Header::Nack(nack), nic);
        }
        let complete = !duplicate && receiver.accept(psn, packet.bytes, request, &self.config);
        let waited = receiver.owed;
        receiver.owed = (waited || request.ack_request) && receiver.arrived.has_gaps();
        let owed = waited && !receiver.owed;
        let due = receiver.ack_gen_count >= self.config.ack_gen_trigger.into();
        if first || duplicate || trigger.marked || request.ack_request || owed || due {
            receiver.ack_gen_count = 0;
            let word = receiver.next_word();
            let here = (src, class, self.down);
            let ack = receiver.ack(word, trigger, request.telemetry, here);
            self.reply(back, request.entropy, Header::Ack(ack), nic);
        }
        if complete {
            nic.received(ReceivedFlow::new(request.src, request.flow, request.tag));
        }
    }

    #[inline(never)]
    fn ack<N: Nic<Uet<C, P>>>(&mut self, ack: Ack<C::Telemetry>, nic: &mut N) {
        let (config, now) = (&self.config, nic.now());
        let peer = Peer::new(ack.src, ack.class);
        let Some(sender) = self.senders.get_mut(peer) else {
            return;
        };
        let Trigger {
            path,
            marked,
            is_probe,
            ..
        } = ack.trigger;
        let sent_at = sender.sent_at(&ack.trigger, now);
        let complete = sender.acknowledge(&ack, config);
        let mut newly_rcvd_bytes = 0;
        if let Some(more) = since(ack.rcvd_bytes, sender.rcvd_bytes) {
            newly_rcvd_bytes = u64::from(more) << 8;
            sender.rcvd_bytes = ack.rcvd_bytes;
            sender.peer_down = sender.planes_down(ack.down);
        }
        let rtt = sent_at.filter(|_| !is_probe).map(|at| now - at);
        let fate = match marked {
            true => Fate::Marked,
            false => Fate::Good,
        };
        match sent_at.filter(|_| is_probe) {
            Some(sent) => sender.probed(path, sent, (config, &mut self.paths), nic),
            None => {
                let fate = (fate, newly_rcvd_bytes, rtt);
                sender.feedback(path, fate, (config, &mut self.paths), nic);
            }
        }
        sender.ccc.on_ack(Feedback {
            marked,
            rtt,
            path,
            signal: nic.signal(),
            telemetry: (!is_probe).then_some(&ack.telemetry),
            ..Feedback::new(now, newly_rcvd_bytes)
        });
        // a packet sent again says nothing of the others: in a class of its own it overtakes
        if let Some(at) = sent_at.filter(|_| !ack.trigger.is_retransmission) {
            sender.infer_lost(&ack, at, (config, &mut self.paths), self.down, nic);
        }
        if newly_rcvd_bytes > 0 {
            sender.backoff = 0;
        }
        sender.watch(config, nic);
        debug_assert!(!sender.flows.is_empty() || sender.ccc.drained());
        sender.keep_probing(config, nic);
        for sending in complete {
            let done = Completion {
                flow: sending.flow.id,
                dst: ack.src,
                size: sending.flow.size,
                fct: now - sending.start,
                retransmits: sending.retransmits,
                trimmed: sending.trimmed,
                timeouts: sending.timeouts,
                missed: sending.missed,
            };
            nic.record(|| done);
            nic.sent(sending.flow);
        }
        self.wake(peer, nic);
    }

    fn nack<N: Nic<Uet<C, P>>>(&mut self, nack: Nack<C::Telemetry>, nic: &mut N) {
        let (config, now) = (&self.config, nic.now());
        let peer = Peer::new(nack.src, nack.class);
        let Some(sender) = self.senders.get_mut(peer) else {
            return;
        };
        // acknowledged meanwhile, or taken for lost already: nothing in flight to take back
        let Trigger {
            psn, path, marked, ..
        } = nack.trigger;
        let psn = sender.psn(psn);
        if sender.in_flight(psn).is_none() {
            return;
        }
        let bytes = u64::from(sender.bytes(psn, config));
        let rtt = sender.sent_at(&nack.trigger, now).map(|at| now - at);
        let feedback = Feedback {
            marked,
            rtt,
            path,
            signal: nic.signal(),
            telemetry: Some(&nack.telemetry),
            ..Feedback::new(now, bytes)
        };
        sender.ccc.on_nack(feedback, nack.last_hop);
        sender.repeat(psn, config).trimmed += 1;
        // no other path would have spared a packet its last hop
        let fate = match (nack.last_hop, marked) {
            (false, _) => Fate::Trimmed,
            (true, true) => Fate::Marked,
            (true, false) => Fate::Good,
        };
        let fate = (fate, bytes, rtt);
        sender.feedback(path, fate, (config, &mut self.paths), nic);
        self.wake(peer, nic);
    }

    /// every packet that left an RTO ago and is still in flight is taken for lost. if the
    /// last one left a tail loss time ago, asks for what has arrived
    fn overdue<N: Nic<Uet<C, P>>>(&mut self, peer: Peer, nic: &mut N) {
        let busy = self.busy(peer.class());
        let (config, now) = (&self.config, nic.now());
        let Some(sender) = self.senders.get_mut(peer) else {
            return;
        };
        if sender.timer.is_none_or(|timer| timer > now) {
            return;
        }
        sender.timer = None;
        let rto = sender.rto(config);
        let mut expired = false;
        while let Some((at, psn)) = sender.oldest()
            && at + rto <= now
        {
            let with = (&**config, &mut self.paths);
            sender.lose(psn, with, self.down, nic).timeouts += 1;
            expired = true;
        }
        if expired {
            sender.backoff = (sender.backoff + 1).min(config.rto_doublings);
        }
        if let Some(early) = config.early_loss
            && sender.last + early.tail_loss_time <= now
            && sender.oldest().is_some()
        {
            sender.ask((config, &mut self.paths), self.down, nic);
        }
        sender.seek_credit((config, &mut self.paths), (self.down, busy), nic);
        sender.watch(config, nic);
        sender.keep_probing(config, nic);
        self.wake(peer, nic);
    }

    /// `src` wants credit up to `target`, by a packet that came as `trim` says. what it was
    /// given, if that is no news
    fn wanted<N: Nic<Uet<C, P>>>(
        &mut self,
        (src, target): (Peer, u32),
        back: (u32, Address, u32),
        trim: Trim,
        nic: &mut N,
    ) -> Option<u32> {
        let config = self.config.rccc.as_ref()?;
        let (src, class) = (src.host(), src.class());
        let mut all = self.granting.iter();
        let place = all.position(|granting| granting.class == class);
        let place = place.unwrap_or_else(|| {
            self.granting.push(Granting {
                class,
                pacer: Pacer::default(),
                pacing: false,
            });
            self.granting.len() - 1
        });
        let Granting { pacer, pacing, .. } = &mut self.granting[place];
        let known = pacer.want(src, target, back, config);
        if trim.is_trimmed() {
            pacer.trimmed(src, self.config.packet(), config);
        }
        if !*pacing {
            self.grant(place, nic);
        }
        known
    }

    /// the next Credit CP of a class, if any is to be sent
    fn grant<N: Nic<Uet<C, P>>>(&mut self, place: usize, nic: &mut N) {
        let Granting {
            class,
            pacer,
            pacing,
        } = &mut self.granting[place];
        let grant = (self.config.rccc.as_ref()).and_then(|config| pacer.grant(config));
        *pacing = grant.is_some();
        if let Some(grant) = grant {
            let class = *class;
            nic.timer(grant.pause, Timer::Credit { class });
            let to = Peer::new(grant.to, class);
            self.give(to, grant.back, grant.given, nic);
        }
    }

    fn give<N: Nic<Uet<C, P>>>(
        &self,
        to: Peer,
        (port, address, entropy): (u32, Address, u32),
        given: u32,
        nic: &mut N,
    ) {
        let (src, class) = (nic.host(), to.class());
        let credit = Header::Credit(Credit { src, class, given });
        self.reply((to.host(), port, address), entropy, credit, nic);
    }

    fn retry<N: Nic<Uet<C, P>>>(&mut self, peer: Peer, nic: &mut N) {
        let Some(sender) = self.senders.get_mut(peer) else {
            return;
        };
        sender.probing = false;
        if !sender.flows.is_empty() {
            sender.retry((&self.config, &mut self.paths), self.down, nic);
            sender.keep_probing(&self.config, nic);
        }
    }

    /// a timer that the path selection has set in a call about a PDC at `port`
    fn connection_timer<N: Nic<Uet<C, P>>>(
        &mut self,
        (peer, port): (Peer, u32),
        timer: P::Timer,
        nic: &mut N,
    ) {
        let (config, paths) = (&self.config, &mut self.paths);
        let (mut of, mut connection) = (None, None);
        if let Some(sender) = self.senders.get_mut(peer) {
            of = Some(sender.at(port));
            connection = sender.planes[port as usize].connection.as_mut();
        }
        paths.timer(connection, timer, &mut endpoint::<C, N>(nic, config, of));
        self.wake(peer, nic);
    }

    /// `header` of a path selection came in `packet` at `port`
    #[inline(never)]
    fn between_paths<N: Nic<Uet<C, P>>>(
        &mut self,
        port: u32,
        packet: &Packet<Header<P::Message, C::Telemetry>>,
        header: paths::Header<P::Message>,
        nic: &mut N,
    ) {
        let Some(host) = nic.directory().host(packet.src) else {
            return;
        };
        let (config, of) = (&self.config, None);
        match header {
            paths::Header::Probe(probe) if probe.marked.is_none() => {
                let marked = Some(packet.ecn == Ecn::Ce);
                let answer = paths::Header::Probe(paths::Probe { marked, ..probe });
                let answer = Header::Paths(answer);
                return self.reply((host, port, packet.src), packet.entropy, answer, nic);
            }
            paths::Header::Probe(probe) => {
                let probed = Probed {
                    host,
                    port: probe.port.into(),
                    path: probe.path,
                    sent: probe.sent,
                    marked: probe.marked == Some(true),
                };
                (self.paths).probed(None, probed, &mut endpoint::<C, N>(nic, config, of));
            }
            paths::Header::Message(message) => {
                (self.paths).message(host, message, &mut endpoint::<C, N>(nic, config, of));
            }
        }
        self.pump(nic);
    }

    fn probed<N: Nic<Uet<C, P>>>(
        &mut self,
        (port, from): (u32, Address),
        probe: Probe,
        nic: &mut N,
    ) {
        let trigger = Trigger {
            psn: probe.sent,
            path: probe.path,
            marked: false,
            is_retransmission: false,
            is_probe: true,
        };
        let (start, class) = (self.config.start_psn, probe.class);
        let peer = Peer::new(probe.src, class);
        let receiver = (self.receivers).get_or_make(peer, || Receiver::new(start));
        let word = receiver.psn(probe.psn) / 64;
        let here = (nic.host(), class, self.down);
        let ack = receiver.ack(word, trigger, C::Telemetry::default(), here);
        self.reply(
            (probe.src, port, from),
            probe.entropy,
            Header::Ack(ack),
            nic,
        );
    }
}

impl Receiver {
    fn new(start_psn: u32) -> Receiver {
        Receiver {
            arrived: PsnSet::before(start_psn.into()),
            flow: (0, 0),
            flows: BTreeMap::new(),
            rcvd_bytes: 0,
            ack_gen_count: 0,
            sack: 0,
            owed: false,
        }
    }

    /// the PSN that a packet carries
    fn psn(&self, carried: u32) -> u64 {
        nearest(carried, self.arrived.next())
    }

    /// a packet of `bytes` that did not arrive before. true if it was the last of its flow
    #[inline(always)]
    fn accept<T>(&mut self, psn: u64, bytes: u32, request: &Request<T>, config: &Config) -> bool {
        self.arrived.insert(psn);
        self.rcvd_bytes += u64::from(bytes);
        let counts = request.payload.max(config.ack_gen_min_pkt_add);
        self.ack_gen_count += u64::from(counts);
        let (flow, arrived) = &mut self.flow;
        if *flow != request.flow {
            if *arrived > 0 {
                self.flows.insert(*flow, *arrived);
            }
            (*flow, *arrived) = (request.flow, self.flows.remove(&request.flow).unwrap_or(0));
        }
        *arrived += 1;
        let complete = *arrived == request.packets;
        if complete {
            *arrived = 0;
        }
        complete
    }

    /// with this word of `arrived` for its SACK
    fn ack<T>(
        &self,
        word: u64,
        trigger: Trigger,
        telemetry: T,
        (src, class, down): (HostId, u8, u16),
    ) -> Ack<T> {
        Ack {
            src,
            class,
            trigger,
            cack_psn: self.arrived.next() as u32,
            sack_psn: (word * 64) as u32,
            sack_bitmap: self.arrived.word(word),
            rcvd_bytes: self.rcvd_bytes.div_ceil(256) as u32,
            down,
            telemetry,
        }
    }

    /// the word for the next SACK: round and round from the lowest PSN missing to the
    /// highest that arrived, so that an ACK that is lost costs one round. the example of
    /// 3.5.12.4.3 says each word once, unless more of it arrives
    fn next_word(&mut self) -> u64 {
        let words = self.arrived.next() / 64..=self.arrived.last_word();
        let word = match words.contains(&self.sack) {
            true => self.sack,
            false => *words.start(),
        };
        self.sack = word + 1;
        word
    }
}

impl<C: CongestionControl, P: PathSelection> Transport for Uet<C, P> {
    type Header = Header<P::Message, C::Telemetry>;
    type Timer = Timer<P::Timer>;
    type Record = Completion;

    const USES_FLOW_CLASS: bool = true;
    const HANDLES_INIT: bool = P::HANDLES_INIT;

    fn max_ports(&self) -> Option<u32> {
        Some(u16::BITS)
    }

    fn share(&mut self, other: &Uet<C, P>) {
        if self.config == other.config {
            self.config = other.config.clone();
        }
    }

    fn init<N: Nic<Uet<C, P>>>(&mut self, nic: &mut N) {
        let (config, of) = (&self.config, None);
        self.paths.init(&mut endpoint::<C, N>(nic, config, of));
    }

    fn start<N: Nic<Uet<C, P>>>(&mut self, flow: Flow, nic: &mut N) {
        let packets = flow.packets(self.config.mss);
        let class = flow.class.unwrap_or(self.config.class);
        assert!(
            usize::from(class) < CLASSES,
            "flow {} is in class {class}, and a port has {CLASSES} at most",
            flow.id
        );
        let place = self
            .serving
            .partition_point(|serving| serving.class < class);
        if (self.serving.get(place)).is_none_or(|serving| serving.class != class) {
            let serving = Serving {
                class,
                ready: VecDeque::new(),
                turn: 0,
                busy: 0,
                again: 0,
            };
            self.serving.insert(place, serving);
        }
        let peer = Peer::new(flow.dst, class);
        let make = || {
            let parts = (&*self.config, self.congestion.clone(), &mut self.paths);
            Sender::new(peer, flow.id, parts, nic)
        };
        let sender = self.senders.get_or_make(peer, make);
        if sender.flows.is_empty() {
            sender.ccc.restart(&self.config, nic.now());
        }
        (sender.ccc).add(flow.size + u64::from(packets) * u64::from(self.config.header_size));
        let sending = Sending {
            flow,
            start: nic.now(),
            first: u64::MAX,
            packets,
            sent: 0,
            acked: 0,
            retransmits: 0,
            trimmed: 0,
            timeouts: 0,
            missed: 0,
        };
        sender.flows.push_back(sending);
        sender.keep_probing(&self.config, nic);
        self.wake(peer, nic);
    }

    #[inline(always)]
    fn receive<N: Nic<Uet<C, P>>>(
        &mut self,
        port: u32,
        packet: Packet<Header<P::Message, C::Telemetry>>,
        nic: &mut N,
    ) {
        match packet.header {
            Header::Request(request) => {
                self.request(port, &packet, &request, nic);
                if self.config.rccc.is_some() {
                    let back = (port, packet.src, request.entropy);
                    let peer = Peer::new(request.src, request.class);
                    self.wanted((peer, request.credit_target), back, packet.trim, nic);
                }
            }
            Header::Ack(ack) => self.ack(ack, nic),
            Header::Nack(nack) => self.nack(nack, nic),
            Header::Probe(probe) => self.probed((port, packet.src), probe, nic),
            Header::Credit(credit) => {
                let peer = Peer::new(credit.src, credit.class);
                if let Some(sender) = self.senders.get_mut(peer) {
                    sender.ccc.on_credit(credit.given);
                    self.wake(peer, nic);
                }
            }
            Header::CreditRequest(request) => {
                let back = (port, packet.src, request.entropy);
                let peer = Peer::new(request.src, request.class);
                let known = self.wanted((peer, request.credit_target), back, packet.trim, nic);
                if let Some(given) = known {
                    self.give(peer, back, given, nic);
                }
            }
            Header::Paths(header) => self.between_paths(port, &packet, header, nic),
        }
    }

    fn timer<N: Nic<Uet<C, P>>>(&mut self, timer: Timer<P::Timer>, nic: &mut N) {
        match timer {
            Timer::Loss { dst, class } => self.overdue(Peer::new(dst, class), nic),
            Timer::Probe { dst, class } => self.retry(Peer::new(dst, class), nic),
            Timer::Connection {
                dst,
                class,
                port,
                timer,
            } => self.connection_timer((Peer::new(dst, class), port.into()), timer, nic),
            Timer::Paths(timer) => {
                let (config, of) = (&self.config, None);
                (self.paths).timer(None, timer, &mut endpoint::<C, N>(nic, config, of));
                self.pump(nic);
            }
            Timer::Credit { class } => {
                let mut all = self.granting.iter();
                if let Some(place) = all.position(|granting| granting.class == class) {
                    self.grant(place, nic);
                }
            }
        }
    }

    fn port_idle<N: Nic<Uet<C, P>>>(&mut self, port: u32, nic: &mut N) {
        if nic.is_up(port) {
            self.down &= !bit(port);
        }
        match &mut self.serving[..] {
            [serving] => {
                serving.busy &= !bit(port);
                self.serve::<false, N>(0, nic);
            }
            _ => self.packet_left(port, nic),
        }
    }

    fn link_changed<N: Nic<Uet<C, P>>>(&mut self, port: u32, nic: &mut N) {
        self.down &= !bit(port);
        if !nic.is_up(port) {
            // `port_idle` says when it is up again
            self.down |= bit(port);
            nic.notify_idle(port);
        }
        self.pump(nic);
    }
}
