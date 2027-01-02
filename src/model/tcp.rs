//! TCP: loss recovery as `Recovery` says and the RTO of RFC 6298, under every congestion
//! control. `Algorithm` has those written here, and `CongestionControl` is what another one
//! implements. DCTCP reacts to ECN on top, as its paper has it (Alizadeh et al., SIGCOMM
//! 2010) or as Linux does (`Reduction`).
//! simplified: the receive window is a constant, and every segment but a flow's last is full

pub mod bbr;
pub mod bbr3;
mod board;
mod congestion;
pub mod cubic;
mod filter;
mod lia;
pub mod mptcp;
mod reno;
mod route;
mod sender;
pub mod vegas;

pub use bbr::Bbr;
pub use bbr3::Bbr3;
pub use congestion::{
    Ack, Algorithm, CaState, CongestionControl, Control, Delivery, LostSegment, RateSample,
    Subflow, Window,
};
pub use cubic::{Cubic, LinuxCubic};
pub use lia::Lia;
pub use mptcp::Mptcp;
pub use reno::{Increase, Reno};
pub use vegas::Vegas;

use super::app::ReceivedFlow;
use super::checks::{
    check_class, check_control, check_order, check_range, check_sizes, check_span,
    check_thresholds, check_wait,
};
use super::directory::{HostId, Source};
use super::host::{Flow, MessageHandler, Nic, Transport, resolve};
use super::packet::{Address, Ecn, Packet};
use super::paths::{self, PathSelection, Probed, Reply};
use crate::kernel::{Duration, Time};
use route::{Connection, Host, HostEndpoint};
use sender::{Kept, Sender};
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::convert::Infallible;

#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// payload bytes of a full segment
    pub mss: u32,
    /// header bytes of a segment, and all of an ACK
    pub header_size: u32,
    /// in segments
    pub initial_window: u32,
    /// one connection carries the flows from a host to another, one after another: a flow
    /// goes on with the window and the RTT of the one before it. an algorithm that sets the
    /// pace itself begins anew. none: each flow has a connection of its own
    pub persistent_connections: Option<IdleRestart>,
    /// a connection begins with a SYN, and its first segment leaves once the SYN ACK has come.
    /// none: data goes at once
    pub handshake: Option<Handshake>,
    /// for connections that are there already: the RTT that their handshake has measured. without
    /// it the first is that of the first segment, and an RTO after an incast is longer
    pub handshake_rtt: Option<Duration>,
    /// segments the receiver has room for, the most in flight whatever cwnd allows
    pub receive_window: Option<u32>,
    /// also the first RTO
    pub min_rto: Duration,
    /// where the RTO stops growing. at `min_rto` it is always that
    pub max_rto: Duration,
    pub rto_rule: RtoRule,
    /// RACK: the probe for a loss at the tail, and the timer for a segment that is late, wait
    /// this much longer than RFC 8985 has them, and at most until the RTO. an ACK that shows
    /// the loss does not wait. 2 ms in Linux, which is many RTTs of a data center
    pub timer_margin: Duration,
    pub ecn: EcnMode,
    pub recovery: Recovery,
    /// probe mode of pFabric: after so many RTOs in a row without an ACK a sender sends one
    /// byte at each, and goes on with the next ACK. needs `Recovery::Timeout`.
    /// simplified: that byte does not count as delivered
    pub probe_mode_after: Option<u32>,
    /// segments leave evenly over an RTT, not in bursts. for an algorithm that sets no pace
    /// itself, from the first RTT sample on
    pub pacing: Option<Pacing>,
    /// delayed ACK (RFC 1122, RFC 5681): the receiver acknowledges every second segment,
    /// and a lone one after this long. keep it below `min_rto`. with DCTCP it also
    /// acknowledges at once when the CE state of arrivals changes (the paper's Figure 10).
    /// `None`: every segment is acknowledged at once
    pub delayed_ack: Option<Duration>,
    /// new segments that may leave at once, whatever cwnd allows. the next leave with the
    /// next ACK. `maxburst_` of ns-2
    pub max_burst: Option<u32>,
    /// NewReno: each of the first two duplicate ACKs sends a new segment beyond cwnd
    /// (RFC 3042)
    pub limited_transmit: bool,
    /// a segment that arrives again is acknowledged again (RFC 9293). such an ACK counts as
    /// a duplicate, so NewReno sends more after it sent something again in vain. without it,
    /// as one simulator has it, a flow that lost its last ACKs never ends
    pub ack_duplicates: bool,
    /// networks that take turns, as TDTCP has them (Chen et al., SIGCOMM 2022). a switch's
    /// program tells the hosts which is there (`Tdn`), and a sender has a window, an RTT,
    /// losses and an algorithm of its own for each. 1: TCP. more need `Recovery::Rack`
    pub tdns: u8,
    /// traffic class of segments, and of ACKs
    pub class: u8,
    pub ack_class: u8,
    /// PIAS (Bai et al., NSDI 2015): a segment goes one class down from `class` for each of
    /// these that is less than the bytes of its flow before it
    pub demotion_thresholds: &'static [u64],
    pub rank: Rank,
    /// Protective ReRoute (Wetherall et al., SIGCOMM 2023): a connection moves to another path
    /// at every RTO, and its ACKs do each time a segment arrives again, from the second on.
    /// whatever its `PathSelection` says: 1 is added to the entropy value each time
    pub protective_reroute: bool,
}

