//! the sending end of a flow

use super::board::Board;
use super::congestion::{
    Ack, CaState, CongestionControl, Delivery, LostSegment, RateSample, Window,
};
use super::route::{Connection, Host};
use super::{
    Cause, Config, EcnMode, Flags, Handshake, Header, IdleRestart, Rank, Record, Recovery,
    Reduction, RtoRule, Tcp, Tdn, Timer,
};
use crate::kernel::{Duration, Time};
use crate::model::directory::HostId;
use crate::model::host::{Flow, Nic};
use crate::model::packet::{Address, Ecn, Packet};
use crate::model::paths::{Fate, Kind, Outgoing, PathSelection};
use crate::model::rate::Rate;
use std::ops::RangeInclusive;

/// names as RFC 793, RFC 5681, RFC 6298, RFC 6582 and RFC 8985 have them
#[derive(Clone)]
pub(super) struct Sender<C, P: PathSelection> {
    pub flow: Flow,
    dst: Address,
    pub start: Time,
    /// no SYN ACK has come: when the next SYN goes, and how many may
    handshake: Option<Handshake>,
    pub snd_una: u64,
    /// next to leave. NewReno sets it back to `snd_una` after an RTO. unused with RACK
    snd_nxt: u64,
    /// first byte never sent
    snd_max: u64,
    /// of the TDN in use
    pub path: Path<C>,
    others: Vec<Path<C>>,
    dupacks: u32,
    /// `SafeACK` of RFC 9937: the last ACK acknowledged new data and showed no loss
    safe_ack: bool,
    rto: Duration,
    /// when the RTO expires, if anything is unacknowledged
    rto_at: Option<Time>,
    /// how often it did since the last ACK
    silent: u32,
    /// a timer is pending for this time
    timer: Option<Time>,
    /// with SACK
    rack: Option<Box<Rack>>,
    pub connection: Connection<P>,
    pacing_rate: Option<Rate>,
    /// when the next segment may leave by the pace, and whether a timer is pending for it
    paced_until: Time,
    waits: bool,
    /// the next new segment has CWR
    cwr: bool,
    pub retransmits: u32,
    pub timeouts: u32,
}

/// what a sender knows of the path that its segments take in one TDN
#[derive(Clone)]
pub(super) struct Path<C> {
    tdn: Tdn,
    pub congestion: C,
    pub cwnd: u64,
    ssthresh: u64,
    /// the most in flight of late, and what `snd_una` has to reach for that to be long ago
    peak: (u64, u64),
    state: State,
    /// everything sent when the last loss was found. until `snd_una` reaches it there is no
    /// second reduction
    recover: u64,
    undo: Option<Box<Undo<C>>>,
    /// picoseconds, once there is a sample
    srtt_rttvar: Option<(u64, u64)>,
    pub dctcp: Alpha,
    /// no reduction for ECN before `snd_una` passes this
    cwr_end: u64,
    /// the last ACK had ECE
    echoes: bool,
}

/// a reduction for loss, which may turn out to be for nothing
#[derive(Clone)]
struct Undo<C> {
    /// before it
    window: Window,
    congestion: C,
    /// `snd_una` then. what arrives twice from before it is of an earlier one
    una: u64,
    /// when the first segment left again, of all whose ACK may still come: one from an
    /// earlier recovery too
    since: Option<Time>,
    /// segments that left again, without those that arrived twice
    again: u32,
    /// the first ACK of new data after `since` has come, and is for one of them
    lost: bool,
}

/// of a connection between two flows
#[derive(Clone)]
pub(super) struct Kept<C> {
    pub dst: HostId,
    since: Time,
    path: Path<C>,
    others: Vec<Path<C>>,
    rto: Duration,
}

/// RFC 8985
#[derive(Clone)]
struct Rack {
    board: Board,
    /// when a tail loss probe is due
    probe_at: Option<Time>,
    /// the probe not yet acknowledged: `snd_max` once it had left, and when it left if it
    /// repeated a segment
    probe: Option<(u64, Option<Time>)>,
}

/// DCTCP's estimate of the fraction of bytes marked
#[derive(Clone, Default)]
pub(super) struct Alpha {
    /// in parts of `ONE`
    pub value: u64,
    /// bytes acknowledged, and those of them with ECE, since alpha last changed
    seen: (u64, u64),
    /// NewReno: bytes counted when a duplicate ACK said that they arrived, not acknowledged yet
    ahead: u64,
    /// alpha changes when `snd_una` passes this
    window_end: u64,
}

/// one at a time. after Linux's congestion states
#[derive(Clone)]
enum State {
    Open,
    /// ECN reduced cwnd, and what was sent before is not all acknowledged: no growth
    Cwr,
    /// the same, with cwnd still on its way down
    Prr(Prr),
    /// fast recovery of NewReno. `partial`: a partial ACK has come
    NewReno {
        partial: bool,
    },
    /// fast recovery with RACK. the window is for an algorithm that sets none itself
    Fast(Prr),
    /// RACK, after an RTO
    Loss,
}

/// RFC 9937
#[derive(Clone)]
struct Prr {
    /// where cwnd ends
    ssthresh: u64,
    /// cwnd when it started
    prior_cwnd: u64,
    /// bytes acknowledged, and bytes sent, since it started
    prr_delivered: u64,
    prr_out: u64,
}

/// what an ACK says of every path
#[derive(Clone, Copy)]
struct Heard {
    ts_echo: Time,
    ece: bool,
    /// a segment has arrived twice, and starts here or after it
    dsack: Option<u64>,
    /// in use at the receiver when it left
    tdn: Tdn,
    /// `snd_una` has moved
    advanced: bool,
    /// a tail loss probe has repaired a loss
    repaired: bool,
    prior_in_flight: u64,
    sample: Option<RateSample>,
}

pub(super) const ONE: u64 = 1 << 20;

impl<C: CongestionControl, P: PathSelection> Sender<C, P> {
    pub fn new(
        config: &Config,
        congestion: C,
        (flow, dst): (Flow, Address),
        connection: Connection<P>,
        start: Time,
    ) -> Sender<C, P> {
        let mss = u64::from(config.mss);
        let path = |tdn| Path::new(config, Tdn(tdn), congestion.clone());
        let mut sender = Sender {
            flow,
            dst,
            start,
            handshake: config.handshake,
            snd_una: 0,
            snd_nxt: 0,
            snd_max: 0,
            path: path(0),
            others: (1..config.tdns).map(path).collect(),
            dupacks: 0,
            safe_ack: false,
            rto: (config.handshake_rtt.map_or(Duration::ZERO, |rtt| rtt * 3))
                .max(config.min_rto)
                .min(config.max_rto),
            rto_at: None,
            silent: 0,
            timer: None,
            rack: (config.recovery != Recovery::NewReno).then(|| {
                Box::new(Rack {
                    board: Board::new(mss, flow.size, start, config.tdns),
                    probe_at: None,
                    probe: None,
                })
            }),
            connection,
            pacing_rate: None,
            paced_until: start,
            waits: false,
            cwr: false,
            retransmits: 0,
            timeouts: 0,
        };
        let window = sender.window();
        sender.pacing_rate = sender.path.congestion.start(start, flow.id, &window);
        assert!(
            sender.pacing_rate.is_none() || config.recovery == Recovery::Rack && config.tdns == 1,
            "a congestion control that sets the pacing rate needs Recovery::Rack and one TDN"
        );
        sender
    }

