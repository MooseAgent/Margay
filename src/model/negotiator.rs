//! NegotiaToR (Liang et al., SIGCOMM 2024): ToRs agree over the optical fabric itself which of
//! them sends to which. an uplink of a ToR has a tunable laser, and an AWGR, which is passive,
//! leads the light to another ToR by its wavelength. all ToRs have one clock. an epoch has two
//! phases. in the predefined phase a ToR has a short slot with every other, for messages and a
//! packet of data. in the scheduled phase an uplink stays with one ToR. to agree takes three
//! epochs: a ToR requests uplinks of those that it has data for. they grant theirs in turn, each
//! to one ToR. the next epoch the ToR accepts one grant for each uplink of its own, and sends.
//! a host stands for a ToR with its servers, with a port for each uplink, and an AWGR is a
//! switch that cuts through at once.
//! simplified: a ToR with nothing to say leaves its slot empty, where the paper has a dummy by
//! which the far end notices a failed link. nothing is sent again

use super::app::ReceivedFlow;
use super::checks::{check_control, check_cycle, check_less, check_range, check_sorted};
use super::directory::HostId;
use super::host::{Flow, Nic, Transport};
use super::network::{Network, NetworkError};
use super::packet::Packet;
use super::port::{Link, Queue};
use super::random::Random;
use crate::kernel::{Duration, Time};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// `presets::negotiator_2024` has those of the paper
#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub tors: u32,
    /// of a ToR
    pub uplinks: u32,
    pub fabric: Fabric,
    /// `payload` of 0: no data in this phase
    pub predefined: Phase,
    pub scheduled: Phase,
    /// a ToR requests uplinks of another while it has more bytes than this left for it, besides
    /// what goes in the slot itself
    pub request_threshold: u64,
    /// what a ToR has for another goes by priority: a byte goes one down for each of these that
    /// is not more than the bytes of its flow before it
    pub demotion_thresholds: &'static [u64],
}

/// how AWGRs join ToRs
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Fabric {
    /// one for each uplink of a ToR, with all ToRs
    Parallel,
    /// each has this many on either side. so many ToRs make a group, and each uplink of a ToR
    /// leads to one group
    ThinClos(u32),
}

/// slots of equal length, one after another. a packet leaves `guard` after the start of its slot
#[derive(Clone, Copy, Debug)]
pub struct Phase {
    pub slots: u32,
    pub slot: Duration,
    /// for lasers to tune
    pub guard: Duration,
    /// bytes of a packet, besides data and of data at most
    pub header_size: u32,
    pub payload_size: u32,
}

impl Phase {
    fn length(&self) -> Duration {
        self.slot * u64::from(self.slots)
    }

    /// bytes of a full packet
    fn packet(&self) -> u32 {
        self.header_size + self.payload_size
    }

    #[track_caller]
    fn check(&self, name: &str) {
        let of = |field: &str| format!("{name}.{field}");
        check_cycle((&of("slots"), self.slots), (&of("slot"), self.slot));
        check_less((&of("guard"), self.guard), (&of("slot"), self.slot));
        check_range(&of("header_size"), self.header_size, ..=65_535);
        let most = u32::from(u16::MAX) - self.header_size;
        check_range(&of("payload_size"), self.payload_size, ..=most);
    }
}

impl Config {
    /// both phases
    pub fn epoch(&self) -> Duration {
        self.predefined.length() + self.scheduled.length()
    }

    #[track_caller]
    fn check(&self) {
        let Config { tors, uplinks, .. } = *self;
        check_range("tors", tors, 2..);
        // a grant has a bit for each
        check_range("uplinks", uplinks, 1..=u64::BITS);
        let pairs = match self.fabric {
            Fabric::Parallel => (tors - 1).div_ceil(uplinks),
            Fabric::ThinClos(size) => {
                assert!(
                    size.checked_mul(uplinks) == Some(tors),
                    "fabric is ThinClos({size}) with {uplinks} uplinks and {tors} tors, and a ToR \
                     has an uplink for each {size} of them"
                );
                size
            }
        };
        self.predefined.check("predefined");
        self.scheduled.check("scheduled");
        let (slots, more) = (self.predefined.slots, self.scheduled.slots);
        assert!(
            slots >= pairs,
            "predefined.slots is {slots}, and {tors} tors with {uplinks} uplinks need {pairs} to \
             reach each other"
        );
        check_range("scheduled.slots", more, ..=u32::MAX - slots);
        check_control("predefined.header_size", self.predefined.header_size);
        check_control("scheduled.payload_size", self.scheduled.payload_size);
        check_sorted("demotion_thresholds", self.demotion_thresholds);
    }