/// a SYN and a SYN ACK, as large as an ACK. simplified: the ACK of the SYN ACK is that which the
/// first segment has
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Handshake {
    /// a SYN without an answer goes again after this long, and then each time after twice as long
    pub timeout: Duration,
    /// SYNs at most. a flow without an answer to the last one never begins
    pub max_syns: u32,
}

/// what the RTO is, and when it starts again
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum RtoRule {
    /// SRTT + 4 RTTVAR, and `min_rto` at least. it starts again when new data is acknowledged
    /// (RFC 6298)
    Rfc6298,
    /// the same with 4 RTTVAR of `min_rto` at least, so that the RTO is always so much more than
    /// the RTT. it also starts again when the first segment leaves again, so that few expire in
    /// a recovery. the probe for a segment that is alone in flight goes when the RTO is over
    Linux,
}

/// how a sender finds losses and repairs them
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Recovery {
    /// three duplicate ACKs, and one segment again per RTT (RFC 5681, RFC 6582)
    NewReno,
    /// with SACK, by count, as ns-3 has RFC 6675: a segment is lost once 3 after it have
    /// arrived, and a recovery with nothing else to send sends again all that has not. a loss
    /// at the tail alone, or one that is lost again, waits for the RTO
    Sack,
    /// with SACK, by time: RACK and tail loss probes (RFC 8985), and proportional rate
    /// reduction (RFC 9937). an ACK has the first SACK block alone. if a timestamp (RFC
    /// 3522) or DSACK (RFC 3708) shows that nothing was lost, cwnd and ssthresh are again
    /// what they were
    Rack,
    /// with SACK, by the RTO alone, as pFabric. as in its ns-2, cwnd counts from the first
    /// segment that is not acknowledged, whatever has arrived after it
    Timeout,
}

/// `Packet::rank` of a segment, for `QueueDiscipline::Pfabric`. that of an ACK is 0
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Rank {
    /// 0
    None,
    /// shortest remaining processing time first: the bytes that its flow has left to deliver.
    /// needs SACK
    Srpt,
    /// least attained service first: the bytes of its flow before it
    Las,
}

/// cwnd over the RTT, in percent
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Pacing {
    pub slow_start: u32,
    pub avoidance: u32,
}

/// what a sender and a receiver make of marks
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum EcnMode {
    /// segments are not ECN-capable: no switch marks them
    Off,
    /// RFC 3168. from a mark on every ACK has ECE, until a segment with CWR comes. on ECE the
    /// algorithm reduces cwnd as for a loss, once per window of data. a segment that is sent again
    /// is not ECN-capable. BBR takes no notice of ECE
    Classic(Reduction),
    /// RFC 8257. an ACK has ECE if its segment was marked, and cwnd shrinks by the share of marks
    Dctcp(Dctcp),
}

/// `presets` has the values of the paper, of Linux and of ns-3
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Dctcp {
    /// gain g of the estimate alpha is 2 to the power of minus this
    pub shift_g: u32,
    /// in parts of 1,024: at 1,024 the first reduction halves cwnd, at 0 it changes nothing
    pub initial_alpha: u32,
    pub reduction: Reduction,
    /// in segments
    pub min_cwnd: u32,
    /// cwnd shrinks by whole segments, rounded down: a cwnd of 10 stays at an alpha of 0.1, where
    /// it is 9.5 without this
    pub whole_segments: bool,
}

/// cwnd of a connection that was without a flow for longer than its RTO
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum IdleRestart {
    /// what it was, but `initial_window` at most (RFC 5681, 4.1)
    Rfc5681,
    /// `initial_window`, also where it was less
    Ns2,
}

/// how a sender reduces cwnd on ECE
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Reduction {
    /// at once, and cwnd grows on, with every ACK but the first of those with ECE: the paper
    Immediate,
    /// at once, and no growth until everything sent before is acknowledged
    Cwr,
    /// over the RTT that follows, by proportional rate reduction (RFC 9937), and no
    /// growth meanwhile: Linux
    Prr,
}