    /// from now on segments leave in `tdn`, and what is asked is about its path
    pub fn use_tdn(&mut self, tdn: Tdn) {
        if tdn == self.path.tdn {
            return;
        }
        if let Some(other) = self.others.iter_mut().find(|path| path.tdn == tdn) {
            std::mem::swap(&mut self.path, other);
        }
        if let Some(rack) = &mut self.rack {
            rack.board.use_tdn(tdn);
        }
    }

    /// `act` with each TDN in use, one after another
    fn in_each_tdn(&mut self, mut act: impl FnMut(&mut Sender<C, P>)) {
        let used = self.path.tdn;
        for tdn in 0..=self.others.len() as u8 {
            self.use_tdn(Tdn(tdn));
            act(self);
        }
        self.use_tdn(used);
    }

    /// the largest of what `of` makes of SRTT and RTTVAR. it is not known by which path an
    /// ACK will come
    fn slowest(&self, of: impl Fn(u64, u64) -> u64) -> Duration {
        let paths = std::iter::once(&self.path).chain(&self.others);
        let rtts = paths.filter_map(|path| path.srtt_rttvar);
        let slowest = rtts.map(|(srtt, rttvar)| of(srtt, rttvar)).max();
        Duration::from_ps(slowest.unwrap_or(0))
    }

    /// what the next flow to the same host begins with
    pub fn keep(mut self, now: Time) -> (Kept<C>, Connection<P>) {
        self.use_tdn(Tdn(0));
        let kept = Kept {
            dst: self.flow.dst,
            since: now,
            path: self.path,
            others: self.others,
            rto: self.rto,
        };
        (kept, self.connection)
    }

    pub fn go_on(&mut self, config: &Config, mut kept: Kept<C>) {
        self.handshake = None;
        if self.pacing_rate.is_some() {
            return;
        }
        let first = u64::from(config.initial_window) * u64::from(config.mss);
        let cwnd = match config.persistent_connections {
            _ if self.start - kept.since <= kept.rto => 0..=u64::MAX,
            Some(IdleRestart::Ns2) => first..=first,
            _ => 0..=first,
        };
        kept.path.renew(&cwnd);
        kept.others.iter_mut().for_each(|path| path.renew(&cwnd));
        (self.path, self.others, self.rto) = (kept.path, kept.others, kept.rto);
    }

    /// in fast recovery
    pub fn recovers(&self) -> bool {
        matches!(self.path.state, State::NewReno { .. } | State::Fast(_))
    }

    /// a loss is not repaired yet
    fn repairs(&self) -> bool {
        self.recovers() || matches!(self.path.state, State::Loss)
    }

    fn window(&self) -> Window {
        Window {
            cwnd: self.path.cwnd,
            ssthresh: self.path.ssthresh,
        }
    }

    /// bytes in flight: with NewReno all that is unacknowledged
    fn flight(&self) -> u64 {
        match &self.rack {
            Some(rack) => rack.board.in_flight(),
            None => self.snd_max - self.snd_una,
        }
    }

    pub fn srtt(&self) -> Duration {
        Duration::from_ps(self.path.srtt_rttvar.map_or(0, |(srtt, _)| srtt))
    }

    /// the segment at `seq`, which leaves with this entropy value
    fn packet(
        &self,
        config: &Config,
        seq: u64,
        entropy: u32,
        nic: &impl Nic<Tcp<C, P>>,
    ) -> Packet<Header<P::Message>> {
        let len = u64::from(config.mss).min(self.flow.size - seq) as u32;
        let is_new = seq >= self.snd_max;
        let data = Header::Data {
            flow: self.flow.id,
            seq,
            len: len as u16,
            flags: Flags::new(seq + u64::from(len) == self.flow.size, self.cwr && is_new),
            ts: nic.now(),
            tag: self.flow.tag,
        };
        Packet {
            entropy,
            rank: match config.rank {
                Rank::None => 0,
                Rank::Srpt => {
                    let delivered = self.rack.as_ref().map_or(0, |rack| rack.board.delivered());
                    u32::try_from(self.flow.size - delivered).unwrap_or(u32::MAX)
                }
                Rank::Las => u32::try_from(seq).unwrap_or(u32::MAX),
            },
            class: self.flow.class.unwrap_or(config.class)
                + config
                    .demotion_thresholds
                    .partition_point(|after| *after < seq) as u8,
            ecn: match config.ecn {
                EcnMode::Off => Ecn::NotEct,
                EcnMode::Classic(_) if !is_new => Ecn::NotEct,
                _ => Ecn::Ect,
            },
            ..Packet::new(self.dst, nic.address(0), len + config.header_size, data)
        }
    }

    /// the first packet, or packets, of a flow
    pub fn begin(&mut self, config: &Config, host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>) {
        match self.handshake {
            Some(handshake) => self.ask(config, handshake, host),
            None => self.fill(config, false, host),
        }
    }

    /// the entropy value of a packet that leaves now
    fn entropy(
        &mut self,
        bytes: u32,
        kind: Kind,
        config: &Config,
        host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>,
    ) -> u32 {
        let packet = Outgoing {
            flow: self.flow.id,
            bytes,
            kind,
            alone: self.flight() == 0,
        };
        self.connection.next(packet, config, host)
    }

    /// the segment at `seq` goes on its way
    #[inline(always)]
    fn leave(&mut self, seq: u64, config: &Config, host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>) {
        let bytes = u64::from(config.mss).min(self.flow.size - seq) as u32 + config.header_size;
        let kind = match seq < self.snd_max {
            true => Kind::Retransmission,
            false => Kind::Data,
        };
        let entropy = self.entropy(bytes, kind, config, host);
        let packet = self.packet(config, seq, entropy, host.nic);
        host.nic.send(0, packet);
    }

