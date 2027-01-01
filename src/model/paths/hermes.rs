//! Hermes (Zhang et al., SIGCOMM 2017). a host sorts the paths to each rack by their ECN marks and
//! RTT, and moves a flow off a congested path if there is enough to gain. it stops using paths that
//! lose packets. one host of each rack probes the others, and tells its rack

use super::{Endpoint, Fate, Feedback, Kind, Outgoing, Path, PathSelection, Probed, Reply, Route};
use crate::kernel::{Duration, Time};
use crate::model::checks::{check_range, check_wait};
use crate::model::directory::HostId;
use crate::model::dre::Dre;
use crate::model::packet::{Address, SwitchId};
use crate::model::port::Speed;
use crate::model::random::Random;
use std::collections::BTreeMap;

pub use crate::model::dre::Decay;

/// shares are in parts per million
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Config {
    /// T_ECN: with a smaller share of its bytes marked, and an RTT below `low_rtt`, a path is good.
    /// with a larger one, and an RTT above `high_rtt`, it is congested. any other path is gray
    pub ecn_threshold: u32,
    /// T_RTT_low
    pub low_rtt: Duration,
    /// T_RTT_high
    pub high_rtt: Duration,
    /// Delta_ECN and Delta_RTT: a path is notably better than another if both are lower by more
    pub ecn_margin: u32,
    pub rtt_margin: Duration,
    /// S: a flow leaves a congested path if it has sent more on it,
    pub sent_threshold: u64,
    /// and R: takes a smaller share of its host's link, which has this speed
    pub rate_threshold: u32,
    pub line_rate: Speed,
    /// how fast the estimates of rates forget
    pub decay: Decay,
    /// of the newest sample in a path's share of marks and RTT
    pub gain: u32,
    /// one host of each rack probes 2 random paths to each other rack so often, and the best one of
    /// before. none: no probes
    pub probe_interval: Option<Duration>,
    /// a path has failed for 2 hosts after more RTOs without an ACK between
    pub max_timeouts: u32,
    /// it has failed for all if it is not congested and loses a larger share of its bytes, in so
    /// long
    pub loss_threshold: u32,
    pub loss_period: Duration,
    /// what a flow loses so soon after it has moved does not count: packets on the new path may
    /// have overtaken those on the old one
    pub reordering_window: Duration,
    /// ACKs of a flow stay on their path unless they pause for longer
    pub ack_flowlet_gap: Duration,
}

/// a flow, from its sender
#[derive(Clone, Debug)]
pub struct Connection {
    host: HostId,
    to: Address,
    /// how many there are
    paths: u16,
    path: u16,
    /// its next packet picks a path whatever that of before is like
    anew: bool,
    moved: Option<Time>,
    /// on this path
    sent: u64,
    rate: Dre,
}

/// what the host that probes tells its rack
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Report {
    rack: SwitchId,
    path: u16,
    marked: bool,
    rtt: Duration,
}

/// to probe
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Round;

/// a path to a rack, as this host sees it
#[derive(Clone, Copy, Default, Debug)]
struct Sensed {
    /// share of marks and RTT, once there is a sample
    seen: Option<(u32, Duration)>,
    /// r_p: of the flows of this host
    rate: Dre,
    /// bytes sent and lost since then
    since: Time,
    sent: u64,
    lost: u64,
    failed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Quality {
    Good,
    Gray,
    Congested,
}

#[derive(Clone, Debug)]
pub struct Hermes {
    config: Config,
    random: Random,
    /// by rack, and by path
    racks: BTreeMap<SwitchId, Vec<Sensed>>,
    /// RTOs without an ACK between, of a path to a host
    timeouts: BTreeMap<(HostId, u16), u32>,
    /// of the flows that this host receives: path and time of the last ACK
    acks: BTreeMap<(Address, u32), (u16, Time)>,
    /// by rack, what the last round of probes has found to have the lowest RTT
    best: BTreeMap<SwitchId, (Duration, u16)>,
}

impl Config {
    #[track_caller]
    fn check(&self) {
        check_wait("decay.period", self.decay.period);
        check_range("decay.share", self.decay.share, 1..=1_000_000);
        check_range("gain", self.gain, 0..=1_000_000);
        if let Some(interval) = self.probe_interval {
            check_wait("probe_interval", interval);
        }
    }