/// header of a TCP packet. `flow` is `Flow::id`, which is also the entropy value of its ACKs until
/// they move to another path. `M`: `PathSelection::Message`
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Header<M = Infallible> {
    Data {
        flow: u32,
        /// first payload byte carried
        seq: u64,
        len: u16,
        flags: Flags,
        /// when it left the sender, as the timestamp option carries
        ts: Time,
        /// `Flow::tag`
        tag: u64,
    },
    Ack {
        flow: u32,
        /// first byte not yet received. 0 without `sack`: a SYN ACK
        ack: u64,
        /// the block of bytes that came after a gap and has the segment it acknowledges:
        /// how far above `ack` it starts, and how long it is. `(0, n + 1)`: that segment had
        /// arrived before (DSACK, RFC 2883) and starts `n` bytes before `ack`, or after it
        sack: (u32, u32),
        /// `ts` of the segment it acknowledges
        ts_echo: Time,
        /// that segment came with CE, or one before it (`EcnMode::Classic`)
        ece: bool,
        /// in use at the receiver
        tdn: Tdn,
    },
    /// of no flow
    Paths(paths::Header<M>),
}

/// of a data segment, where RFC 9293 has them
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Debug)]
pub struct Flags(u8);

impl Flags {
    const FIN: u8 = 1;
    const CWR: u8 = 1 << 7;
    /// asks for a connection, and has no data
    pub const SYN: Flags = Flags(1 << 1);

    pub const fn new(fin: bool, cwr: bool) -> Flags {
        Flags((fin as u8 * Flags::FIN) | (cwr as u8 * Flags::CWR))
    }

    /// it carries the last byte of the flow
    pub const fn fin(self) -> bool {
        self.0 & Flags::FIN != 0
    }

    pub const fn syn(self) -> bool {
        self.0 & Flags::SYN.0 != 0
    }

    /// cwnd was reduced for ECE, and this is the first new segment since (`EcnMode::Classic`)
    pub const fn cwr(self) -> bool {
        self.0 & Flags::CWR != 0
    }
}

/// one of `Config::tdns` networks, from 0 on. a program that sends it to a host says that
/// this one is there from now on
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Debug)]
pub struct Tdn(pub u8);

/// `T`: `PathSelection::Timer`
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Timer<T = Infallible> {
    /// also what RACK waits for
    Rto {
        flow: u32,
    },
    Pace {
        flow: u32,
    },
    /// at the receiver of flow `flow` of `src`
    DelayedAck {
        src: Address,
        flow: u32,
    },
    /// of the path selection, for this flow
    Flow {
        flow: u32,
        timer: T,
    },
    /// of the path selection, for none
    Paths(T),
}