    /// sends a SYN, if one is left
    fn ask(
        &mut self,
        config: &Config,
        left: Handshake,
        host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>,
    ) {
        let Handshake { timeout, max_syns } = left;
        self.rto_at = None;
        if max_syns == 0 {
            return;
        }
        let entropy = self.entropy(config.header_size, Kind::Control, config, host);
        let syn = Header::Data {
            flow: self.flow.id,
            seq: 0,
            len: 0,
            flags: Flags::SYN,
            ts: host.nic.now(),
            tag: self.flow.tag,
        };
        let packet = Packet {
            entropy,
            class: self.flow.class.unwrap_or(config.class),
            ..Packet::new(self.dst, host.nic.address(0), config.header_size, syn)
        };
        host.nic.send(0, packet);
        self.handshake = Some(Handshake {
            timeout: timeout * 2,
            max_syns: max_syns - 1,
        });
        self.rto_at = Some(host.nic.now() + timeout);
        host.nic.timer(timeout, Timer::Rto { flow: self.flow.id });
    }

    /// sends what cwnd and the pace allow. `acked`: an ACK has come
    pub fn fill(
        &mut self,
        config: &Config,
        acked: bool,
        host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>,
    ) {
        let most = config.max_burst.unwrap_or(u32::MAX);
        let mut burst = if self.probes(config) { 0 } else { most };
        while burst > 0
            && let Some(seq) = self.next()
        {
            let len = u64::from(config.mss).min(self.flow.size - seq);
            if len > self.room(seq, config) || !self.on_pace(host) {
                break;
            }
            self.send(seq, config, host);
            burst -= 1;
        }
        if config.recovery == Recovery::Sack {
            self.send_again(config, burst, host);
        }
        let flight = self.flight();
        if flight > self.path.peak.0 || self.snd_una >= self.path.peak.1 {
            self.path.peak = (flight, self.snd_max);
        }
        if acked || burst < most {
            self.schedule_probe(config, host.nic.now());
        }
        self.arm(config, host);
    }

    /// in the probe mode of pFabric
    fn probes(&self, config: &Config) -> bool {
        (config.probe_mode_after).is_some_and(|rtos| self.silent >= rtos)
    }

    /// bytes that cwnd lets out now, from `seq` on
    fn room(&self, seq: u64, config: &Config) -> u64 {
        let window = self.path.cwnd.min(config.room());
        match &self.rack {
            Some(rack) if config.recovery != Recovery::Timeout => {
                window.saturating_sub(rack.board.in_flight())
            }
            _ => (self.snd_una + window).saturating_sub(seq),
        }
    }

    /// cwnd has room for a segment more than there is to send
    pub fn is_short_of_data(&mut self, config: &Config) -> bool {
        self.next().is_none() && self.room(self.snd_max, config) >= config.mss.into()
    }

    /// the flow is `bytes` longer. it was a whole number of segments
    pub fn extend(&mut self, bytes: u64) {
        self.flow.size += bytes;
        if let Some(rack) = &mut self.rack {
            rack.board.extend(bytes);
        }
    }

    /// as a sender beside it counts it (RFC 6356, 3): cwnd, or ssthresh in fast recovery
    pub fn settled_window(&self) -> u64 {
        match self.recovers() {
            true => self.path.ssthresh,
            false => self.path.cwnd,
        }
    }

    /// first byte of the segment to send next, if there is one
    fn next(&mut self) -> Option<u64> {
        match &mut self.rack {
            Some(rack) => rack.board.next(),
            None => (self.snd_nxt < self.flow.size).then_some(self.snd_nxt),
        }
    }

    /// whether a segment may leave by the pace. if not, a timer is pending for when it may
    fn on_pace(&mut self, host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>) -> bool {
        let wait = self.paced_until > host.nic.now();
        if wait && !self.waits {
            self.waits = true;
            let flow = self.flow.id;
            host.nic
                .timer(self.paced_until - host.nic.now(), Timer::Pace { flow });
        }
        !wait
    }

    fn send(&mut self, seq: u64, config: &Config, host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>) {
        let end = (seq + u64::from(config.mss)).min(self.flow.size);
        self.retransmits += u32::from(seq < self.snd_max);
        if let Some(rack) = &mut self.rack
            && let Some(tdn) = rack.board.leaves(seq, host.nic.now())
        {
            // what it was lost in, whichever it leaves in now
            let mut paths = std::iter::once(&mut self.path).chain(&mut self.others);
            let path = paths.find(|path| path.tdn == tdn);
            if let Some(undo) = path.and_then(|path| path.undo.as_mut()) {
                undo.since.get_or_insert(host.nic.now());
                undo.again += 1;
            }
        }
        if config.rto_rule == RtoRule::Linux && seq == self.snd_una {
            self.rto_at = Some(host.nic.now() + self.rto);
        }
        self.leave(seq, config, host);
        self.cwr &= seq < self.snd_max;
        if let State::Prr(prr) | State::Fast(prr) = &mut self.path.state {
            prr.prr_out += end - seq;
        }
        if let Some(pace) = self.pacing_rate {
            self.paced_until = self.paced_until.max(host.nic.now()) + pace.time(end - seq);
        }
        (self.snd_nxt, self.snd_max) = (end, self.snd_max.max(end));
    }

    /// RFC 6675, `NextSeg`, rule 3 as ns-3 has it: a fast recovery with nothing lost and
    /// nothing new to send sends again what may still arrive, each segment once
    fn send_again(
        &mut self,
        config: &Config,
        burst: u32,
        host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>,
    ) {
        for _ in 0..burst {
            let recovers = matches!(self.path.state, State::Fast(_)) && self.next().is_none();
            let board = self.rack.as_mut().filter(|_| recovers);
            let Some(seq) = board.and_then(|rack| rack.board.left_once()) else {
                return;
            };
            let len = u64::from(config.mss).min(self.flow.size - seq);
            if len > self.room(seq, config) {
                return;
            }
            self.send(seq, config, host);
            // both count as in flight, and the board has one
            self.path.cwnd -= len;
        }
    }

    /// NewReno: the first segment is lost. simplified: when it left is not known, so its path is
    /// that of now
    fn retransmit(&mut self, config: &Config, host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>) {
        let (now, of) = (host.nic.now(), (config, self.flow.id));
        let fate = (Fate::Lost, config.mss.into());
        (self.connection).feedback(fate, (now, None), of, host);
        self.retransmits += 1;
        self.leave(self.snd_una, config, host);
    }