    fn quality(&self, sensed: &Sensed) -> Quality {
        match sensed.seen {
            Some((ecn, rtt)) if ecn < self.ecn_threshold && rtt < self.low_rtt => Quality::Good,
            Some((ecn, rtt)) if ecn > self.ecn_threshold && rtt > self.high_rtt => {
                Quality::Congested
            }
            _ => Quality::Gray,
        }
    }

    /// `a` than `b`
    fn is_notably_better(&self, a: &Sensed, b: &Sensed) -> bool {
        match (a.seen, b.seen) {
            (Some(a), Some(b)) => {
                let is_faster = a.1 < b.1 && b.1 - a.1 > self.rtt_margin;
                a.0.saturating_add(self.ecn_margin) < b.0 && is_faster
            }
            _ => false,
        }
    }

    fn hear(&self, sensed: &mut Sensed, marked: bool, rtt: Duration) {
        let sample = if marked { 1_000_000 } else { 0 };
        let mean = |old: u64, new: u64| {
            let gain = u64::from(self.gain);
            (old * (1_000_000 - gain) + new * gain) / 1_000_000
        };
        sensed.seen = Some(match sensed.seen {
            None => (sample, rtt),
            Some((ecn, old)) => (
                mean(ecn.into(), sample.into()) as u32,
                Duration::from_ps(mean(old.as_ps(), rtt.as_ps())),
            ),
        });
    }

    /// with each packet and loss: whether too much is lost
    fn count(&self, sensed: &mut Sensed, now: Time, (sent, lost): (u64, u64)) {
        if now - sensed.since >= self.loss_period {
            let [lost, sent] = [sensed.lost, sensed.sent].map(u128::from);
            let too_much = lost * 1_000_000 > sent * u128::from(self.loss_threshold);
            sensed.failed |= too_much && self.quality(sensed) != Quality::Congested;
            (sensed.since, sensed.sent, sensed.lost) = (now, 0, 0);
        }
        sensed.sent += sent;
        sensed.lost += lost;
    }
}

impl Hermes {
    /// each host needs a `random` of its own
    #[track_caller]
    pub fn new(config: Config, random: Random) -> Hermes {
        config.check();
        Hermes {
            config,
            random,
            racks: BTreeMap::new(),
            timeouts: BTreeMap::new(),
            acks: BTreeMap::new(),
            best: BTreeMap::new(),
        }
    }

    /// share of marks and RTT of `path` to `rack`, and whether it has failed for all
    pub fn sensed(&self, rack: SwitchId, path: u16) -> Option<(u32, Duration, bool)> {
        let sensed = self.racks.get(&rack)?.get(usize::from(path))?;
        let (ecn, rtt) = sensed.seen?;
        Some((ecn, rtt, sensed.failed))
    }

    fn at(&mut self, rack: SwitchId, path: u16) -> &mut Sensed {
        let paths = self.racks.entry(rack).or_default();
        let length = paths.len().max(usize::from(path) + 1);
        paths.resize(length, Sensed::default());
        &mut paths[usize::from(path)]
    }

    fn has_failed(&mut self, host: HostId, rack: SwitchId, path: u16) -> bool {
        let timeouts = self.timeouts.get(&(host, path)).copied();
        timeouts.is_some_and(|count| count > self.config.max_timeouts) || self.at(rack, path).failed
    }

    /// of `those`, one at random of the paths on which this host sends least
    fn least_used(&mut self, rack: SwitchId, those: &[u16], now: Time) -> Option<u16> {
        let decay = self.config.decay;
        let rate = |path: &u16| self.racks[&rack][usize::from(*path)].rate.bytes(now, decay);
        let least = those.iter().map(rate).min()?;
        let those: Vec<u16> = those
            .iter()
            .copied()
            .filter(|path| rate(path) == least)
            .collect();
        Some(those[self.random.below(those.len() as u64) as usize])
    }

    /// for a flow that begins, or that lost its path: the best there is, and never `but` if there
    /// is another
    fn pick(
        &mut self,
        (host, rack, paths): (HostId, SwitchId, u16),
        but: Option<u16>,
        now: Time,
    ) -> u16 {
        let config = self.config;
        let all: Vec<u16> = (0..paths).filter(|path| Some(*path) != but).collect();
        let works = |path: &u16| !self.has_failed(host, rack, *path);
        let working: Vec<u16> = all.iter().copied().filter(works).collect();
        for quality in [Quality::Good, Quality::Gray] {
            let paths = &self.racks[&rack];
            let is = |path: &u16| config.quality(&paths[usize::from(*path)]) == quality;
            let those: Vec<u16> = working.iter().copied().filter(is).collect();
            if let Some(path) = self.least_used(rack, &those, now) {
                return path;
            }
        }
        let those = match (working.is_empty(), all.is_empty()) {
            (false, _) => working,
            (_, false) => all,
            _ => return but.unwrap_or(0),
        };
        those[self.random.below(those.len() as u64) as usize]
    }