    /// thin-clos: the group that `port` of `tor` leads to. that of the ToRs there which leads back
    /// has the same number
    fn group(size: u32, tors: u32, (tor, port): (u32, u32)) -> u32 {
        let groups = tors / size;
        (port + groups - tor / size) % groups
    }

    /// where `tor` sends to from `port` in `slot` of the predefined phase
    fn peer(&self, tor: u32, (port, slot): (u32, u32)) -> Option<u32> {
        let to = match self.fabric {
            Fabric::Parallel => {
                let ahead = slot * self.uplinks + port + 1;
                if ahead >= self.tors {
                    return None;
                }
                (tor + ahead) % self.tors
            }
            Fabric::ThinClos(size) => {
                let group = Config::group(size, self.tors, (tor, port));
                group * size + (tor + slot) % size
            }
        };
        (to != tor).then_some(to)
    }

    /// `port` of `tor` leads to `other`
    fn reaches(&self, (tor, port): (u32, u32), other: u32) -> bool {
        match self.fabric {
            Fabric::Parallel => true,
            Fabric::ThinClos(size) => Config::group(size, self.tors, (tor, port)) == other / size,
        }
    }
}

/// what goes with a packet
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Header {
    /// predefined phase: the sender requests, and it grants these of its ports, a bit each
    request: bool,
    grants: u64,
    data: Option<Data>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Data {
    /// `Flow::id`, its bytes, `Flow::tag` and `Transport::start` of it
    flow: u32,
    size: u64,
    tag: u64,
    start: Time,
    payload: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Timer {
    /// a slot begins
    Slot,
}

/// written by a receiver when every byte of a flow has arrived
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub struct Completion {
    pub flow: u32,
    pub src: HostId,
    pub size: u64,
    /// flow completion time: from `Transport::start` at the sender to the last arrival
    pub fct: Duration,
}

/// NegotiaToR at one ToR
#[derive(Clone)]
pub struct Negotiator {
    config: Config,
    /// what waits for each ToR
    backlogs: Vec<Backlog>,
    /// ToRs that have requested since the epoch began
    requests: BTreeSet<u32>,
    /// ports granted since then, and by whom
    offers: Vec<(u32, u32)>,
    /// by ToR, the ports that it is granted in this epoch, a bit each
    grants: BTreeMap<u32, u64>,
    /// by port, where it sends to in the scheduled phase
    matches: Vec<Option<u32>>,
    /// by port, who comes first. where a port reaches every ToR all grants go by the first
    grant_rings: Vec<u32>,
    accept_rings: Vec<u32>,
    /// of `grants` and `matches`
    epoch: u64,
    /// it acts next in the slot of this number in this epoch, at this time
    due: Option<(u64, u32, Time)>,
    /// bytes in all backlogs
    waiting: u64,
    /// bytes that have come, of flows that are not complete
    incoming: BTreeMap<(HostId, u32), u64>,
    received: u64,
    granted: u64,
    accepted: u64,
}

/// for one ToR, by priority: flows that go one after another
#[derive(Clone, Default)]
struct Backlog {
    levels: Vec<VecDeque<u32>>,
    /// by `Flow::id`, each with its next byte
    flows: BTreeMap<u32, (Data, u64)>,
    bytes: u64,
}

impl Backlog {
    fn add(&mut self, flow: &Flow, start: Time, demotion: &[u64]) {
        self.levels.resize(demotion.len() + 1, VecDeque::new());
        let piece = Data {
            flow: flow.id,
            size: flow.size,
            tag: flow.tag,
            start,
            payload: 0,
        };
        self.flows.insert(flow.id, (piece, 0));
        for (level, from) in self.levels.iter_mut().zip([&0].into_iter().chain(demotion)) {
            if *from < flow.size {
                level.push_back(flow.id);
            }
        }
        self.bytes += flow.size;
    }

    /// up to `most` bytes of the flow that is first. their first byte counts for the priority
    fn take(&mut self, most: u32, demotion: &[u64]) -> Option<Data> {
        for (level, until) in (self.levels.iter_mut()).zip(demotion.iter().chain([&u64::MAX])) {
            while let Some(flow) = level.front() {
                let flow = self.flows.get_mut(flow);
                let Some((piece, next)) = flow.filter(|(_, next)| next < until) else {
                    level.pop_front();
                    continue;
                };
                let payload = u64::from(most).min(piece.size - *next);
                *next += payload;
                self.bytes -= payload;
                let piece = Data {
                    payload: payload as u32,
                    ..*piece
                };
                if *next == piece.size {
                    self.flows.remove(&piece.flow);
                    level.pop_front();
                }
                return Some(piece);
            }
        }
        None
    }
}

/// of `wants`, the first at `ring` or after it, which then goes on behind that
fn turn(ring: &mut u32, tors: u32, wants: impl Iterator<Item = u32>) -> Option<u32> {
    let next = wants.min_by_key(|tor| (tor + tors - *ring) % tors)?;
    *ring = (next + 1) % tors;
    Some(next)
}

impl Negotiator {
    #[track_caller]
    pub fn new(config: Config, mut random: Random) -> Negotiator {
        config.check();
        // ToRs that all began with the same one would go on to grant the same ones
        let mut ring = |_| random.below(config.tors.into()) as u32;
        Negotiator {
            config,
            grant_rings: (0..config.uplinks).map(&mut ring).collect(),
            accept_rings: (0..config.uplinks).map(&mut ring).collect(),
            backlogs: vec![Backlog::default(); config.tors as usize],
            requests: BTreeSet::new(),
            offers: Vec::new(),
            grants: BTreeMap::new(),
            matches: vec![None; config.uplinks as usize],
            epoch: 0,
            due: None,
            waiting: 0,
            incoming: BTreeMap::new(),
            received: 0,
            granted: 0,
            accepted: 0,
        }
    }

    /// ToRs, and the AWGRs between them. `link`: from a ToR to an AWGR
    #[track_caller]
    pub fn network(
        config: Config,
        link: Link,
        seed: u64,
    ) -> Result<Network<Negotiator>, NetworkError> {
        config.check();
        let (tors, ports) = (config.tors, config.uplinks);
        let phases = [
            ("predefined", config.predefined),
            ("scheduled", config.scheduled),
        ];
        for (name, phase) in phases {
            let (slot, guard) = (phase.slot, phase.guard);
            let takes = link.interval(phase.packet());
            assert!(
                guard + takes <= slot,
                "{name}.slot is {slot} with a guard of {guard}, and a full packet takes {takes}"
            );
        }
        let mut network = Network::new(seed);
        network.cut_through(0);
        // light has no buffer to wait in. a packet that comes as the one before it ends still
        // finds that there
        let full = (config.predefined.packet()).max(config.scheduled.packet());
        let down = [Queue::new(2 * u64::from(full))];
        let up = [Queue::new(u64::MAX)];
        // an AWGR and the one for the other direction are one switch
        let mut awgrs = BTreeMap::new();
        for tor in 0..tors {
            let mut host = None;
            for port in 0..ports {
                let ends = match config.fabric {
                    Fabric::Parallel => (port, port),
                    Fabric::ThinClos(size) => {
                        let (near, far) = (tor / size, Config::group(size, tors, (tor, port)));
                        (near.min(far), near.max(far))
                    }
                };
                let awgr = *(awgrs.entry(ends)).or_insert_with(|| network.switch(Duration::ZERO));
                let queues = (&down[..], &up[..]);
                match host {
                    None => {
                        let random = Random::new(seed, tor, 0);
                        let transport = Negotiator::new(config, random);
                        let tor = network.host(awgr, link, queues, transport, ())?;
                        host = Some(tor);
                    }
                    Some(host) => {
                        network.attach(host, awgr, link, queues)?;
                    }
                }
            }
        }
        Ok(network)
    }

    /// bytes of data that have come since the start of the run
    pub fn received(&self) -> u64 {
        self.received
    }

    /// uplinks granted to others since then, for an epoch each
    pub fn grants(&self) -> u64 {
        self.granted
    }

    /// grants accepted since then
    pub fn matches(&self) -> u64 {
        self.accepted
    }

    /// the first slot in which a packet may leave at `now` or later: its epoch, its number there,
    /// and when it does
    fn slot(&self, now: Time) -> (u64, u32, Time) {
        let Config {
            predefined,
            scheduled,
            ..
        } = self.config;
        let epoch = self.config.epoch();
        let number = now.as_ps() / epoch.as_ps();
        let start = Time::ZERO + epoch * number;
        let next = |from: Time, phase: Phase| {
            let first = from + phase.guard;
            let past = now.as_ps().saturating_sub(first.as_ps());
            let slot = past.div_ceil(phase.slot.as_ps());
            (slot < phase.slots.into()).then(|| (slot as u32, first + phase.slot * slot))
        };
        if let Some((slot, at)) = next(start, predefined) {
            return (number, slot, at);
        }
        if let Some((slot, at)) = next(start + predefined.length(), scheduled) {
            return (number, predefined.slots + slot, at);
        }
        (number + 1, 0, start + epoch + predefined.guard)
    }

    /// acts in the first slot after `now`, if not before
    fn act_after(&mut self, now: Time, nic: &mut impl Nic<Negotiator>) {
        let next @ (.., at) = self.slot(now + Duration::from_ps(1));
        if self.due.is_none_or(|(.., due)| due > at) {
            self.due = Some(next);
            nic.timer(at - nic.now(), Timer::Slot);
        }
    }

    /// a port that is matched has something to send
    fn has_data(&self) -> bool {
        let mut matched = self.matches.iter().flatten();
        matched.any(|to| self.backlogs[*to as usize].bytes > 0)
    }

    /// what was requested is granted, and what was granted is accepted
    fn negotiate(&mut self, nic: &impl Nic<Negotiator>) {
        let (config, own) = (self.config, nic.host().0);
        let Config {
            tors,
            uplinks: ports,
            fabric,
            ..
        } = config;
        self.grants.clear();
        for port in 0..ports {
            let ring = match fabric {
                Fabric::Parallel => 0,
                Fabric::ThinClos(_) => port,
            };
            let asks = self.requests.iter().copied();
            let asks = asks.filter(|tor| config.reaches((own, port), *tor));
            if let Some(tor) = turn(&mut self.grant_rings[ring as usize], tors, asks) {
                *self.grants.entry(tor).or_default() |= 1 << port;
                self.granted += 1;
            }
        }
        self.requests.clear();
        for port in 0..ports {
            let offers = self.offers.iter().filter(|(at, _)| *at == port);
            let ring = &mut self.accept_rings[port as usize];
            let to = turn(ring, tors, offers.map(|(_, tor)| *tor));
            self.matches[port as usize] = to;
            self.accepted += u64::from(to.is_some());
        }
        self.offers.clear();
    }

    /// each port has its turn with another ToR
    fn predefined(&mut self, slot: u32, nic: &mut impl Nic<Negotiator>) {
        let Config {
            predefined,
            request_threshold,
            demotion_thresholds,
            ..
        } = self.config;
        for port in 0..self.config.uplinks {
            let Some(to) = self.config.peer(nic.host().0, (port, slot)) else {
                continue;
            };
            let backlog = &mut self.backlogs[to as usize];
            let data = match predefined.payload_size {
                0 => None,
                payload => backlog.take(payload, demotion_thresholds),
            };
            let header = Header {
                request: backlog.bytes > request_threshold,
                grants: self.grants.get(&to).copied().unwrap_or(0),
                data,
            };
            self.grants.remove(&to);
            self.waiting -= header.data.map_or(0, |piece| piece.payload.into());
            if header.request || header.grants > 0 || header.data.is_some() {
                self.send((port, to), &predefined, header, nic);
            }
        }
    }

    /// each port that is matched has a packet
    fn scheduled(&mut self, nic: &mut impl Nic<Negotiator>) {
        let Config {
            scheduled,
            demotion_thresholds,
            ..
        } = self.config;
        for port in 0..self.config.uplinks {
            let to = self.matches[port as usize];
            let backlog = to.map(|to| &mut self.backlogs[to as usize]);
            let data = backlog
                .and_then(|backlog| backlog.take(scheduled.payload_size, demotion_thresholds));
            if let (Some(to), Some(data)) = (to, data) {
                self.waiting -= u64::from(data.payload);
                let header = Header {
                    request: false,
                    grants: 0,
                    data: Some(data),
                };
                self.send((port, to), &scheduled, header, nic);
            }
        }
    }

    fn send(
        &self,
        (port, to): (u32, u32),
        phase: &Phase,
        header: Header,
        nic: &mut impl Nic<Negotiator>,
    ) {
        let Some(dst) = nic.directory().address(HostId(to), port) else {
            return;
        };
        let payload = header.data.map_or(0, |piece| piece.payload);
        nic.send(
            port,
            Packet::new(dst, nic.address(port), phase.header_size + payload, header),
        );
    }
}

impl Transport for Negotiator {
    type Header = Header;
    type Timer = Timer;
    type Record = Completion;

    const HANDLES_INIT: bool = false;

    fn max_ports(&self) -> Option<u32> {
        Some(u32::MAX)
    }

    fn start<N: Nic<Negotiator>>(&mut self, flow: Flow, nic: &mut N) {
        let now = nic.now();
        self.backlogs[flow.dst.0 as usize].add(&flow, now, self.config.demotion_thresholds);
        self.waiting += flow.size;
        self.act_after(now, nic);
    }

    fn receive<N: Nic<Negotiator>>(&mut self, _: u32, packet: Packet<Header>, nic: &mut N) {
        let Some(src) = nic.directory().host(packet.src) else {
            return;
        };
        let Header {
            request,
            grants,
            data,
        } = packet.header;
        if request {
            self.requests.insert(src.0);
        }
        let granted = (0..u64::BITS).filter(|port| grants >> port & 1 == 1);
        self.offers.extend(granted.map(|port| (port, src.0)));
        if request || grants > 0 {
            self.act_after(nic.now(), nic);
        }
        let Some(piece) = data else {
            return;
        };
        self.received += u64::from(piece.payload);
        let key = (src, piece.flow);
        let come = self.incoming.get(&key).unwrap_or(&0) + u64::from(piece.payload);
        if come < piece.size {
            self.incoming.insert(key, come);
            return;
        }
        self.incoming.remove(&key);
        let fct = nic.now().since(piece.start);
        nic.record(|| Completion {
            flow: piece.flow,
            src,
            size: piece.size,
            fct,
        });
        nic.received(ReceivedFlow::new(src, piece.flow, piece.tag));
    }

    fn timer<N: Nic<Negotiator>>(&mut self, _: Timer, nic: &mut N) {
        let now = nic.now();
        // it may have acted since, or will before
        let Some((epoch, slot, _)) = self.due.take_if(|(.., at)| *at <= now) else {
            return;
        };
        if slot == 0 {
            self.negotiate(nic);
        } else if epoch != self.epoch {
            self.grants.clear();
            self.matches.fill(None);
        }
        self.epoch = epoch;
        let Config {
            predefined,
            scheduled,
            ..
        } = self.config;
        let last = predefined.slots + scheduled.slots - 1;
        let more = if slot < predefined.slots {
            self.predefined(slot, nic);
            slot + 1 < predefined.slots && (self.waiting > 0 || !self.grants.is_empty())
                || self.has_data()
        } else {
            self.scheduled(nic);
            slot < last && self.has_data()
        };
        if more {
            self.act_after(now, nic);
        } else if self.waiting > 0 || !self.requests.is_empty() || !self.offers.is_empty() {
            self.act_after(Time::ZERO + self.config.epoch() * (epoch + 1), nic);
        }
    }
}