    /// keeps a timer pending for the first of what is due while anything is unacknowledged
    fn arm(&mut self, config: &Config, host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>) {
        if self.snd_una == self.snd_max {
            self.rto_at = None;
        } else if self.rto_at.is_none() {
            self.rto_at = Some(host.nic.now() + self.rto);
        }
        let Some(mut deadline) = self.rto_at else {
            return;
        };
        if let Some(rack) = &self.rack {
            let late = rack.board.due().map(|due| due + config.timer_margin);
            let due = [late, rack.probe_at].into_iter().flatten();
            deadline = due.fold(deadline, Time::min);
        }
        if self.timer.is_none_or(|timer| timer > deadline) {
            self.timer = Some(deadline);
            let flow = self.flow.id;
            host.nic
                .timer(deadline - host.nic.now(), Timer::Rto { flow });
        }
    }

    /// RFC 8985, 7.2: after two RTTs without an ACK a probe will find a loss at the tail
    /// that the RTO would have to. it goes in place of the RTO if that expires first
    fn schedule_probe(&mut self, config: &Config, now: Time) {
        let srtt = self.slowest(|srtt, _| srtt);
        let quiet = matches!(self.path.state, State::Open | State::Cwr | State::Prr(_));
        let Some(rack) = &mut self.rack else {
            return;
        };
        let in_flight = rack.board.in_flight_in_all();
        rack.probe_at = None;
        if quiet
            && config.recovery == Recovery::Rack
            && in_flight > 0
            && srtt > Duration::ZERO
            && rack.probe.is_none()
            && !rack.board.has_gap()
        {
            let alone = in_flight <= u64::from(config.mss);
            let margin = match (config.rto_rule, config.delayed_ack) {
                (RtoRule::Linux, _) if alone => config.min_rto,
                (RtoRule::Rfc6298, Some(delay)) if alone => delay.max(config.timer_margin),
                _ => config.timer_margin,
            };
            let rto_at = self.rto_at.unwrap_or(now + self.rto);
            rack.probe_at = Some(rto_at.min(now + srtt * 2 + margin));
        }
    }

    /// RFC 8985, 7.3: new data if there is any, else the last segment again
    fn probe(&mut self, config: &Config, host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>) {
        let Some(rack) = &self.rack else {
            return;
        };
        let new = self.snd_max < self.flow.size;
        let seq = if new { self.snd_max } else { rack.board.last() };
        if !new {
            // that it arrives twice says nothing of the last reduction
            self.path.undo = None;
        }
        self.send(seq, config, host);
        self.rto_at = Some(host.nic.now() + self.rto);
        if let Some(rack) = &mut self.rack {
            rack.probe_at = None;
            rack.probe = Some((self.snd_max, (!new).then_some(host.nic.now())));
        }
    }

    /// RFC 6298, in picoseconds
    fn rtt_sample(&mut self, rtt: u64, config: &Config) {
        let (srtt, rttvar) = match self.path.srtt_rttvar {
            None => (rtt, rtt / 2),
            Some((srtt, rttvar)) => ((srtt * 7 + rtt) / 8, (rttvar * 3 + srtt.abs_diff(rtt)) / 4),
        };
        self.path.srtt_rttvar = Some((srtt, rttvar));
        let min_over_srtt = match config.rto_rule {
            RtoRule::Rfc6298 => 0,
            RtoRule::Linux => config.min_rto.as_ps(),
        };
        let rto = self.slowest(|srtt, rttvar| srtt + (rttvar * 4).max(min_over_srtt));
        self.rto = rto.max(config.min_rto).min(config.max_rto);
    }

    /// DCTCP: counts ECE over a window of data, then updates alpha
    fn count_marks(
        &mut self,
        config: &Config,
        shift_g: u32,
        (acked, ece): (u64, bool),
        host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>,
    ) {
        let alpha = &mut self.path.dctcp;
        alpha.seen.0 += acked;
        alpha.seen.1 += if ece { acked } else { 0 };
        if self.snd_una > alpha.window_end && alpha.seen.0 > 0 {
            let fraction = alpha.seen.1 * ONE / alpha.seen.0;
            alpha.value = alpha.value - (alpha.value >> shift_g) + (fraction >> shift_g);
            let (acked, marked) = std::mem::take(&mut alpha.seen);
            alpha.window_end = self.snd_max;
            let of = (config, self.flow.id);
            self.connection.round((marked, acked), of, host);
        }
    }

    /// reduces cwnd on ECE, once per window of data. `acked`: bytes this ACK is the first to
    /// tell of
    fn ecn_echo(
        &mut self,
        config: &Config,
        acked: u64,
        ece: bool,
        host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>,
    ) {
        if let EcnMode::Dctcp(dctcp) = config.ecn {
            self.count_marks(config, dctcp.shift_g, (acked, ece), host);
        }
        self.path.echoes = ece;
        let Some(reduction) = config.ecn.reduction() else {
            return;
        };
        if !ece || self.snd_una <= self.path.cwr_end || self.repairs() {
            return;
        }
        let mss = u64::from(config.mss);
        let mut ssthresh = self.reduced(Cause::Ecn, acked, mss);
        if let EcnMode::Dctcp(dctcp) = config.ecn {
            let marked = u128::from(self.path.cwnd) * u128::from(self.path.dctcp.value);
            let mut less = (marked / u128::from(ONE)) as u64 / 2;
            if dctcp.whole_segments {
                less -= less % mss;
            }
            ssthresh = (self.path.cwnd - less).max(u64::from(dctcp.min_cwnd) * mss);
        }
        self.path.cwr_end = self.snd_max;
        self.cwr = matches!(config.ecn, EcnMode::Classic(_));
        self.path.ssthresh = ssthresh;
        if reduction == Reduction::Prr {
            self.path.state = State::Prr(Prr::new(ssthresh, self.path.cwnd));
            self.prr(acked, mss);
        } else {
            self.path.cwnd = ssthresh;
            if reduction == Reduction::Cwr {
                self.path.state = State::Cwr;
            }
        }
        self.record(Cause::Ecn, ssthresh, host);
    }

    /// RFC 9937 on an ACK of `acked` bytes during a reduction. in whole segments, rounded up, as
    /// Linux's tcp_cwnd_reduction
    fn prr(&mut self, acked: u64, mss: u64) {
        let flight = self.flight();
        let (State::Prr(prr) | State::Fast(prr)) = &mut self.path.state else {
            return;
        };
        prr.prr_delivered += acked;
        let may = if flight > prr.ssthresh {
            let share = (prr.prr_delivered * prr.ssthresh).div_ceil(prr.prior_cwnd * mss) * mss;
            share.saturating_sub(prr.prr_out)
        } else {
            let behind = prr.prr_delivered.saturating_sub(prr.prr_out).max(acked);
            let more = if self.safe_ack { mss } else { 0 };
            (behind + more).min(prr.ssthresh - flight)
        };
        // the first ACK always lets a segment out
        let may = if prr.prr_out == 0 { may.max(mss) } else { may };
        self.path.cwnd = flight + may;
    }