    /// for a flow on a congested path: one that is notably better
    fn better(
        &mut self,
        (host, rack, paths): (HostId, SwitchId, u16),
        than: u16,
        now: Time,
    ) -> Option<u16> {
        let config = self.config;
        let works = |path: &u16| !self.has_failed(host, rack, *path);
        let working: Vec<u16> = (0..paths).filter(works).collect();
        let sensed = &self.racks[&rack];
        let old = sensed[usize::from(than)];
        let is = |quality| {
            let is = |path: &u16| {
                let new = &sensed[usize::from(*path)];
                config.quality(new) == quality && config.is_notably_better(new, &old)
            };
            working.iter().copied().filter(is).collect::<Vec<u16>>()
        };
        let (good, gray) = (is(Quality::Good), is(Quality::Gray));
        let good = self.least_used(rack, &good, now);
        good.or_else(|| self.least_used(rack, &gray, now))
    }

    /// probes each other rack, if this host is the first of its own
    fn probe<E: Endpoint<Hermes>>(&mut self, endpoint: &mut E) {
        let Some(interval) = self.config.probe_interval else {
            return;
        };
        let directory = endpoint.directory();
        let Some(here) = directory.address(endpoint.host(), 0) else {
            return;
        };
        let first = |rack| directory.hosts_at(rack).next();
        if first(here.switch()) != Some(endpoint.host()) {
            return;
        }
        let others = directory.racks().filter(|rack| *rack != here.switch());
        let others: Vec<_> = others
            .filter_map(|rack| Some((rack, first(rack)?)))
            .collect();
        for (rack, host) in others {
            let Some(to) = endpoint.directory().address(host, 0) else {
                continue;
            };
            let paths = endpoint.directory().paths(here, to).min(1 << 16) as u64;
            if paths < 2 {
                continue;
            }
            let mut those: Vec<u16> = self.best.remove(&rack).iter().map(|best| best.1).collect();
            let wanted = (those.len() + 2).min(paths as usize);
            while those.len() < wanted {
                let path = self.random.below(paths) as u16;
                if !those.contains(&path) {
                    those.push(path);
                }
            }
            for path in those {
                endpoint.probe(0, host, along(path));
            }
        }
        endpoint.timer(interval, Round);
    }

    fn hear(&mut self, report: Report) {
        let config = self.config;
        let sensed = self.at(report.rack, report.path);
        config.hear(sensed, report.marked, report.rtt);
    }
}

/// by source routing: the number of a shortest path
fn along(path: u16) -> Path {
    Path {
        index: path,
        entropy: path.into(),
    }
}

impl PathSelection for Hermes {
    type Connection = Connection;
    type Message = Report;
    type Timer = Round;

    const HANDLES_INIT: bool = true;

    fn init<E: Endpoint<Hermes>>(&mut self, endpoint: &mut E) {
        self.probe(endpoint);
    }

    fn connect<E: Endpoint<Hermes>>(&mut self, route: Route, endpoint: &mut E) -> Connection {
        let paths = endpoint
            .directory()
            .paths(route.from, route.to)
            .clamp(1, 1 << 15) as u16;
        // so that there is a place for each
        self.at(route.to.switch(), paths - 1);
        Connection {
            host: route.host,
            to: route.to,
            paths,
            path: 0,
            anew: true,
            moved: None,
            sent: 0,
            rate: Dre::default(),
        }
    }

