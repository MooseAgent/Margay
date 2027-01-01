//! the Ultra Ethernet transport (UE 1.1), its unordered delivery (RUD), with what MRC adds
//! against failed paths and ports.
//! everything one host sends another is one PDC, one flow after the other (3.5.8.1). PDS numbers
//! its packets and repairs loss: coalesced ACKs with a SACK bitmap, a NACK for a packet that
//! arrives trimmed, an RTO. CMS limits what it sends, by a window at the sender (NSCC),
//! credit from the receiver (RCCC) or both, and gives each packet an entropy value (EV),
//! which picks the path. with several ports it sends on every plane: an idle port takes the
//! next packet.
//! simplified: a PDC is there from its first packet on and never fails, and a receiver
//! answers at once, so its service time is zero. every PDC has a CCC of its own.
//! not written: TFC, ROD

mod ccc;
pub mod nscc;
pub mod rccc;
mod spray;

pub use spray::Spraying;

use super::app::ReceivedFlow;
use super::directory::HostId;
use super::host::{Flow, Nic, Transport, ports_to};
use super::packet::{Address, Ecn, Packet, Trim};
use super::peers::{Peer, Peers};
use super::port::CLASSES;
use super::psn::{PsnSet, nearest};
use super::random::Random;
use crate::kernel::{Duration, Time};
use ccc::Ccc;
use rccc::Pacer;
use spray::{Feedback, Paths};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

/// `presets::ue_1_1` has the standard's defaults
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Config {
    /// payload bytes of a full packet
    pub mss: u32,
    /// header bytes of a packet with data, and all of any other packet
    pub header: u32,
    /// traffic class of data, and of data sent again. everything else goes in class 0. a flow with
    /// a class of its own has all its data in that
    pub class: u8,
    pub rtx_class: u8,
    /// congestion control, and with neither a sender sends as fast as its ports do. with
    /// `rccc` the port that faces a receiver is not to mark (3.6.14)
    pub nscc: Option<nscc::Config>,
    pub rccc: Option<rccc::Config>,
    pub spraying: Spraying,
    /// EVs a sender uses at a time on each plane
    pub evs: u16,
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
    /// how often a sender tries what it has given up: with `Spraying::Retire` an EV that
    /// lost a packet, and a port the receiver says is down. longer than an RTT
    pub probe_interval: Duration,
}