    /// ssthresh from the congestion control, for congestion found by `cause` in an ACK of `acked`
    /// bytes
    fn reduced(&mut self, cause: Cause, acked: u64, mss: u64) -> u64 {
        // without what NewReno adds for duplicate ACKs
        let cwnd = match self.path.state {
            State::NewReno { .. } => self.path.ssthresh,
            _ => self.path.cwnd,
        };
        // before this ACK. more can be unacknowledged: what has arrived after a gap
        let flight = (self.snd_max - self.snd_una + acked).min(cwnd);
        let window = Window {
            cwnd,
            ..self.window()
        };
        self.path.congestion.reduce(cause, &window, flight, mss)
    }

    /// the same for a loss, which is no second reason in a window of data that has had a mark
    /// (RFC 3168, 6.1.2)
    fn reduced_once(&mut self, config: &Config, cause: Cause) -> u64 {
        let is_classic = matches!(config.ecn, EcnMode::Classic(_));
        match is_classic && self.snd_una <= self.path.cwr_end {
            true => self.path.ssthresh,
            false => self.reduced(cause, 0, config.mss.into()),
        }
    }

    fn record(&self, cause: Cause, cwnd: u64, host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>) {
        let flow = self.flow.id;
        host.nic
            .record(|| Record::CwndReduced { flow, cause, cwnd });
    }

    /// cwnd on an ACK with no loss to repair
    fn grow(
        &mut self,
        config: &Config,
        acked: u64,
        (ts_echo, ece): (Time, bool),
        nic: &impl Nic<Tcp<C, P>>,
    ) {
        let now = nic.now();
        let mss = u64::from(config.mss);
        // everything sent before the reduction for ECN is acknowledged
        let cwr_done = self.snd_una > self.path.cwr_end;
        if let (State::Prr(prr), true) = (&self.path.state, cwr_done) {
            self.path.cwnd = prr.ssthresh;
        }
        if cwr_done && !matches!(self.path.state, State::Loss) {
            self.path.state = State::Open;
        }
        self.prr(acked, mss);
        // Linux and ns-3 start the next reduction before they would grow cwnd. in the ns-2 of
        // DCTCP's authors every ACK grows it but the first with ECE after one without
        let reduces = match config.ecn.reduction() {
            None => false,
            Some(Reduction::Immediate) => ece && !self.path.echoes,
            Some(_) => ece && cwr_done,
        };
        // a window that is not half used says nothing about the path (RFC 7661)
        let used = self.path.peak.0 * 2 >= self.path.cwnd;
        if used && matches!(self.path.state, State::Open | State::Loss) && !reduces {
            let mut window = self.window();
            let ack = Ack {
                now,
                mss,
                acked,
                srtt: self.srtt(),
                rtt: now - ts_echo,
                ece,
                signal: nic.signal(),
            };
            self.path.congestion.on_ack(&mut window, &ack);
            (self.path.cwnd, self.path.ssthresh) = (window.cwnd, window.ssthresh);
        }
    }

    /// returns whether the flow is done
    pub fn on_ack(
        &mut self,
        config: &Config,
        header: Header<P::Message>,
        host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>,
    ) -> bool {
        let Header::Ack {
            ack,
            sack,
            ts_echo,
            ece,
            tdn,
            ..
        } = header
        else {
            return false;
        };
        if (ack, sack) == (0, (0, 0)) {
            // one for each SYN that arrived, and the first is enough
            if self.handshake.take().is_some() {
                self.rto_at = None;
                self.rtt_sample((host.nic.now() - ts_echo).as_ps(), config);
                self.fill(config, false, host);
            }
            return false;
        }
        self.silent = 0;
        if self.rack.is_some() {
            self.with_rack(config, (ack, sack), (ts_echo, ece, tdn), host);
        } else {
            self.with_newreno(config, ack, (ts_echo, ece), host);
        }
        if let (Some(pacing), Some((srtt, _))) = (config.pacing, self.path.srtt_rttvar) {
            let slow = self.path.cwnd < self.path.ssthresh;
            let percent = if slow {
                pacing.slow_start
            } else {
                pacing.avoidance
            };
            let window = self.path.cwnd.min(config.room());
            self.pacing_rate = Some(Rate::per(
                window.saturating_mul(percent.into()) / 100,
                Duration::from_ps(srtt),
            ));
        }
        self.fill(config, true, host);
        self.snd_una == self.flow.size
    }

    /// tells the path selection of an ACK, which is for a segment that left at `at`
    fn hear(
        &mut self,
        (bytes, ece): (u64, bool),
        at: Time,
        config: &Config,
        host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>,
    ) {
        let fate = match ece {
            true => Fate::Marked,
            false => Fate::Good,
        };
        let rtt = host.nic.now() - at;
        let of = (config, self.flow.id);
        (self.connection).feedback((fate, bytes), (at, Some(rtt)), of, host);
    }

    /// RFC 6582
    fn with_newreno(
        &mut self,
        config: &Config,
        ack: u64,
        (ts_echo, ece): (Time, bool),
        host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>,
    ) {
        let mss = u64::from(config.mss);
        // a duplicate ACK says that one segment has arrived
        let news = ack.saturating_sub(self.snd_una).max(mss);
        self.hear((news, ece), ts_echo, config, host);
        self.safe_ack = ack > self.snd_una;
        if ack > self.snd_una {
            let acked = ack - self.snd_una;
            (self.snd_una, self.snd_nxt) = (ack, self.snd_nxt.max(ack));
            // the RTO starts again, but in a recovery with the first partial ACK alone
            if !matches!(self.path.state, State::NewReno { partial: true })
                || ack >= self.path.recover
            {
                self.rto_at = None;
            }
            self.rtt_sample((host.nic.now() - ts_echo).as_ps(), config);
            if !self.recovers() {
                self.dupacks = 0;
                self.grow(config, acked, (ts_echo, ece), host.nic);
            } else if ack >= self.path.recover {
                // full ACK: recovery ends
                self.path.cwnd = self.path.ssthresh.min(self.flight().max(mss) + mss);
                (self.path.state, self.dupacks) = (State::Open, 0);
            } else {
                // partial ACK: one more segment was lost
                self.path.cwnd = self.path.cwnd.saturating_sub(acked) + mss;
                self.path.state = State::NewReno { partial: true };
                self.retransmit(config, host);
            }
            let counted = acked.min(self.path.dctcp.ahead);
            self.path.dctcp.ahead -= counted;
            self.ecn_echo(config, acked - counted, ece, host);
        } else if ack == self.snd_una && self.snd_una < self.snd_max {
            // it says that one segment has arrived, and whether with CE, as any ACK does
            self.path.dctcp.ahead += mss;
            self.ecn_echo(config, mss, ece, host);
            self.dupacks += 1;
            if self.recovers() {
                self.path.cwnd += mss;
            } else if self.dupacks == 3
                // at `recover` itself they may be for segments that were sent again for nothing
                && (self.snd_una > self.path.recover || self.path.recover == 0)
            {
                self.path.ssthresh = self.reduced_once(config, Cause::DupAcks);
                self.path.cwnd = self.path.ssthresh + 3 * mss;
                (self.path.state, self.path.recover) =
                    (State::NewReno { partial: false }, self.snd_max);
                self.record(Cause::DupAcks, self.path.ssthresh, host);
                self.retransmit(config, host);
            } else if config.limited_transmit && self.dupacks < 3 {
                self.send_beyond_cwnd(config, host);
            }
        }
    }