    fn next<E: Endpoint<Hermes>>(
        &mut self,
        flow: &mut Connection,
        packet: Outgoing,
        endpoint: &mut E,
    ) -> Option<Path> {
        let (now, config) = (endpoint.now(), self.config);
        let rack = flow.to.switch();
        let to = (flow.host, rack, flow.paths);
        let before = flow.path;
        if flow.paths > 1 {
            if flow.anew || self.has_failed(flow.host, rack, flow.path) {
                flow.path = self.pick(to, None, now);
                flow.anew = false;
            } else if flow.sent > config.sent_threshold
                && config.quality(self.at(rack, flow.path)) == Quality::Congested
                && is_slower(flow.rate.bytes(now, config.decay), config)
                && let Some(path) = self.better(to, flow.path, now)
            {
                flow.path = path;
            }
        }
        if flow.path != before && flow.sent > 0 {
            (flow.moved, flow.sent) = (Some(now), 0);
        }
        if packet.kind != Kind::Control {
            flow.sent += u64::from(packet.bytes);
            flow.rate.add(now, packet.bytes, config.decay);
        }
        let sensed = self.at(rack, flow.path);
        sensed.rate.add(now, packet.bytes, config.decay);
        config.count(sensed, now, (packet.bytes.into(), 0));
        Some(along(flow.path))
    }

    fn feedback<E: Endpoint<Hermes>>(
        &mut self,
        flow: &mut Connection,
        feedback: Feedback,
        endpoint: &mut E,
    ) {
        let (now, config) = (endpoint.now(), self.config);
        let sensed = self.at(flow.to.switch(), feedback.path);
        if feedback.fate == Fate::Lost {
            let counts = flow
                .moved
                .is_none_or(|moved| now - moved > config.reordering_window);
            let lost = if counts { feedback.bytes } else { 0 };
            return config.count(sensed, now, (0, lost));
        }
        if let Some(rtt) = feedback.rtt {
            config.hear(sensed, feedback.fate != Fate::Good, rtt);
        }
        self.timeouts.remove(&(flow.host, feedback.path));
    }

    fn timeout<E: Endpoint<Hermes>>(&mut self, flow: &mut Connection, _: &mut E) {
        flow.anew = true;
        *self.timeouts.entry((flow.host, flow.path)).or_default() += 1;
    }

    /// as a flow that begins. the path of before may be one that loses them
    fn reply<E: Endpoint<Hermes>>(&mut self, reply: Reply, endpoint: &mut E) -> u32 {
        let (now, rack) = (endpoint.now(), reply.to.switch());
        let paths = endpoint
            .directory()
            .paths(reply.from, reply.to)
            .clamp(1, 1 << 15) as u16;
        let Some(host) = endpoint.directory().host(reply.to).filter(|_| paths > 1) else {
            return reply.entropy;
        };
        let key = (reply.to, reply.flow);
        let before = self.acks.get(&key).copied();
        let path = match before {
            Some((path, last)) if now - last <= self.config.ack_flowlet_gap => path,
            _ => {
                self.at(rack, paths - 1);
                self.pick((host, rack, paths), before.map(|(path, _)| path), now)
            }
        };
        self.acks.insert(key, (path, now));
        path.into()
    }

    fn probed<E: Endpoint<Hermes>>(
        &mut self,
        _: Option<&mut Connection>,
        probed: Probed,
        endpoint: &mut E,
    ) {
        let directory = endpoint.directory();
        let (here, there) = (endpoint.host(), directory.address(probed.host, 0));
        let (Some(rack), Some(own)) = (there, directory.address(here, 0)) else {
            return;
        };
        let report = Report {
            rack: rack.switch(),
            path: probed.path,
            marked: probed.marked,
            rtt: endpoint.now() - probed.sent,
        };
        let this = (report.rtt, report.path);
        let best = self.best.entry(report.rack).or_insert(this);
        *best = this.min(*best);
        self.hear(report);
        let others = directory
            .hosts_at(own.switch())
            .filter(|host| *host != here);
        for host in others.collect::<Vec<_>>() {
            endpoint.send_message(0, host, along(0), REPORT, report);
        }
    }

    fn message<E: Endpoint<Hermes>>(&mut self, _: HostId, report: Report, _: &mut E) {
        self.hear(report);
    }

    fn timer<E: Endpoint<Hermes>>(
        &mut self,
        _: Option<&mut Connection>,
        _: Round,
        endpoint: &mut E,
    ) {
        self.probe(endpoint);
    }
}

/// bytes of a packet with a report, as small as Ethernet has them
const REPORT: u32 = 64;

/// a `Dre` of `bytes` than R
fn is_slower(bytes: u64, config: Config) -> bool {
    let Decay { period, share } = config.decay;
    // at a rate it goes toward that times `period` over `share`
    let time = u128::from(config.line_rate.time(bytes).as_ps()) * u128::from(share);
    time < u128::from(period.as_ps()) * u128::from(config.rate_threshold)
}