impl Config {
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
/// `Config::start_psn` on, and goes on from 0 after 2^32 - 1
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Header {
    Request(Request),
    Ack(Ack),
    Nack(Nack),
    Probe(Probe),
    Credit(Credit),
    CreditRequest(CreditRequest),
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
pub struct Request {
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
    pub ar: bool,
    /// sent before
    pub retx: bool,
    /// `Flow::tag`
    pub tag: u64,
}

/// the packet that caused an answer
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub struct Trigger {
    /// its PSN, or if it is a probe its number
    pub psn: u32,
    pub path: Path,
    /// it came with ECN-CE
    pub m: bool,
    pub retx: bool,
    /// it is a probe
    pub p: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub struct Ack {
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
}

/// `trigger` arrived trimmed
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub struct Nack {
    pub src: HostId,
    pub class: u8,
    pub trigger: Trigger,
    /// trimmed by the port that faces the receiver
    pub last_hop: bool,
}

/// asks for an ACK, and so whether its path works. it has no PSN
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub struct Probe {
    pub src: HostId,
    pub class: u8,
    pub number: u32,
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

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Timer {
    /// of the PDC to a host: an RTO or `EarlyLoss::tail_loss_time` is over
    Loss { dst: HostId, class: u8 },
    /// of the PDC to a host: `Config::probe_interval` is over
    Probe { dst: HostId, class: u8 },
    /// the next Credit CP of a class may leave
    Credit { class: u8 },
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
pub struct Uet {
    config: Arc<Config>,
    random: Random,
    /// the PDCs it sends on, by receiver and class
    senders: Peers<Sender>,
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
struct Sender {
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
    /// the number of the latest probes, and when they left
    asked: (u32, Time),
    /// when the `Timer::Loss` that counts is due. others may still come
    timer: Option<Time>,
    /// how often the RTO is doubled now
    backoff: u32,
    ccc: Ccc,
    /// the receiver's count when last heard
    rcvd_bytes: u32,
    planes: Box<[Plane]>,
    /// a bit per plane: the receiver's link is down there, as it last said
    peer_down: u16,
    /// in `Uet::ready`
    queued: bool,
    /// a `Timer::Probe` is pending
    probing: bool,
}

#[derive(Clone)]
struct Plane {
    /// where the receiver attaches. if it does not, there are no EVs
    to: Address,
    /// the number of its port there, if it has one
    there: Option<u32>,
    paths: Paths,
}

/// a flow at its sender
#[derive(Clone)]
struct Sending {
    flow: Flow,
    began: Time,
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
    flow: u32,
    bytes: u32,
    /// times sent again: 2 stands for more
    again: u8,
    /// in `Sender::rtx`
    lost: bool,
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
    ack_gen_count: u32,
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

/// the place of `port` in a set of ports
fn bit(port: u32) -> u16 {
    1u16.checked_shl(port).expect("at most 16 ports")
}

/// a packet without data
fn control(
    config: &Config,
    (src, dst): (Address, Address),
    entropy: u32,
    header: Header,
) -> Packet<Header> {
    Packet {
        entropy,
        ..Packet::new(dst, src, config.header, header)
    }
}

impl Sender {
    fn new<N: Nic<Uet>>(peer: Peer, config: &Config, random: &mut Random, nic: &N) -> Sender {
        let dst = peer.host();
        let (directory, leads) = (nic.directory(), ports_to(nic, dst));
        let plane = |port| {
            let to = nic.remote_address(port, dst);
            let count = to.map_or(0, |to| directory.paths(nic.address(port), to));
            let routes = (directory.multipath(), count);
            let evs = match leads.contains(&port) {
                true => config.evs,
                false => 0,
            };
            let mut addresses = directory.addresses(dst).iter();
            Plane {
                to: to.unwrap_or(Address::LINK),
                there: (addresses.position(|at| Some(*at) == to)).map(|port| port as u32),
                paths: Paths::new(config.spraying, evs, routes, random),
            }
        };
        let planes: Box<[Plane]> = (0..nic.ports()).map(plane).collect();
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
            asked: (0, Time::ZERO),
            timer: None,
            backoff: 0,
            ccc: Ccc::new(config, nic.now()),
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
    fn sent_at(&mut self, trigger: &Trigger) -> Option<Time> {
        if trigger.p {
            let (number, at) = self.asked;
            return (number == trigger.psn).then_some(at);
        }
        let sent = self.unacked(self.psn(trigger.psn))?;
        (sent.again == u8::from(trigger.retx)).then_some(sent.at)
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
        let is_down = |plane: &Plane| plane.there.is_some_and(|there| down & bit(there) != 0);
        let down = planes.filter(|(_, plane)| is_down(plane));
        down.fold(0, |bits, (port, _)| bits | bit(port))
    }

    /// may send on plane `port`: its link is up at both ends, and an EV is left there
    fn uses(&self, port: u32, down: u16) -> bool {
        let plane = self.planes.get(port as usize);
        (down | self.peer_down) & bit(port) == 0 && plane.is_some_and(|plane| plane.paths.usable())
    }

    /// one packet on plane `port`: the lowest to send again, else the next of the flow
    /// whose turn it is. `busy` PDCs have something to send. returns whether it was sent before
    #[inline(always)]
    fn transmit<N: Nic<Uet>>(
        &mut self,
        (port, busy): (u32, usize),
        (config, random): (&Config, &mut Random),
        nic: &mut N,
    ) -> bool {
        let now = nic.now();
        let Plane { to, paths, .. } = &mut self.planes[port as usize];
        let (dst, (ev, entropy)) = (*to, paths.next(random));
        let path = Path {
            port: port as u8,
            ev,
        };
        let again = self.rtx.pop_first();
        let retx = again.is_some();
        let (psn, flow, bytes, last) = match again {
            Some(psn) => {
                let sent = self.slot(psn).expect("what is to send again was sent");
                (sent.at, sent.path, sent.lost) = (now, path, false);
                sent.again = (sent.again + 1).min(2);
                (psn, sent.flow, sent.bytes, false)
            }
            None => {
                let psn = self.una + self.sent.len() as u64;
                let sending = (self.flows.get_mut(self.begun)).expect("asked by `may_send`");
                let flow = sending.flow.id;
                let before = u64::from(sending.sent) * u64::from(config.mss);
                let payload = (sending.flow.size - before).min(config.mss.into());
                let bytes = config.header + payload as u32;
                sending.sent += 1;
                let last = sending.sent == sending.packets;
                self.begun += usize::from(last);
                self.sent.push_back(Sent {
                    at: now,
                    path,
                    flow,
                    bytes,
                    again: 0,
                    lost: false,
                });
                (psn, flow, bytes, last)
            }
        };
        if retx {
            self.again.push_back((now, psn));
        }
        self.last = now;
        let due = now + self.timeout(config);
        if self.timer.is_none_or(|timer| due < timer) {
            self.watch(config, nic);
        }
        let (ask, credit_target) = self.ccc.on_send(config, bytes.into(), busy);
        let class = self.peer.class();
        let sending = self.sending(flow);
        sending.retransmits += u32::from(retx);
        let request = Request {
            src: nic.host(),
            class,
            psn: psn as u32,
            flow,
            packets: sending.packets,
            payload: bytes - config.header,
            path,
            entropy,
            credit_target,
            ar: retx || last || ask,
            retx,
            tag: sending.flow.tag,
        };
        let packet = Packet {
            entropy,
            class: match retx {
                true => config.rtx_class_of(class),
                false => class,
            },
            ecn: Ecn::Ect,
            trim: Trim::Trimmable,
            ..Packet::new(dst, nic.address(port), bytes, Header::Request(request))
        };
        nic.send(port, packet);
        retx
    }

    /// a flow one of whose packets is not acknowledged
    fn sending(&mut self, flow: u32) -> &mut Sending {
        let place = self.place(flow);
        &mut self.flows[place]
    }

    /// its place in `flows`, which is most often the first
    #[inline(always)]
    fn place(&self, flow: u32) -> usize {
        match self.flows.front() {
            Some(first) if first.flow.id == flow => 0,
            _ => self.find(flow),
        }
    }

    #[inline(never)]
    fn find(&self, flow: u32) -> usize {
        let place = self
            .flows
            .binary_search_by_key(&flow, |sending| sending.flow.id);
        place.expect("it is not done")
    }

    /// what the ACK says has arrived. returns the flows that have now arrived in full
    fn acknowledge(&mut self, ack: &Ack) -> Vec<Sending> {
        let caused = (!ack.trigger.p).then_some(self.psn(ack.trigger.psn));
        let (cack, sack) = (self.psn(ack.cack_psn), self.psn(ack.sack_psn));
        let mut complete: Vec<Sending> = (self.acked.next()..cack)
            .chain(caused)
            .filter_map(|psn| self.arrived(psn))
            .collect();
        let mut news = ack.sack_bitmap & !self.acked.word(sack / 64);
        while news != 0 {
            complete.extend(self.arrived(sack + u64::from(news.trailing_zeros())));
            news &= news - 1;
        }
        let next = self.acked.next();
        self.sent.drain(..(next - self.una) as usize);
        self.una = next;
        complete
    }

    fn arrived(&mut self, psn: u64) -> Option<Sending> {
        let sent = self.unacked(psn)?;
        self.acked.insert(psn);
        if sent.lost {
            // it was not, and the bytes the receiver counts leave the window a second time
            self.rtx.remove(&psn);
            self.ccc.remove(sent.bytes.into());
            self.ccc.on_spurious_loss(sent.bytes.into());
        }
        let place = self.place(sent.flow);
        let sending = &mut self.flows[place];
        sending.acked += 1;
        if sending.acked < sending.packets {
            return None;
        }
        self.begun -= 1;
        self.flows.remove(place)
    }

    /// `psn`, sent and not acknowledged, is to be sent again. returns its flow
    fn repeat(&mut self, psn: u64) -> &mut Sending {
        let sent = self.slot(psn).expect("it was sent");
        sent.lost = true;
        let (flow, bytes) = (sent.flow, sent.bytes);
        self.rtx.insert(psn);
        self.ccc.add(bytes.into());
        self.sending(flow)
    }

    /// takes `psn`, which is in flight, for lost. returns its flow
    fn lose(&mut self, now: Time, psn: u64, config: &Config, down: u16) -> &mut Sending {
        let sent = *self.slot(psn).expect("it is in flight");
        self.ccc.on_inferred_loss(config, sent.bytes.into());
        // a link that is down at one end says nothing of the paths between
        if (down | self.peer_down) & bit(sent.path.port.into()) == 0 {
            self.feedback(now, sent.path, Feedback::Lost);
        }
        self.repeat(psn)
    }

    fn paths(&mut self, path: Path) -> &mut Paths {
        &mut self.planes[usize::from(path.port)].paths
    }

    fn feedback(&mut self, now: Time, path: Path, feedback: Feedback) {
        self.paths(path).feedback(now, path.ev, feedback);
    }

    /// takes for lost what the SACK lacks and left a reordering window before `trigger`, when
    /// the packet left that caused it
    fn infer_lost(&mut self, now: Time, ack: &Ack, trigger: Time, config: &Config, down: u16) {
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
                    self.lose(now, psn, config, down).missed += 1;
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
    fn watch<N: Nic<Uet>>(&mut self, config: &Config, nic: &mut N) {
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
    fn ask<N: Nic<Uet>>(
        &mut self,
        (config, random): (&Config, &mut Random),
        down: u16,
        nic: &mut N,
    ) {
        self.asked = (self.asked.0.wrapping_add(1), nic.now());
        self.last = nic.now();
        let ports = 0..self.planes.len() as u32;
        let ports: Vec<u32> = ports.filter(|port| self.uses(*port, down)).collect();
        let last = self.una + self.sent.len() as u64 - 1;
        let words = (self.una / 64..=last / 64).filter(|word| self.acked.word(*word) != u64::MAX);
        for (word, port) in words.zip(ports.iter().cycle()) {
            let ev = self.planes[*port as usize].paths.next(random);
            self.probe((*port, ev), word * 64, config, nic);
        }
    }

    /// in the class of data, so that the probe stays behind what left before it
    fn probe<N: Nic<Uet>>(
        &self,
        (port, (ev, entropy)): (u32, (u16, u32)),
        psn: u64,
        config: &Config,
        nic: &mut N,
    ) {
        let probe = Probe {
            src: nic.host(),
            class: self.peer.class(),
            number: self.asked.0,
            psn: psn as u32,
            path: Path {
                port: port as u8,
                ev,
            },
            entropy,
        };
        let ends = (nic.address(port), self.planes[port as usize].to);
        let packet = Packet {
            class: self.peer.class(),
            ..control(config, ends, entropy, Header::Probe(probe))
        };
        nic.send(port, packet);
    }

    /// a probe for every EV given up, and at least one for every port the receiver says is
    /// down
    fn retry<N: Nic<Uet>>(
        &mut self,
        (config, random): (&Config, &mut Random),
        down: u16,
        nic: &mut N,
    ) {
        self.asked = (self.asked.0.wrapping_add(1), nic.now());
        for port in (0..self.planes.len() as u32).filter(|port| down & bit(*port) == 0) {
            let paths = &mut self.planes[port as usize].paths;
            let mut evs = paths.probe();
            if evs.is_empty() && self.peer_down & bit(port) != 0 {
                evs.push(paths.next(random));
            }
            for ev in evs {
                self.probe((port, ev), self.una, config, nic);
            }
        }
    }

    /// a Credit Request CP, if one is due
    fn seek_credit<N: Nic<Uet>>(
        &mut self,
        (config, random): (&Config, &mut Random),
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
        {
            let Plane { to, paths, .. } = &mut self.planes[port as usize];
            let (_, entropy) = paths.next(random);
            let request = CreditRequest {
                src: nic.host(),
                class: self.peer.class(),
                credit_target,
                entropy,
            };
            let ends = (nic.address(port), *to);
            nic.send(
                port,
                control(config, ends, entropy, Header::CreditRequest(request)),
            );
        }
        if !was_dry && self.ccc.ask_again(rto).is_some() {
            self.watch(config, nic);
        }
    }

    /// probes go on while something was given up and there is something to send
    fn keep_probing<N: Nic<Uet>>(&mut self, config: &Config, nic: &mut N) {
        let given_up = self.peer_down != 0 || self.planes.iter().any(|plane| plane.paths.bad() > 0);
        if given_up && !self.flows.is_empty() && !std::mem::replace(&mut self.probing, true) {
            let (dst, class) = (self.peer.host(), self.peer.class());
            nic.timer(config.probe_interval, Timer::Probe { dst, class });
        }
    }
}

impl Uet {
    /// `random`: the stream this host draws its entropy values with
    pub fn new(config: Config, random: Random) -> Uet {
        assert!(config.evs > 0, "a sender uses one EV at least");
        Uet {
            config: Arc::new(config),
            random,
            senders: Peers::default(),
            receivers: Peers::default(),
            granting: Vec::new(),
            serving: Vec::new(),
            down: 0,
        }
    }

    /// cwnd of NSCC toward `dst` in bytes, once a flow has started there. this and what follows is
    /// of the PDC in `Config::class`
    pub fn cwnd(&self, dst: HostId) -> Option<u64> {
        self.senders
            .get(Peer::new(dst, self.config.class))?
            .ccc
            .cwnd()
    }

    /// bytes of the packets that have arrived from `src`, headers included, none twice
    pub fn rcvd_bytes(&self, src: HostId) -> u64 {
        self.receivers
            .get(Peer::new(src, self.config.class))
            .map_or(0, |receiver| receiver.rcvd_bytes)
    }

    /// per plane: EVs that lost a packet toward `dst` and are not used now.
    /// `Spraying::Retire` only
    pub fn given_up(&self, dst: HostId) -> impl Iterator<Item = usize> {
        let planes = self.senders.get(Peer::new(dst, self.config.class));
        let planes = planes.map(|sender| sender.planes.iter());
        planes.into_iter().flatten().map(|plane| plane.paths.bad())
    }

    /// how many PDCs of a class have something to send, with one that is about to
    fn busy(&self, class: u8) -> usize {
        let mut serving = self.serving.iter().filter(|serving| serving.class == class);
        serving.next().map_or(0, |serving| serving.ready.len()) + 1
    }

    /// puts a PDC in line for a port if it may send and is not in line, and gives each idle port
    /// the next packet of the PDC whose turn it is
    fn wake<N: Nic<Uet>>(&mut self, peer: Peer, nic: &mut N) {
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
            sender.seek_credit((&self.config, &mut self.random), (self.down, busy), nic);
        }
        self.pump(nic);
    }

    #[inline(always)]
    fn pump<N: Nic<Uet>>(&mut self, nic: &mut N) {
        match self.serving.len() {
            1 => self.serve::<false, N>(0, nic),
            _ => self.pump_all(nic),
        }
    }

    /// each class has one packet at a port, which picks the class
    #[inline(never)]
    fn pump_all<N: Nic<Uet>>(&mut self, nic: &mut N) {
        for at in 0..self.serving.len() {
            self.serve::<true, N>(at, nic);
        }
    }

    /// `MORE`: than one class
    fn serve<const MORE: bool, N: Nic<Uet>>(&mut self, at: usize, nic: &mut N) {
        let ports = nic.ports();
        let turn = self.serving[at].turn;
        for port in (turn..ports).chain(0..turn) {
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
                let sends = sender.ccc.can_send(&self.config) && sender.uses(port, self.down);
                if sends {
                    let busy = serving.ready.len() + 1;
                    let with = (&*self.config, &mut self.random);
                    let again = sender.transmit((port, busy), with, nic);
                    if MORE {
                        serving.again &= !bit(port);
                        serving.again |= if again { bit(port) } else { 0 };
                    }
                }
                sender.queued = sender.ccc.can_send(&self.config);
                if sender.queued {
                    serving.ready.push_back(sender.peer);
                }
                if sends {
                    serving.busy |= bit(port);
                    serving.turn = (port + 1) % ports;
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
    fn packet_left<N: Nic<Uet>>(&mut self, port: u32, nic: &mut N) {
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
    fn listen<N: Nic<Uet>>(&self, port: u32, nic: &mut N) {
        let there = self.serving.iter();
        let there = there.filter(|serving| serving.busy & bit(port) != 0);
        let classes = there.fold(0, |classes, serving| {
            classes | 1 << self.class_at(serving, port)
        });
        if classes != 0 {
            nic.notify_empty(port, classes);
        }
    }

    /// `header` back to where a packet came from, with that packet's entropy value: on the
    /// plane it came on, or with that link down on another
    fn reply<N: Nic<Uet>>(
        &self,
        (peer, port, to): (HostId, u32, Address),
        entropy: u32,
        header: Header,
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
    fn request<N: Nic<Uet>>(
        &mut self,
        port: u32,
        packet: &Packet<Header>,
        request: &Request,
        nic: &mut N,
    ) {
        let (src, back) = (nic.host(), (request.src, port, packet.src));
        let trigger = Trigger {
            psn: request.psn,
            path: request.path,
            m: packet.ecn == Ecn::Ce,
            retx: request.retx,
            p: false,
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
            };
            return self.reply(back, request.entropy, Header::Nack(nack), nic);
        }
        let complete = !duplicate && receiver.accept(psn, packet.bytes, request, &self.config);
        let gaps = receiver.arrived.has_gaps();
        let owed = receiver.owed && !gaps;
        receiver.owed = (receiver.owed || request.ar) && gaps;
        let due = receiver.ack_gen_count >= self.config.ack_gen_trigger;
        if first || duplicate || trigger.m || request.ar || owed || due {
            receiver.ack_gen_count = 0;
            let word = receiver.next_word();
            let ack = receiver.ack(word, trigger, (src, class, self.down));
            self.reply(back, request.entropy, Header::Ack(ack), nic);
        }
        if complete {
            nic.received(ReceivedFlow::new(request.src, request.flow, request.tag));
        }
    }

    fn ack<N: Nic<Uet>>(&mut self, ack: Ack, nic: &mut N) {
        let (config, now) = (&self.config, nic.now());
        let peer = Peer::new(ack.src, ack.class);
        let Some(sender) = self.senders.get_mut(peer) else {
            return;
        };
        let Trigger { path, m, p, .. } = ack.trigger;
        let sent_at = sender.sent_at(&ack.trigger);
        let complete = sender.acknowledge(&ack);
        let mut newly_rcvd_bytes = 0;
        if let Some(more) = since(ack.rcvd_bytes, sender.rcvd_bytes) {
            newly_rcvd_bytes = u64::from(more) << 8;
            sender.rcvd_bytes = ack.rcvd_bytes;
            sender.peer_down = sender.planes_down(ack.down);
        }
        match (p, m) {
            (true, _) => sender.paths(path).passed(path.ev),
            (false, true) => sender.feedback(now, path, Feedback::Marked),
            (false, false) => sender.feedback(now, path, Feedback::Good),
        }
        let rtt = sent_at.filter(|_| !p).map(|at| now - at);
        (sender.ccc).on_ack(config, now, newly_rcvd_bytes, m, rtt);
        // a packet sent again says nothing of the others: in a class of its own it overtakes
        if let Some(at) = sent_at.filter(|_| !ack.trigger.retx) {
            sender.infer_lost(now, &ack, at, config, self.down);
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
                fct: now - sending.began,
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

    fn nack<N: Nic<Uet>>(&mut self, nack: Nack, nic: &mut N) {
        let (config, now) = (&self.config, nic.now());
        let peer = Peer::new(nack.src, nack.class);
        let Some(sender) = self.senders.get_mut(peer) else {
            return;
        };
        // acknowledged meanwhile, or taken for lost already: nothing in flight to take back
        let Trigger { psn, path, m, .. } = nack.trigger;
        let psn = sender.psn(psn);
        let Some(sent) = sender.in_flight(psn) else {
            return;
        };
        let rtt = sender.sent_at(&nack.trigger).map(|at| now - at);
        (sender.ccc).on_nack(config, now, sent.bytes.into(), rtt, nack.last_hop);
        sender.repeat(psn).trimmed += 1;
        // no other path would have spared a packet its last hop
        let feedback = match (nack.last_hop, m) {
            (false, _) => Feedback::Trimmed,
            (true, true) => Feedback::Marked,
            (true, false) => Feedback::Good,
        };
        sender.feedback(now, path, feedback);
        self.wake(peer, nic);
    }

    /// every packet that left an RTO ago and is still in flight is taken for lost. if the
    /// last one left a tail loss time ago, asks for what has arrived
    fn overdue<N: Nic<Uet>>(&mut self, peer: Peer, nic: &mut N) {
        let busy = self.busy(peer.class());
        let (config, now) = (&self.config, nic.now());
        let Some(sender) = self.senders.get_mut(peer) else {
            return;
        };
        if sender.timer != Some(now) {
            return;
        }
        sender.timer = None;
        let rto = sender.rto(config);
        let mut expired = false;
        while let Some((at, psn)) = sender.oldest()
            && at + rto <= now
        {
            sender.lose(now, psn, config, self.down).timeouts += 1;
            expired = true;
        }
        if expired {
            sender.backoff = (sender.backoff + 1).min(config.rto_doublings);
        }
        if let Some(early) = config.early_loss
            && sender.last + early.tail_loss_time <= now
            && sender.oldest().is_some()
        {
            sender.ask((config, &mut self.random), self.down, nic);
        }
        sender.seek_credit((config, &mut self.random), (self.down, busy), nic);
        sender.watch(config, nic);
        sender.keep_probing(config, nic);
        self.wake(peer, nic);
    }

    /// `src` wants credit up to `target`, by a packet that came as `trim` says. what it was
    /// given, if that is no news
    fn wanted<N: Nic<Uet>>(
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
            pacer.trimmed(src, config);
        }
        if !*pacing {
            self.grant(place, nic);
        }
        known
    }

    /// the next Credit CP of a class, if any is to be sent
    fn grant<N: Nic<Uet>>(&mut self, place: usize, nic: &mut N) {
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

    fn give<N: Nic<Uet>>(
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

    fn retry<N: Nic<Uet>>(&mut self, peer: Peer, nic: &mut N) {
        let Some(sender) = self.senders.get_mut(peer) else {
            return;
        };
        sender.probing = false;
        if !sender.flows.is_empty() {
            sender.retry((&self.config, &mut self.random), self.down, nic);
            sender.keep_probing(&self.config, nic);
        }
    }

    fn probed<N: Nic<Uet>>(&mut self, (port, from): (u32, Address), probe: Probe, nic: &mut N) {
        let trigger = Trigger {
            psn: probe.number,
            path: probe.path,
            m: false,
            retx: false,
            p: true,
        };
        let (start, class) = (self.config.start_psn, probe.class);
        let peer = Peer::new(probe.src, class);
        let receiver = (self.receivers).get_or_make(peer, || Receiver::new(start));
        let word = receiver.psn(probe.psn) / 64;
        let ack = receiver.ack(word, trigger, (nic.host(), class, self.down));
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
    fn accept(&mut self, psn: u64, bytes: u32, request: &Request, config: &Config) -> bool {
        self.arrived.insert(psn);
        self.rcvd_bytes += u64::from(bytes);
        self.ack_gen_count += request.payload.max(config.ack_gen_min_pkt_add);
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
    fn ack(&self, word: u64, trigger: Trigger, (src, class, down): (HostId, u8, u16)) -> Ack {
        Ack {
            src,
            class,
            trigger,
            cack_psn: self.arrived.next() as u32,
            sack_psn: (word * 64) as u32,
            sack_bitmap: self.arrived.word(word),
            rcvd_bytes: self.rcvd_bytes.div_ceil(256) as u32,
            down,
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

impl Transport for Uet {
    type Header = Header;
    type Timer = Timer;
    type Record = Completion;

    const FLOW_CLASSES: bool = true;
    const USES_ALL_PORTS: bool = true;

    fn share(&mut self, other: &Uet) {
        if self.config == other.config {
            self.config = other.config.clone();
        }
    }

    fn start<N: Nic<Uet>>(&mut self, flow: Flow, nic: &mut N) {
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
        let make = || Sender::new(peer, &self.config, &mut self.random, nic);
        let sender = self.senders.get_or_make(peer, make);
        if sender.flows.is_empty() {
            sender.ccc.restart();
        }
        (sender.ccc).add(flow.size + u64::from(packets) * u64::from(self.config.header));
        let sending = Sending {
            flow,
            began: nic.now(),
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

    // large, and what it calls is inline in it, but not once it is itself inline in a visit
    #[inline(never)]
    fn receive<N: Nic<Uet>>(&mut self, port: u32, packet: Packet<Header>, nic: &mut N) {
        match packet.header {
            Header::Request(request) => {
                self.request(port, &packet, &request, nic);
                let back = (port, packet.src, request.entropy);
                let peer = Peer::new(request.src, request.class);
                self.wanted((peer, request.credit_target), back, packet.trim, nic);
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
        }
    }

    fn timer<N: Nic<Uet>>(&mut self, timer: Timer, nic: &mut N) {
        match timer {
            Timer::Loss { dst, class } => self.overdue(Peer::new(dst, class), nic),
            Timer::Probe { dst, class } => self.retry(Peer::new(dst, class), nic),
            Timer::Credit { class } => {
                let mut all = self.granting.iter();
                if let Some(place) = all.position(|granting| granting.class == class) {
                    self.grant(place, nic);
                }
            }
        }
    }

    fn port_idle<N: Nic<Uet>>(&mut self, port: u32, nic: &mut N) {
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

    fn link_changed<N: Nic<Uet>>(&mut self, port: u32, nic: &mut N) {
        self.down &= !bit(port);
        if !nic.is_up(port) {
            // `port_idle` says when it is up again
            self.down |= bit(port);
            nic.notify_idle(port);
        }
        self.pump(nic);
    }
}