    /// RFC 3042: a new segment for a duplicate ACK, if the receiver has room. with room in cwnd
    /// `fill` sends it
    fn send_beyond_cwnd(&mut self, config: &Config, host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>) {
        let Some(seq) = self.next() else {
            return;
        };
        let len = u64::from(config.mss).min(self.flow.size - seq);
        let fits = seq + len - self.snd_una <= config.room();
        if fits && self.room(seq, config) < len {
            self.send(seq, config, host);
        }
    }

    /// RFC 8985, with the reduction of RFC 9937
    fn with_rack(
        &mut self,
        config: &Config,
        (ack, (above, len)): (u64, (u32, u32)),
        (ts_echo, ece, tdn): (Time, bool, Tdn),
        host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>,
    ) {
        let Some(rack) = &mut self.rack else {
            return;
        };
        let start = ack + u64::from(above);
        let (sack, dsack) = match (above, u64::from(len)) {
            (0, len @ 1..) => (ack..ack, Some((ack + 1).saturating_sub(len))),
            (_, len) => (start..start + len, None),
        };
        let prior_in_flight = rack.board.in_flight();
        let now = host.nic.now();
        let newest = rack.board.acknowledge(now, ack, sack, ts_echo);
        let mut paths = std::iter::once(&self.path).chain(&self.others);
        let sample = match paths.any(|path| path.congestion.takes_deliveries()) {
            true => newest.and_then(|sent| rack.board.sample(sent, now)),
            false => None,
        };
        let news = rack.board.news_of_all();
        // a probe that repeated a segment repaired a loss if the ACK is for it, and not for
        // the time before
        let ended = rack.probe.take_if(|(end, _)| ack >= *end);
        let repaired = ended.is_some_and(|(_, again)| again.is_some_and(|at| ts_echo >= at));
        let advanced = ack > self.snd_una;
        if advanced {
            self.snd_una = ack;
            self.rto_at = None;
        }
        self.hear((news, ece), ts_echo, config, host);
        let heard = Heard {
            ts_echo,
            ece,
            dsack,
            tdn,
            advanced,
            repaired,
            prior_in_flight,
            sample,
        };
        self.in_each_tdn(|sender| sender.hears(config, heard, host));
    }

    /// whether the algorithm sets cwnd and the pacing rate itself. it does so here
    fn is_controlled(
        &mut self,
        (acked, lost): (u64, u64),
        heard: Heard,
        (now, mss): (Time, u64),
    ) -> bool {
        let delivery = Delivery {
            now,
            mss,
            acked,
            lost,
            delivered: self.rack.as_ref().map_or(0, |rack| rack.board.delivered()),
            prior_in_flight: heard.prior_in_flight,
            in_flight: self.flight(),
            rtt: now - heard.ts_echo,
            cwnd_limited: self.path.peak.0 + mss > self.path.cwnd,
            sample: heard.sample,
            ca_state: match self.path.state {
                State::Fast(_) => CaState::Recovery,
                State::Loss => CaState::Loss,
                _ => CaState::Open,
            },
        };
        let window = self.window();
        let control = self.path.congestion.on_delivery(&window, &delivery);
        if let Some(control) = control {
            (self.path.cwnd, self.pacing_rate) = (control.cwnd, Some(control.pacing_rate));
            if let (true, Some(rack)) = (control.app_limited, &mut self.rack) {
                rack.board.mark_app_limited();
            }
        }
        control.is_some()
    }

    /// what an ACK means for the path in use
    fn hears(
        &mut self,
        config: &Config,
        heard: Heard,
        host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>,
    ) {
        let (now, mss) = (host.nic.now(), u64::from(config.mss));
        let Heard { ts_echo, ece, .. } = heard;
        let acked = self.rack.as_ref().map_or(0, |rack| rack.board.news());
        // an ACK that came back in another TDN than its segment left in times neither
        if acked > 0 && heard.tdn == self.path.tdn {
            self.rtt_sample((now - ts_echo).as_ps(), config);
        }
        let was_fast = matches!(self.path.state, State::Fast(_));
        let undone = self.undo(heard, host);
        if self.repairs() && self.snd_una >= self.path.recover {
            self.path.state = State::Open;
            if let Some(rack) = &mut self.rack {
                rack.board.recovered();
            }
        }
        let lost = match config.recovery {
            Recovery::Rack | Recovery::Sack => self.find_lost(config, host),
            _ => 0,
        };
        self.safe_ack = heard.advanced && lost == 0;
        if self.path.congestion.takes_deliveries()
            && self.is_controlled((acked, lost), heard, (now, mss))
        {
            return;
        }
        if was_fast && !undone && !matches!(self.path.state, State::Fast(_)) {
            self.path.cwnd = self.path.ssthresh;
        }
        if acked > 0 {
            if heard.repaired && matches!(self.path.state, State::Open) {
                self.path.ssthresh = self.reduced_once(config, Cause::Rack);
                self.path.cwnd = self.path.cwnd.min(self.path.ssthresh);
                self.record(Cause::Rack, self.path.cwnd, host);
            } else if let State::Fast(_) = self.path.state {
                self.prr(acked, mss);
            } else {
                self.grow(config, acked, (ts_echo, ece), host.nic);
            }
        }
        self.ecn_echo(config, acked, ece, host);
    }