/// what a sender writes to the trace
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Record {
    #[non_exhaustive]
    CwndReduced {
        flow: u32,
        cause: Cause,
        /// bytes after. for `Reduction::Prr`, where it ends
        cwnd: u64,
    },
    /// what was taken for lost was only late, so cwnd is what it was
    #[non_exhaustive]
    CwndRestored { flow: u32, cwnd: u64 },
    /// the last byte of a flow is acknowledged
    #[non_exhaustive]
    Completion {
        flow: u32,
        dst: HostId,
        size: u64,
        /// flow completion time: from `Transport::start` to the last ACK at the sender
        fct: Duration,
        /// segments sent again
        retransmits: u32,
        /// RTO expirations
        timeouts: u32,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Cause {
    /// DCTCP
    Ecn,
    /// three duplicate ACKs: fast retransmit
    DupAcks,
    /// a segment that left later has arrived
    Rack,
    /// RTO
    Timeout,
}

/// a connection that waits for its next flow
type Idle<C, P> = (Kept<C>, Connection<P>);

/// TCP at one host
#[derive(Clone)]
pub struct Tcp<C = Algorithm, P: PathSelection = ()> {
    config: Config,
    /// in use
    tdn: Tdn,
    /// what every flow it sends starts with
    congestion: C,
    paths: P,
    /// by `Flow::id`
    senders: BTreeMap<u32, Box<Sender<C, P>>>,
    /// with `Config::persistent_connections`: what the last flow to a host has left
    idle: BTreeMap<HostId, Box<Idle<C, P>>>,
    /// by sender and `Flow::id`
    receivers: BTreeMap<(Address, u32), Receiver>,
    /// the flows that have arrived: what is left to do for one is to acknowledge its late
    /// segments. apart, so that a segment is looked up among the flows in progress
    arrived: BTreeMap<(Address, u32), Arrived>,
}

#[derive(Clone, Copy)]
struct Arrived {
    size: u64,
    acks: AckEntropy,
}

#[derive(Clone)]
struct Receiver {
    rcv_nxt: u64,
    /// what has come after a gap: blocks of bytes, the end by the start
    ooo: BTreeMap<u64, u64>,
    /// an in-order segment whose ACK is delayed
    delayed: Option<Delayed>,
    /// where the flow ends, once the segment that says so has come
    fin: Option<u64>,
    /// `EcnMode::Classic`: a mark has come, and no CWR since
    ece: bool,
    acks: AckEntropy,
}

/// the entropy value of the ACKs for a flow
#[derive(Clone, Copy)]
struct AckEntropy {
    value: u32,
    duplicates: u32,
}

impl AckEntropy {
    fn new(value: u32) -> AckEntropy {
        AckEntropy {
            value,
            duplicates: 0,
        }
    }

    /// a segment has come that had come before. one may be a tail loss probe, and from the
    /// second on they say that ACKs do not get through
    fn duplicate(&mut self, config: &Config) {
        self.duplicates += 1;
        if config.protective_reroute && self.duplicates > 1 {
            self.value = self.value.wrapping_add(1);
        }
    }
}

#[derive(Clone, Copy)]
struct Delayed {
    ts: Time,
    ce: bool,
    /// when it is acknowledged if no other segment comes
    due: Time,
}

impl EcnMode {
    /// of cwnd, if a mark brings one
    const fn reduction(self) -> Option<Reduction> {
        match self {
            EcnMode::Off => None,
            EcnMode::Classic(reduction) => Some(reduction),
            EcnMode::Dctcp(dctcp) => Some(dctcp.reduction),
        }
    }
}

impl Config {
    /// 1,500 byte packets, an initial window of 2 segments, no ECN, no delayed ACK
    pub const fn new(min_rto: Duration) -> Config {
        Config {
            mss: 1_460,
            header_size: 40,
            initial_window: 2,
            persistent_connections: None,
            handshake: None,
            handshake_rtt: None,
            receive_window: None,
            min_rto,
            max_rto: Duration::from_s(60),
            rto_rule: RtoRule::Rfc6298,
            timer_margin: Duration::ZERO,
            ecn: EcnMode::Off,
            recovery: Recovery::NewReno,
            probe_mode_after: None,
            pacing: None,
            delayed_ack: None,
            max_burst: None,
            limited_transmit: false,
            ack_duplicates: true,
            tdns: 1,
            class: 0,
            ack_class: 0,
            demotion_thresholds: &[],
            rank: Rank::None,
            protective_reroute: false,
        }
    }

    #[track_caller]
    fn check(&self) {
        check_sizes(self.mss, self.header_size);
        check_control("header_size", self.header_size);
        check_range("initial_window", self.initial_window, 1..);
        if let Some(handshake) = self.handshake {
            check_wait("handshake.timeout", handshake.timeout);
            check_range("handshake.max_syns", handshake.max_syns, 1..);
        }
        if let Some(rtt) = self.handshake_rtt {
            check_wait("handshake_rtt", rtt);
        }
        if let Some(segments) = self.receive_window {
            check_range("receive_window", segments, 1..);
        }
        check_wait("min_rto", self.min_rto);
        check_wait("max_rto", self.max_rto);
        check_order(("min_rto", self.min_rto), ("max_rto", self.max_rto));
        check_span("timer_margin", self.timer_margin);
        if let EcnMode::Dctcp(dctcp) = self.ecn {
            check_range("ecn.shift_g", dctcp.shift_g, ..=sender::ONE.ilog2());
            check_range("ecn.initial_alpha", dctcp.initial_alpha, ..=1_024);
            check_range("ecn.min_cwnd", dctcp.min_cwnd, 1..);
        }
        if let Some(rtos) = self.probe_mode_after {
            check_range("probe_mode_after", rtos, 1..);
            assert!(
                self.recovery == Recovery::Timeout,
                "probe_mode_after needs Recovery::Timeout, and recovery is {:?}",
                self.recovery
            );
        }
        if let Some(pacing) = self.pacing {
            check_range("pacing.slow_start", pacing.slow_start, 1..);
            check_range("pacing.avoidance", pacing.avoidance, 1..);
        }
        if let Some(delay) = self.delayed_ack {
            check_wait("delayed_ack", delay);
        }
        if let Some(segments) = self.max_burst {
            check_range("max_burst", segments, 1..);
        }
        check_range("tdns", self.tdns, 1..);
        assert!(
            self.tdns == 1 || self.recovery == Recovery::Rack,
            "tdns is {}, and more than 1 need Recovery::Rack",
            self.tdns
        );
        check_class("class", self.class);
        check_class("ack_class", self.ack_class);
        check_thresholds("demotion_thresholds", self.demotion_thresholds, self.class);
        assert!(
            self.rank != Rank::Srpt || self.recovery != Recovery::NewReno,
            "rank is Srpt, which goes by SACK, and recovery is NewReno"
        );
    }

    /// what `receive_window` is in bytes
    fn room(&self) -> u64 {
        let segments = self.receive_window.map_or(u64::MAX, u64::from);
        segments.saturating_mul(self.mss.into())
    }
}

impl<C: CongestionControl> Tcp<C> {
    /// every flow it sends starts with a copy of `congestion`, and keeps its path
    #[track_caller]
    pub fn new(config: Config, congestion: C) -> Tcp<C> {
        Tcp::with_paths(config, congestion, ())
    }
}

impl<C: CongestionControl, P: PathSelection> Tcp<C, P> {
    /// `paths` picks the path of each segment
    #[track_caller]
    pub fn with_paths(config: Config, congestion: C, paths: P) -> Tcp<C, P> {
        config.check();
        Tcp {
            config,
            tdn: Tdn(0),
            congestion,
            paths,
            senders: BTreeMap::new(),
            idle: BTreeMap::new(),
            receivers: BTreeMap::new(),
            arrived: BTreeMap::new(),
        }
    }

    /// in bytes, of a flow it sends
    pub fn cwnd(&self, flow: u32) -> Option<u64> {
        Some(self.senders.get(&flow)?.path.cwnd)
    }

    /// the path selection of this host
    pub fn paths(&self) -> &P {
        &self.paths
    }

    /// what it keeps of a flow it sends
    pub fn connection(&self, flow: u32) -> Option<&P::Connection> {
        Some(&self.senders.get(&flow)?.connection.kept)
    }

    /// the congestion control of a flow it sends
    pub fn congestion(&self, flow: u32) -> Option<&C> {
        Some(&self.senders.get(&flow)?.path.congestion)
    }

    /// DCTCP's alpha of a flow it sends, in parts of 2^20
    pub fn alpha(&self, flow: u32) -> Option<u64> {
        Some(self.senders.get(&flow)?.path.dctcp.value)
    }

    /// bytes of a flow it sends that are acknowledged
    pub fn snd_una(&self, flow: u32) -> Option<u64> {
        Some(self.senders.get(&flow)?.snd_una)
    }

    /// whether a flow it sends is in fast recovery
    pub fn in_recovery(&self, flow: u32) -> Option<bool> {
        Some(self.senders.get(&flow)?.recovers())
    }
}

impl Receiver {
    /// `entropy`: of its ACKs
    fn new(entropy: u32) -> Receiver {
        Receiver {
            rcv_nxt: 0,
            ooo: BTreeMap::new(),
            delayed: None,
            fin: None,
            ece: false,
            acks: AckEntropy::new(entropy),
        }
    }

    /// once the flow has
    fn arrived(&self) -> Option<Arrived> {
        (self.fin == Some(self.rcv_nxt)).then_some(Arrived {
            size: self.rcv_nxt,
            acks: self.acks,
        })
    }

    /// it has all bytes from `seq` to `end`
    #[inline]
    fn has(&self, seq: u64, end: u64) -> bool {
        let block = || self.ooo.range(..=seq).next_back();
        end <= self.rcv_nxt || block().is_some_and(|(_, until)| end <= *until)
    }

    /// takes the bytes from `seq` to `end` in. returns the block they are part of, if there
    /// is a gap before it
    #[inline]
    fn take(&mut self, seq: u64, end: u64) -> Option<(u64, u64)> {
        if seq <= self.rcv_nxt {
            self.rcv_nxt = self.rcv_nxt.max(end);
            while let Some(block) = self.ooo.first_entry()
                && *block.key() <= self.rcv_nxt
            {
                self.rcv_nxt = self.rcv_nxt.max(block.remove());
            }
            return None;
        }
        let mut block = (seq, end);
        if let Some((start, until)) = self.ooo.range_mut(..=seq).next_back()
            && *until >= seq
        {
            *until = end.max(*until);
            block = (*start, *until);
        } else {
            self.ooo.insert(seq, end);
        }
        // the blocks that it has reached
        while let Some((&next, &until)) = self.ooo.range(block.0 + 1..=block.1).next() {
            self.ooo.remove(&next);
            block.1 = block.1.max(until);
            self.ooo.insert(block.0, block.1);
        }
        Some(block)
    }
}

/// the SACK block for a segment at `seq` that had arrived before
fn dsack(ack: u64, seq: u64) -> (u32, u32) {
    let before = ack.saturating_sub(seq);
    (0, u32::try_from(before).unwrap_or(u32::MAX - 1) + 1)
}

/// `flow` if it still sends, as `HostEndpoint::new` takes it, and what the path selection keeps
/// of it
fn sending<C, P: PathSelection>(
    senders: &mut BTreeMap<u32, Box<Sender<C, P>>>,
    flow: Option<u32>,
) -> (Option<(u32, bool)>, Option<&mut P::Connection>) {
    let sender = flow.and_then(|flow| Some((flow, senders.get_mut(&flow)?)));
    sender.map_or((None, None), |(flow, sender)| {
        (Some((flow, true)), Some(&mut sender.connection.kept))
    })
}

/// to host `src`
fn send_ack<C: CongestionControl, P: PathSelection>(
    config: &Config,
    (src, flow, entropy): (Address, u32, u32),
    ack: Header<P::Message>,
    host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>,
) {
    let from = host.nic.address(0);
    let reply = Reply {
        from,
        to: src,
        flow,
        entropy,
    };
    let mut endpoint = HostEndpoint::new(host.nic, config, None);
    let packet = Packet {
        entropy: host.paths.reply(reply, &mut endpoint),
        class: config.ack_class,
        ..Packet::new(src, from, config.header_size, ack)
    };
    host.nic.reply(0, packet);
}

impl Receiver {
    /// a segment comes in, and the ACK for it leaves, or a timer is pending for that. returns
    /// whether the flow is complete by it
    fn on_data<C: CongestionControl, P: PathSelection, N: Nic<Tcp<C, P>>>(
        &mut self,
        config: &Config,
        packet: &Packet<Header<P::Message>>,
        tdn: Tdn,
        host: &mut Host<'_, N, P>,
    ) -> bool {
        let Header::Data {
            flow,
            seq,
            len,
            flags,
            ts,
            ..
        } = packet.header
        else {
            return false;
        };
        let (marked, end) = (packet.ecn == Ecn::Ce, seq + u64::from(len));
        let is_classic = matches!(config.ecn, EcnMode::Classic(_));
        self.ece = is_classic && (marked || self.ece && !flags.cwr());
        let ce = marked || self.ece;
        let before = self.rcv_nxt;
        let duplicate = self.has(seq, end);
        if duplicate {
            self.acks.duplicate(config);
        }
        let to = (packet.src, flow, self.acks.value);
        let send_ack = |host: &mut Host<'_, N, P>, (ack, sack), ts_echo, ece| {
            let ack = Header::Ack {
                flow,
                ack,
                sack,
                ts_echo,
                ece,
                tdn,
            };
            send_ack(config, to, ack, host);
        };
        if !config.ack_duplicates && end < before {
            return false;
        }
        let known = self.fin == Some(before);
        if flags.fin() {
            self.fin = Some(end);
        }
        let in_order = seq == before && self.ooo.is_empty();
        let block = self.take(seq, end);
        let rcv_nxt = self.rcv_nxt;
        let sack = match block {
            _ if duplicate => dsack(rcv_nxt, seq),
            Some((start, end)) => {
                let short = |bytes| u32::try_from(bytes).expect("a window below 4 GiB");
                (short(start - rcv_nxt), short(end - start))
            }
            None => (0, 0),
        };
        // DCTCP: the delayed ACK goes out with its own ECE if this segment's CE differs
        let first = match self.delayed.take() {
            Some(delayed) if delayed.ce != ce && !is_classic => {
                send_ack(host, (before, (0, 0)), delayed.ts, delayed.ce);
                None
            }
            delayed => delayed,
        };
        match (config.delayed_ack, in_order, first) {
            // the first of a pair waits for the second
            (Some(wait), true, None) => {
                self.delayed = Some(Delayed {
                    ts,
                    ce,
                    due: host.nic.now() + wait,
                });
                let src = packet.src;
                host.nic.timer(wait, Timer::DelayedAck { src, flow });
            }
            // the second acknowledges both. out of order, every segment is acknowledged at once
            (_, _, first) => {
                let ts = first.map_or(ts, |first| first.ts);
                send_ack(host, (rcv_nxt, sack), ts, ce);
            }
        }
        self.fin == Some(rcv_nxt) && !known
    }

    /// the timer of a delayed ACK, which goes to `src`. one for a segment acknowledged since
    /// is left to fire. returns whether the ACK has left
    fn on_delayed_ack<C: CongestionControl, P: PathSelection>(
        &mut self,
        config: &Config,
        (src, flow): (Address, u32),
        tdn: Tdn,
        host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>,
    ) -> bool {
        let now = host.nic.now();
        let Some(delayed) = self.delayed.take_if(|delayed| delayed.due <= now) else {
            return false;
        };
        let ack = Header::Ack {
            flow,
            ack: self.rcv_nxt,
            sack: (0, 0),
            ts_echo: delayed.ts,
            ece: delayed.ce,
            tdn,
        };
        send_ack(config, (src, flow, self.acks.value), ack, host);
        true
    }
}

impl<C: CongestionControl, P: PathSelection> Tcp<C, P> {
    fn on_data<N: Nic<Tcp<C, P>>>(&mut self, packet: Packet<Header<P::Message>>, nic: &mut N) {
        let Header::Data {
            flow,
            seq,
            flags,
            ts,
            tag,
            ..
        } = packet.header
        else {
            return;
        };
        let (config, key, tdn) = (&self.config, (packet.src, flow), self.tdn);
        let paths = &mut self.paths;
        let mut host = Host { nic, paths };
        if flags.syn() {
            let ack = Header::Ack {
                flow,
                ack: 0,
                sack: (0, 0),
                ts_echo: ts,
                ece: false,
                tdn,
            };
            return send_ack(config, (packet.src, flow, flow), ack, &mut host);
        }
        let receiver = match self.receivers.entry(key) {
            Entry::Occupied(known) => known.into_mut(),
            Entry::Vacant(new) => match self.arrived.get_mut(&key) {
                Some(Arrived { size, acks }) => {
                    acks.duplicate(config);
                    let ack = Header::Ack {
                        flow,
                        ack: *size,
                        sack: dsack(*size, seq),
                        ts_echo: ts,
                        ece: packet.ecn == Ecn::Ce,
                        tdn,
                    };
                    return send_ack(config, (packet.src, flow, acks.value), ack, &mut host);
                }
                None => new.insert(Receiver::new(flow)),
            },
        };
        let complete = receiver.on_data(config, &packet, tdn, &mut host);
        if receiver.delayed.is_none()
            && let Some(arrived) = receiver.arrived()
        {
            self.receivers.remove(&key);
            self.arrived.insert(key, arrived);
        }
        if complete && let Some(src) = nic.directory().host(packet.src) {
            nic.received(ReceivedFlow::new(src, flow, tag));
        }
    }
}

impl<C: CongestionControl, P: PathSelection> Tcp<C, P> {
    /// `header` of a path selection came in `packet` at `port`
    #[inline(never)]
    fn between_paths<N: Nic<Tcp<C, P>>>(
        &mut self,
        port: u32,
        packet: &Packet<Header<P::Message>>,
        header: paths::Header<P::Message>,
        nic: &mut N,
    ) {
        let Some(host) = nic.directory().host(packet.src) else {
            return;
        };
        let config = &self.config;
        match header {
            paths::Header::Probe(probe) if probe.marked.is_none() => {
                let marked = Some(packet.ecn == Ecn::Ce);
                let answer = paths::Header::Probe(paths::Probe { marked, ..probe });
                let answer = Header::Paths(answer);
                let packet = Packet {
                    entropy: packet.entropy,
                    class: config.ack_class,
                    ..Packet::new(packet.src, nic.address(port), config.header_size, answer)
                };
                nic.reply(port, packet);
            }
            paths::Header::Probe(probe) => {
                let probed = Probed {
                    host,
                    port: probe.port.into(),
                    path: probe.path,
                    sent: probe.sent,
                    marked: probe.marked == Some(true),
                };
                let (flow, sender) = sending(&mut self.senders, probe.connection);
                let mut endpoint = HostEndpoint::new(nic, config, flow);
                self.paths.probed(sender, probed, &mut endpoint);
            }
            paths::Header::Message(message) => {
                let mut endpoint = HostEndpoint::new(nic, config, None);
                self.paths.message(host, message, &mut endpoint);
            }
        }
    }
}

impl<C: CongestionControl, P: PathSelection> Transport for Tcp<C, P> {
    type Header = Header<P::Message>;
    type Timer = Timer<P::Timer>;
    type Record = Record;

    const USES_FLOW_CLASS: bool = true;
    const HANDLES_INIT: bool = P::HANDLES_INIT;

    fn init<N: Nic<Tcp<C, P>>>(&mut self, nic: &mut N) {
        self.paths
            .init(&mut HostEndpoint::new(nic, &self.config, None));
    }

    fn start<N: Nic<Tcp<C, P>>>(&mut self, flow: Flow, nic: &mut N) {
        let (config, now) = (&self.config, nic.now());
        if let Some(class) = flow.class {
            check_thresholds("demotion_thresholds", config.demotion_thresholds, class);
        }
        let dst = resolve(nic, 0, flow.dst);
        let congestion = self.congestion.clone();
        let paths = &mut self.paths;
        let mut host = Host { nic, paths };
        let mut sender = match self.idle.remove(&flow.dst) {
            Some(idle) => {
                let (kept, connection) = *idle;
                let mut sender = Sender::new(config, congestion, (flow, dst), connection, now);
                sender.go_on(config, kept);
                sender
            }
            None => {
                let connection = Connection::new(&flow, dst, config, &mut host);
                Sender::new(config, congestion, (flow, dst), connection, now)
            }
        };
        sender.use_tdn(self.tdn);
        sender.begin(config, &mut host);
        self.senders.insert(flow.id, Box::new(sender));
    }

    #[inline(always)]
    fn receive<N: Nic<Tcp<C, P>>>(
        &mut self,
        port: u32,
        packet: Packet<Header<P::Message>>,
        nic: &mut N,
    ) {
        match packet.header {
            Header::Data { .. } => self.on_data(packet, nic),
            ack @ Header::Ack { flow, .. } => {
                let Some(sender) = self.senders.get_mut(&flow) else {
                    return;
                };
                sender.use_tdn(self.tdn);
                let paths = &mut self.paths;
                if sender.on_ack(&self.config, ack, &mut Host { nic, paths }) {
                    let done = Record::Completion {
                        flow,
                        dst: sender.flow.dst,
                        size: sender.flow.size,
                        fct: nic.now() - sender.start,
                        retransmits: sender.retransmits,
                        timeouts: sender.timeouts,
                    };
                    nic.record(|| done);
                    nic.sent(sender.flow);
                    let Some(sender) = self.senders.remove(&flow) else {
                        return;
                    };
                    let (kept, connection) = sender.keep(nic.now());
                    if self.config.persistent_connections.is_some() {
                        self.idle.insert(kept.dst, Box::new((kept, connection)));
                    } else {
                        let mut endpoint =
                            HostEndpoint::new(nic, &self.config, Some((flow, false)));
                        self.paths.close(connection.kept, &mut endpoint);
                    }
                }
            }
            Header::Paths(header) => self.between_paths(port, &packet, header, nic),
        }
    }

    fn timer<N: Nic<Tcp<C, P>>>(&mut self, timer: Timer<P::Timer>, nic: &mut N) {
        let (config, paths) = (&self.config, &mut self.paths);
        match timer {
            Timer::Rto { flow } => {
                if let Some(sender) = self.senders.get_mut(&flow) {
                    sender.use_tdn(self.tdn);
                    sender.on_timer(config, &mut Host { nic, paths });
                }
            }
            Timer::Pace { flow } => {
                if let Some(sender) = self.senders.get_mut(&flow) {
                    sender.use_tdn(self.tdn);
                    sender.on_pace_timer(config, &mut Host { nic, paths });
                }
            }
            Timer::Flow { flow, timer } => {
                let (flow, sender) = sending(&mut self.senders, Some(flow));
                paths.timer(sender, timer, &mut HostEndpoint::new(nic, config, flow));
            }
            Timer::Paths(timer) => {
                let mut endpoint = HostEndpoint::new(nic, config, None);
                paths.timer(None, timer, &mut endpoint);
            }
            Timer::DelayedAck { src, flow } => {
                let Entry::Occupied(mut entry) = self.receivers.entry((src, flow)) else {
                    return;
                };
                let receiver = entry.get_mut();
                let mut host = Host { nic, paths };
                if receiver.on_delayed_ack(config, (src, flow), self.tdn, &mut host)
                    && let Some(arrived) = receiver.arrived()
                {
                    entry.remove();
                    self.arrived.insert((src, flow), arrived);
                }
            }
        }
    }
}

impl<C: CongestionControl, P: PathSelection> MessageHandler<Tdn> for Tcp<C, P> {
    /// a sender goes over to it when its next ACK or timer comes, as that of the paper does
    fn message<N: Nic<Tcp<C, P>>>(&mut self, _: Source, tdn: Tdn, _: &mut N) -> Option<Tdn> {
        if tdn.0 < self.config.tdns {
            self.tdn = tdn;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::Sequential;
    use crate::model::{Link, Network, Queue, Speed};

    /// 50 flows one after another, and with delayed ACKs, whose last ACK comes once the
    /// flow has arrived: no flow is left among those in progress, at either end
    #[test]
    fn flows_that_have_ended_are_not_in_progress() {
        for delayed_ack in [None, Some(Duration::from_us(100))] {
            let link = Link {
                preamble: 8,
                ifg: 12,
                ..Link::new(Speed::gbps(100), Duration::from_ns(10))
            };
            let queue = [Queue::new(1 << 20)];
            let config = Config {
                delayed_ack,
                ..Config::new(Duration::from_ms(1))
            };
            let mut network = Network::new(1);
            let switch = network.switch(Duration::ZERO);
            let hosts = [0, 1].map(|_| {
                let tcp = Tcp::new(config, Algorithm::RENO);
                network
                    .host(switch, link, (&queue, &queue), tcp, ())
                    .unwrap()
            });
            for id in 0..50 {
                let flow = Flow::new(hosts[1], id, 1_000 * u64::from(id + 1));
                let at = Time::ZERO + Duration::from_us(500) * u64::from(id);
                network.start(at, hosts[0], flow).unwrap();
            }
            let (inputs, nodes) = network.build().unwrap();
            let mut run = Sequential::new(inputs);
            run.run(Time::MAX, &mut ()).unwrap();
            let [sender, receiver] = [0, 1].map(|host| run.node(nodes.hosts[host]).host().unwrap());
            assert_eq!(sender.unfinished_flows(), 0);
            assert!(sender.transport().senders.is_empty());
            assert!(receiver.transport().receivers.is_empty());
            assert_eq!(receiver.transport().arrived.len(), 50);
        }
    }
}