    /// takes the last reduction for loss back if nothing was lost: the first ACK of new data
    /// after a retransmission is for what left before it, or all that left again have arrived
    /// twice. returns whether it did
    fn undo(&mut self, heard: Heard, host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>) -> bool {
        let (Some(rack), Some(undo)) = (&mut self.rack, &mut self.path.undo) else {
            return false;
        };
        let Some(since) = undo.since else {
            return false;
        };
        if heard.dsack.is_some_and(|seq| seq >= undo.una) && undo.again > 0 {
            undo.again -= 1;
            rack.board.arrived_twice();
        }
        let late = heard.advanced && !undo.lost && heard.ts_echo < since;
        undo.lost |= heard.advanced;
        if !late && undo.again > 0 {
            return false;
        }
        rack.board.restore();
        let Window { cwnd, ssthresh } = undo.window;
        // not of a window that has grown beyond that since (RFC 9438, 4.9.2)
        if self.path.cwnd < cwnd {
            self.path.congestion.undo(&undo.congestion);
        }
        self.path.undo = None;
        self.path.cwnd = self.path.cwnd.max(cwnd);
        self.path.ssthresh = self.path.ssthresh.max(ssthresh);
        if self.repairs() {
            self.path.state = State::Open;
        }
        let (flow, cwnd) = (self.flow.id, self.path.cwnd);
        host.nic.record(|| Record::CwndRestored { flow, cwnd });
        true
    }

    /// what is taken for lost now, in bytes. the first of it begins a fast recovery
    fn find_lost(&mut self, config: &Config, host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>) -> u64 {
        let (repairs, srtt, before) = (self.repairs(), self.srtt(), self.window());
        let overdue = match self.path.srtt_rttvar {
            Some(_) => self.slowest(|srtt, rttvar| srtt + rttvar * 4),
            None => self.rto,
        };
        let Some(rack) = &mut self.rack else {
            return 0;
        };
        let by_count = config.recovery == Recovery::Sack;
        let window = rack.board.reordering_window(repairs, srtt);
        let now = host.nic.now();
        let of = (config, self.flow.id);
        let tell = |lost: &LostSegment| {
            self.path.congestion.on_loss(&before, lost);
            let fate = (Fate::Lost, lost.bytes);
            (self.connection).feedback(fate, (lost.sent, None), of, host);
        };
        let lost = match by_count {
            true => rack.board.detect_by_count(now, tell),
            false => rack.board.detect(now, (window, overdue), tell),
        };
        if lost > 0 && !repairs {
            let congestion = &self.path.congestion;
            self.path.undo =
                (!by_count).then(|| Undo::new((before, congestion), self.snd_una, &rack.board));
            let prior_cwnd = self.path.cwnd;
            self.path.ssthresh = self.reduced_once(config, Cause::Rack);
            self.path.state = State::Fast(Prr::new(self.path.ssthresh, prior_cwnd));
            self.path.recover = self.snd_max;
            self.record(Cause::Rack, self.path.ssthresh.min(prior_cwnd), host);
        }
        lost
    }

    /// the pace lets the next segment leave
    pub fn on_pace_timer(&mut self, config: &Config, host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>) {
        self.waits = false;
        self.fill(config, false, host);
    }

    /// a timer fired. if the RTO has expired: back to `snd_una` with a cwnd of one
    /// segment, and twice the RTO
    pub fn on_timer(&mut self, config: &Config, host: &mut Host<'_, impl Nic<Tcp<C, P>>, P>) {
        let (now, mss) = (host.nic.now(), u64::from(config.mss));
        let due = |at: Option<Time>| at.is_some_and(|at| at <= now);
        if let Some(handshake) = self.handshake {
            if due(self.rto_at) {
                self.timeouts += 1;
                self.connection.timeout((config, self.flow.id), host);
                self.ask(config, handshake, host);
            }
            return;
        }
        self.safe_ack = false;
        if due(self.timer) {
            self.timer = None;
        }
        let expired = due(self.rto_at);
        let (late, probe) = self.rack.as_ref().map_or((false, false), |rack| {
            let late = |margin| due(rack.board.due().map(|at| at + margin));
            let late = late(config.timer_margin) || expired && late(Duration::ZERO);
            (late, due(rack.probe_at))
        });
        if expired && !late && !probe {
            self.timeouts += 1;
            self.connection.timeout((config, self.flow.id), host);
            if config.recovery == Recovery::Rack
                && !self.repairs()
                && let Some(rack) = &self.rack
            {
                let before = (self.window(), &self.path.congestion);
                self.path.undo = Some(Undo::new(before, self.snd_una, &rack.board));
            }
            // ssthresh stays while one RTO follows another (RFC 5681, 3.1), and with Linux in a
            // recovery too. pFabric's ns-2 halves it every time
            let stays = match config.recovery {
                Recovery::Rack => self.silent > 0 || self.recovers(),
                Recovery::Timeout => false,
                Recovery::NewReno | Recovery::Sack => self.silent > 0,
            };
            let ssthresh = self.reduced(Cause::Timeout, 0, mss);
            if !stays {
                self.path.ssthresh = ssthresh;
            }
            (self.dupacks, self.path.recover) = (0, self.snd_max);
            let (srtt, before) = (self.srtt(), self.window());
            if let Some(rack) = &mut self.rack {
                let window = rack.board.reordering_window(true, srtt);
                // with nothing but the RTO to go by, all is lost
                let spares = config.recovery == Recovery::Rack;
                let of = (config, self.flow.id);
                let tell = |lost: &LostSegment| {
                    self.path.congestion.on_loss(&before, lost);
                    let fate = (Fate::Lost, lost.bytes);
                    (self.connection).feedback(fate, (lost.sent, None), of, host);
                };
                rack.board.expire(now, spares.then_some(window), tell);
                rack.probe = None;
                self.path.state = State::Loss;
            } else {
                self.snd_nxt = self.snd_una;
                self.path.state = State::Open;
            }
            self.path.cwnd = mss + self.rack.as_ref().map_or(0, |rack| rack.board.in_flight());
            self.rto = (self.rto * 2).min(config.max_rto);
            self.rto_at = None;
            self.record(Cause::Timeout, self.path.cwnd, host);
            self.silent += 1;
            if self.probes(config) {
                let probe = Header::Data {
                    flow: self.flow.id,
                    seq: self.snd_una,
                    len: 0,
                    ts: now,
                    flags: Flags::default(),
                    tag: self.flow.tag,
                };
                let entropy = self.entropy(config.header_size + 1, Kind::Control, config, host);
                let packet = Packet {
                    bytes: config.header_size + 1,
                    header: probe,
                    ..self.packet(config, self.snd_una, entropy, host.nic)
                };
                host.nic.send(0, packet);
            }
        } else {
            // one of them ran in place of the RTO
            self.rto_at = self.rto_at.filter(|_| !expired);
            if let Some(rack) = &mut self.rack {
                rack.probe_at = rack.probe_at.filter(|_| !probe);
            }
            let mut lost = false;
            if late {
                self.in_each_tdn(|sender| {
                    if sender.find_lost(config, host) > 0 {
                        sender.prr(mss, mss);
                        lost = true;
                    }
                });
            }
            if probe && !lost {
                self.probe(config, host);
            }
        }
        self.fill(config, false, host);
    }
}

impl<C> Path<C> {
    fn new(config: &Config, tdn: Tdn, congestion: C) -> Path<C> {
        let alpha = match config.ecn {
            EcnMode::Dctcp(dctcp) => u64::from(dctcp.initial_alpha) * ONE / 1_024,
            _ => 0,
        };
        Path {
            tdn,
            congestion,
            cwnd: u64::from(config.initial_window) * u64::from(config.mss),
            ssthresh: u64::MAX,
            peak: (0, 0),
            state: State::Open,
            recover: 0,
            undo: None,
            srtt_rttvar: config
                .handshake_rtt
                .map(|rtt| (rtt.as_ps(), rtt.as_ps() / 2)),
            dctcp: Alpha {
                value: alpha,
                ..Alpha::default()
            },
            cwr_end: 0,
            echoes: false,
        }
    }

    /// for the next flow, with its cwnd brought into the range `cwnd`
    fn renew(&mut self, cwnd: &RangeInclusive<u64>) {
        self.cwnd = self.cwnd.clamp(*cwnd.start(), *cwnd.end());
        (self.peak, self.state) = ((0, 0), State::Open);
        (self.recover, self.cwr_end, self.undo) = (0, 0, None);
        self.dctcp = Alpha {
            value: self.dctcp.value,
            ..Alpha::default()
        };
    }
}

impl<C: Clone> Undo<C> {
    fn new((window, congestion): (Window, &C), una: u64, board: &Board) -> Box<Undo<C>> {
        let (again, since) = board.retransmits_in_flight();
        Box::new(Undo {
            window,
            congestion: congestion.clone(),
            una,
            since,
            again,
            lost: false,
        })
    }
}

impl Prr {
    fn new(ssthresh: u64, prior_cwnd: u64) -> Prr {
        Prr {
            ssthresh,
            prior_cwnd,
            prr_delivered: 0,
            prr_out: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::tcp::Algorithm;
    use crate::model::{HostId, SwitchId};

    const SEGMENT: u64 = 1_460;

    /// a sender with nine segments unacknowledged and its window on the way down to seven
    fn nine_to_seven() -> Sender<Algorithm, ()> {
        let config = Config::new(Duration::from_ms(10));
        let flow = Flow::new(HostId(0), 0, u64::MAX);
        let dst = Address::new(SwitchId(0), 0);
        let connection = Connection::from(0, 0);
        let mut sender = Sender::new(
            &config,
            Algorithm::RENO,
            (flow, dst),
            connection,
            Time::ZERO,
        );
        (sender.path.cwnd, sender.snd_max) = (9 * SEGMENT, 9 * SEGMENT);
        sender.path.state = State::Prr(Prr::new(7 * SEGMENT, 9 * SEGMENT));
        sender.safe_ack = true;
        sender
    }

    /// one segment is acknowledged, and what the window then allows is sent, as `fill` would
    fn acknowledge(sender: &mut Sender<Algorithm, ()>) -> u64 {
        sender.snd_una += SEGMENT;
        sender.prr(SEGMENT, SEGMENT);
        let sent = (sender.snd_una + sender.path.cwnd - sender.snd_max) / SEGMENT;
        sender.snd_max += sent * SEGMENT;
        if let State::Prr(prr) = &mut sender.path.state {
            prr.prr_out += sent * SEGMENT;
        }
        sent
    }

    /// RFC 9937 by hand, nine segments to seven. after n acknowledgements 7n/9 may have left,
    /// rounded up: 1, 2, 3, 4, and 4 again, so the fifth lets none out. the sixth finds seven
    /// unacknowledged, which is the target, and from then on every one lets one out
    #[test]
    fn a_window_comes_down_in_step_with_what_is_acknowledged() {
        let mut sender = nine_to_seven();
        let mut segments = Vec::new();
        for _ in 0..9 {
            let sent = acknowledge(&mut sender);
            segments.push((sent, sender.path.cwnd / SEGMENT));
        }
        let expected = [1, 1, 1, 1, 0, 0, 1, 1, 1].into_iter();
        let expected: Vec<_> = expected.zip([9, 9, 9, 9, 8, 7, 7, 7, 7]).collect();
        assert_eq!(segments, expected);
    }

    /// new segments leave for the duplicate ACKs of a recovery, so 40 can be outstanding with a
    /// window of 8. a loss after it halves the window, and so does an RTO in it, though cwnd has
    /// a segment for each of these ACKs. an ACK with ECE for one of 8 leaves 7, and halves 8
    #[test]
    fn a_reduction_halves_the_window_and_not_what_is_outstanding() {
        let mut sender = nine_to_seven();
        sender.path.state = State::Open;
        (sender.path.cwnd, sender.snd_max) = (8 * SEGMENT, 7 * SEGMENT);
        assert_eq!(sender.reduced(Cause::Ecn, SEGMENT, SEGMENT), 4 * SEGMENT);
        (sender.path.cwnd, sender.snd_max) = (8 * SEGMENT, 40 * SEGMENT);
        assert_eq!(sender.reduced(Cause::DupAcks, 0, SEGMENT), 4 * SEGMENT);
        sender.path.state = State::NewReno { partial: true };
        (sender.path.cwnd, sender.path.ssthresh) = (41 * SEGMENT, 8 * SEGMENT);
        assert_eq!(sender.reduced(Cause::Timeout, 0, SEGMENT), 4 * SEGMENT);
    }

    /// below the target a window catches up by what was acknowledged and not yet sent for,
    /// or by this acknowledgement if that is more, and one segment if the ACK shows no loss:
    /// never all at once
    #[test]
    fn a_window_below_its_target_catches_up_slowly() {
        // five of the nine are acknowledged at once and nothing was sent: four are left,
        // three short of seven
        let mut sender = nine_to_seven();
        sender.snd_una = 5 * SEGMENT;
        sender.prr(5 * SEGMENT, SEGMENT);
        assert_eq!(sender.path.cwnd, 7 * SEGMENT);
        // three unacknowledged, and as much was sent as acknowledged. one more is
        // acknowledged: one for it and one more may leave, not the four it is short, and
        // the one alone if more is lost
        for (safe_ack, segments) in [(true, 2), (false, 1)] {
            let mut sender = nine_to_seven();
            (sender.snd_una, sender.safe_ack) = (6 * SEGMENT, safe_ack);
            if let State::Prr(prr) = &mut sender.path.state {
                (prr.prr_delivered, prr.prr_out) = (2 * SEGMENT, 3 * SEGMENT);
            }
            sender.prr(SEGMENT, SEGMENT);
            assert_eq!(sender.path.cwnd, (3 + segments) * SEGMENT);
        }
    }
}
