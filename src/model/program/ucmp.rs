//! UCMP (Li et al., SIGCOMM 2024), uniform-cost multipath routing between ToRs that rotor
//! switches join. not the unequal-cost multipath of the same name. a path is a chain of
//! circuits, one after another in time: a packet waits at a ToR until the circuit to the next one
//! is lit. paths with more hops arrive sooner, and those with fewer leave more of the network to
//! others. the cost of a path is its latency and, for each hop, a share of the time that the
//! bytes of the flow take on a link. so a short flow goes by the path that arrives first, and the
//! more bytes a flow has, the longer it waits to save hops. the first ToR chooses the path. a ToR
//! where a packet cannot leave by it chooses again, from there.
//! simplified: all rotor switches turn at the same times. to choose again takes no time, and a
//! packet is dropped only if no path has room

use super::{Asic, Descriptor, Events, Program};
use crate::kernel::{Duration, Time};
use crate::model::checks::{NOT_NEGATIVE, check_range, check_span};
use crate::model::directory::Directory;
use crate::model::ocs::{CircuitSchedule, Uplink};
use crate::model::packet::{Fields, SwitchId, Trim};
use crate::model::port::Queue;
use crate::model::random::Random;
use crate::rapid;
use std::collections::{BTreeMap, VecDeque};
use std::convert::Infallible;
use std::hash::Hash;
use std::sync::Arc;

/// for each slot in which a packet may set out, and each pair of ToRs: of every number of hops
/// the paths that arrive first, if they arrive sooner than those with fewer hops. the default has
/// none
#[derive(Clone, Default, Debug)]
pub struct Paths {
    first: Time,
    slot: Duration,
    /// at the start of a slot, and at its end for a clock that is behind
    dark: Duration,
    early: Duration,
    /// before the matchings start over
    slots: u32,
    switches: u32,
    /// by slot, source and destination: where its levels begin, and where the last end
    groups: Vec<u32>,
    /// in each group the most hops first
    levels: Vec<Level>,
    /// where the hops of each path begin, and where the last end
    ends: Vec<u32>,
    hops: Vec<Step>,
}

/// paths of a group with as many hops, which arrive in the same slot
#[derive(Clone, Copy, Debug)]
struct Level {
    hops: u32,
    /// slots from the one in which the packet sets out to the one in which it arrives, both
    /// counted
    slots: u32,
    first: u32,
    count: u32,
}

/// a circuit on a path
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Step {
    /// of the ToR that sends
    pub port: u32,
    /// how many slots after the packet has set out
    pub wait: u32,
}

/// for paths with one more hop: how the best of them reach a ToR
#[derive(Clone, Copy)]
struct Reach {
    /// slots until the last circuit
    wait: u32,
    /// last circuits, each the ToR before it and its port: a part of `Table::last`
    first: u32,
    count: u32,
}

const NEVER: Reach = Reach {
    wait: u32::MAX,
    first: 0,
    count: 0,
};

impl Paths {
    fn empty(circuits: &CircuitSchedule) -> Option<Paths> {
        let all = || circuits.uplinks.iter().flatten();
        let one = all().next()?;
        let times = |uplink: &Uplink| {
            let Uplink {
                first,
                slot,
                dark,
                early,
                ..
            } = *uplink;
            (first, slot, dark, early, uplink.peers.len())
        };
        let alike = all().all(|uplink| times(uplink) == times(one));
        alike.then(|| Paths {
            first: one.first,
            slot: one.slot,
            dark: one.dark,
            early: one.early,
            slots: one.peers.len() as u32,
            switches: circuits.uplinks.len() as u32,
            groups: vec![0],
            levels: Vec::new(),
            ends: vec![0],
            hops: Vec::new(),
        })
    }

    /// none unless all rotor switches turn at the same times and have as many matchings
    pub fn new(circuits: &CircuitSchedule) -> Option<Paths> {
        let mut paths = Paths::empty(circuits)?;
        let (slots, switches) = (paths.slots, circuits.uplinks.len());
        // by destination: slot, source and its port
        let mut into: Vec<Vec<(u32, u32, u32)>> = vec![Vec::new(); switches];
        for (from, uplinks) in (0..).zip(&circuits.uplinks) {
            for uplink in uplinks {
                for (slot, peer) in (0..).zip(&uplink.peers) {
                    if let Some(peer) = peer.filter(|peer| peer.0 != from) {
                        into[peer.0 as usize].push((slot, from, uplink.port));
                    }
                }
            }
        }
        for begins in 0..slots {
            let from_here = into.iter().map(|circuits| {
                let wait = |slot: u32| (slot + slots - begins) % slots;
                let mut sorted: Vec<_> = (circuits.iter())
                    .map(|&(slot, from, port)| (wait(slot), from, port))
                    .collect();
                sorted.sort_unstable();
                sorted
            });
            paths.add_slot(&from_here.collect::<Vec<_>>());
        }
        Some(paths)
    }

    /// in place of UCMP's paths one for each pair of ToRs, a shortest over the circuits of the slot
    /// in which a packet sets out. where several are as short, `random` picks
    pub fn shortest(circuits: &CircuitSchedule, random: &mut Random) -> Option<Paths> {
        let mut paths = Paths::empty(circuits)?;
        for slot in 0..paths.slots as usize {
            for from in 0..paths.switches {
                // by ToR: hops from `from`, and the last of them
                let mut reached = vec![(0, Vec::new()); paths.switches as usize];
                let mut ring = vec![from];
                let mut hops = 0;
                while !ring.is_empty() {
                    hops += 1;
                    let mut next = Vec::new();
                    for via in ring {
                        for uplink in &circuits.uplinks[via as usize] {
                            let Some(SwitchId(to)) = uplink.peers[slot] else {
                                continue;
                            };
                            let (before, last) = &mut reached[to as usize];
                            if to != from && (*before == 0 || *before == hops) {
                                if *before == 0 {
                                    next.push(to);
                                }
                                *before = hops;
                                last.push((via, uplink.port));
                            }
                        }
                    }
                    ring = next;
                }
                for (hops, last) in &reached {
                    if *hops > 0 {
                        paths.levels.push(Level {
                            hops: *hops,
                            slots: 1,
                            first: paths.ends.len() as u32 - 1,
                            count: 1,
                        });
                        let start = paths.hops.len();
                        let mut last = last;
                        while !last.is_empty() {
                            let (via, port) = last[random.below(last.len() as u64) as usize];
                            paths.hops.push(Step { port, wait: 0 });
                            last = &reached[via as usize].1;
                        }
                        paths.hops[start..].reverse();
                        paths.ends.push(paths.hops.len() as u32);
                    }
                    paths.groups.push(paths.levels.len() as u32);
                }
            }
        }
        Some(paths)
    }

    /// the groups of the next slot. `into`: circuits by destination, each the slots until it is
    /// lit, the source and its port, the soonest first
    fn add_slot(&mut self, into: &[Vec<(u32, u32, u32)>]) {
        let switches = into.len();
        let at = |from: u32, to: usize| from as usize * switches + to;
        // by hops less 1, by source and destination
        let mut rounds: Vec<Vec<Reach>> = Vec::new();
        let mut last: Vec<(u32, u32)> = Vec::new();
        let mut least = vec![u32::MAX; switches * switches];
        loop {
            let mut round = vec![NEVER; switches * switches];
            let mut better = false;
            for (to, circuits) in into.iter().enumerate() {
                for from in 0..switches as u32 {
                    if from as usize == to {
                        continue;
                    }
                    let arrives = |&&(wait, via, _): &&(u32, u32, u32)| match rounds.last() {
                        None => via == from,
                        Some(before) => via != from && before[at(from, via as usize)].wait <= wait,
                    };
                    let mut ready = circuits.iter().filter(arrives);
                    let Some(&(wait, via, port)) = ready.next() else {
                        continue;
                    };
                    let first = last.len() as u32;
                    last.push((via, port));
                    let ties = ready.take_while(|circuit| circuit.0 == wait);
                    last.extend(ties.map(|&(_, via, port)| (via, port)));
                    let count = last.len() as u32 - first;
                    round[at(from, to)] = Reach { wait, first, count };
                    let least = &mut least[at(from, to)];
                    better |= wait < *least;
                    *least = wait.min(*least);
                }
            }
            if !better {
                break;
            }
            rounds.push(round);
        }
        for from in 0..switches as u32 {
            for to in 0..switches {
                let begin = self.levels.len();
                let mut least = u32::MAX;
                for (before, round) in rounds.iter().enumerate() {
                    let reach = round[at(from, to)];
                    if reach.wait >= least {
                        continue;
                    }
                    least = reach.wait;
                    self.levels.push(Level {
                        hops: before as u32 + 1,
                        slots: reach.wait + 1,
                        first: self.ends.len() as u32 - 1,
                        count: reach.count,
                    });
                    for tie in 0..reach.count {
                        let start = self.hops.len();
                        let (mut via, port) = last[(reach.first + tie) as usize];
                        let wait = reach.wait;
                        self.hops.push(Step { port, wait });
                        // on the way there, of equals the first
                        for round in rounds[..before].iter().rev() {
                            let reach = round[at(from, via as usize)];
                            let port;
                            (via, port) = last[reach.first as usize];
                            let wait = reach.wait;
                            self.hops.push(Step { port, wait });
                        }
                        self.hops[start..].reverse();
                        self.ends.push(self.hops.len() as u32);
                    }
                }
                self.levels[begin..].reverse();
                self.groups.push(self.levels.len() as u32);
            }
        }
    }

    /// slots before the matchings start over
    pub fn slots(&self) -> u32 {
        self.slots
    }

    fn levels(&self, slot: u32, from: SwitchId, to: SwitchId) -> &[Level] {
        if from.0.max(to.0) >= self.switches {
            return &[];
        }
        let slot = (slot % self.slots) as usize;
        let switches = self.switches as usize;
        let group = (slot * switches + from.0 as usize) * switches + to.0 as usize;
        &self.levels[self.groups[group] as usize..self.groups[group + 1] as usize]
    }

    fn steps(&self, path: u32) -> &[Step] {
        let path = path as usize;
        &self.hops[self.ends[path] as usize..self.ends[path + 1] as usize]
    }

    /// the paths of a packet that sets out at `from` in `slot`, those with the most hops first
    pub fn group(&self, slot: u32, from: SwitchId, to: SwitchId) -> impl Iterator<Item = &[Step]> {
        let levels = self.levels(slot, from, to).iter();
        let paths = levels.flat_map(|level| level.first..level.first + level.count);
        paths.map(|path| self.steps(path))
    }

    /// the slot that `now` is in, from 0
    fn slot_at(&self, now: Time) -> u32 {
        let since = now.as_ps() + self.slot.as_ps() - self.first.as_ps();
        (since / self.slot.as_ps()) as u32
    }

    /// when the circuits of `slot` are lit, and when they end
    fn circuits(&self, slot: u32) -> (Time, Time) {
        let ends = self.first + self.slot * u64::from(slot);
        let from = match slot {
            0 => Time::ZERO,
            _ => self.first + self.slot * u64::from(slot - 1) + self.dark,
        };
        let until = ends.as_ps().saturating_sub(self.early.as_ps());
        (from, Time::from_ps(until))
    }
}

/// `Paths::new` has the paths
#[derive(Clone, Debug)]
pub struct Config<F> {
    pub paths: Arc<Paths>,
    /// what a hop costs, in parts of the time that the bytes of the flow take on a link
    pub alpha: f64,
    /// a packet has left this long before its circuit ends
    pub guard: Duration,
    /// from the header of a packet, the bytes of its flow that count: what the flow has sent
    /// before it, or the size if that is known
    pub bytes: F,
}

/// where a packet is on its way
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Route {
    /// in `Paths`
    path: u32,
    /// hops made
    made: u32,
    /// slot in which it set out
    began: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
#[non_exhaustive]
pub struct Counters {
    /// packets that came from a host for another ToR
    pub routed: u64,
    /// those of them that found no room on the path of the least cost
    pub diverted: u64,
    /// packets that came from another ToR and could not go on by their path
    pub rerouted: u64,
}

/// packets that wait at a port for one slot. as this begins they go to the queues of the port,
/// which mark, trim and drop them as if they had waited there
#[derive(Clone, Default)]
struct Waiting {
    packets: VecDeque<Descriptor<Option<Route>>>,
    /// how long what the port keeps of them will take, until the next may begin
    takes: Duration,
    /// bytes by class
    bytes: BTreeMap<u8, u64>,
}

/// the program of the ToRs
#[derive(Clone)]
pub struct Ucmp<F> {
    config: Config<F>,
    /// by port and by slot
    calendars: Vec<Vec<Waiting>>,
    /// packets in them
    waiting: u64,
    /// the last whose packets have gone to the ports
    slot: u32,
    armed: bool,
    counters: Counters,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Timer {
    /// the circuits of a slot are lit
    Slot,
}

impl<F> Ucmp<F> {
    #[track_caller]
    pub fn new(config: Config<F>) -> Ucmp<F> {
        check_range("alpha", config.alpha, NOT_NEGATIVE);
        check_span("guard", config.guard);
        Ucmp {
            config,
            calendars: Vec::new(),
            waiting: 0,
            slot: 0,
            armed: false,
            counters: Counters::default(),
        }
    }

    pub fn counters(&self) -> Counters {
        self.counters
    }
}

/// bytes that a packet keeps in `queue`, which `has_room` for all of it. none if it is dropped
fn keeps<G>(queue: &Queue, has_room: bool, packet: &Fields<G>) -> u32 {
    if has_room {
        return packet.bytes();
    }
    let trimming = queue.trimming.filter(|_| packet.trim() != Trim::Never);
    trimming.map_or(0, |trimming| trimming.size.min(packet.bytes()))
}

impl<F: Clone + Send> Ucmp<F> {
    /// what waits for the circuits that are lit now goes to the ports
    fn open<H, X: Asic<H, Self>>(&mut self, asic: &mut X)
    where
        F: Fn(&H) -> u64,
    {
        let paths = &self.config.paths;
        let slot = paths.slot_at(asic.now());
        // the circuits of a slot begin dark
        let slot = slot - u32::from(asic.now() < paths.circuits(slot).0);
        if slot == self.slot {
            return;
        }
        self.slot = slot;
        let at = (slot % paths.slots) as usize;
        for (port, slots) in (0..).zip(&mut self.calendars) {
            let waiting = slots.get_mut(at).map(std::mem::take);
            for packet in waiting.unwrap_or_default().packets {
                self.waiting -= 1;
                asic.send(port, packet);
            }
        }
    }

    /// whether `packet` can leave from `port` in `slot`, and its queue has room for some of it. none
    /// if it is too late
    fn has_room<H, X: Asic<H, Self>>(
        &self,
        (port, slot): (u32, u32),
        packet: &Descriptor<Option<Route>>,
        asic: &mut X,
    ) -> Option<bool>
    where
        F: Fn(&H) -> u64,
    {
        let Config { paths, guard, .. } = &self.config;
        let (now, there) = (asic.now(), asic.port(port));
        let (class, bytes) = (packet.class(), packet.bytes());
        let queue = there.queue(class);
        if slot <= self.slot {
            let (_, until) = paths.circuits(self.slot);
            let arrives = |takes: Duration| now + takes + *guard <= until;
            let in_time = slot == self.slot && arrives(there.link().serialization(bytes));
            let keeps = keeps(queue, there.has_room(class, bytes), packet);
            return in_time.then(|| keeps > 0 && arrives(there.sojourn_time(bytes)));
        }
        let slots = self.calendars.get(port as usize);
        let waiting = slots.and_then(|slots| slots.get((slot % paths.slots) as usize));
        let (before, queued) = waiting.map_or((Duration::ZERO, 0), |waiting| {
            let queued = waiting.bytes.get(&class);
            (waiting.takes, queued.copied().unwrap_or(0))
        });
        let has_room = queued + u64::from(bytes) <= queue.size;
        let keeps = keeps(queue, has_room, packet);
        let takes = before + there.link().serialization(keeps) + *guard;
        Some(keeps > 0 && paths.dark + takes + paths.early <= paths.slot)
    }

    /// sends `packet` from `port` in `slot`, now or later. there is room
    fn leave<H, X: Asic<H, Self>>(
        &mut self,
        (port, slot): (u32, u32),
        packet: Descriptor<Option<Route>>,
        asic: &mut X,
    ) where
        F: Fn(&H) -> u64,
    {
        if slot == self.slot {
            asic.send(port, packet);
            return;
        }
        let (slots, there) = (self.config.paths.slots, asic.port(port));
        let port = port as usize;
        if self.calendars.len() <= port {
            self.calendars.resize_with(port + 1, Vec::new);
        }
        let calendar = &mut self.calendars[port];
        calendar.resize_with(slots as usize, Waiting::default);
        let waiting = &mut calendar[(slot % slots) as usize];
        let queued = waiting.bytes.entry(packet.class()).or_default();
        let queue = there.queue(packet.class());
        let has_room = *queued + u64::from(packet.bytes()) <= queue.size;
        let keeps = keeps(queue, has_room, &packet);
        if has_room {
            *queued += u64::from(keeps);
        }
        waiting.takes = waiting.takes + there.link().interval(keeps);
        waiting.packets.push_back(packet);
        self.waiting += 1;
        self.arm(asic);
    }

    /// wakes up as the next circuits are lit
    fn arm<H, X: Asic<H, Self>>(&mut self, asic: &mut X)
    where
        F: Fn(&H) -> u64,
    {
        if self.waiting > 0 && !self.armed {
            self.armed = true;
            let (from, _) = self.config.paths.circuits(self.slot + 1);
            asic.timer(from - asic.now(), Timer::Slot);
        }
    }

    /// `packet` sets out from here. returns whether it does by the path of the least cost
    fn route<H, X: Asic<H, Self>>(
        &mut self,
        mut packet: Descriptor<Option<Route>>,
        asic: &mut X,
    ) -> bool
    where
        F: Fn(&H) -> u64,
    {
        let bytes = asic
            .header(&packet)
            .map(|header| (self.config.bytes)(header));
        let now = self.slot.max(self.config.paths.slot_at(asic.now()));
        let (here, to) = (asic.switch(), packet.dst().switch());
        if self.config.paths.levels(now, here, to).is_empty() {
            asic.unroutable(packet);
            return false;
        }
        // a message goes by the path that arrives first
        let Some((route, hop, is_best)) = self.choose(now, bytes.unwrap_or(0), &packet, asic)
        else {
            asic.drop(packet);
            return false;
        };
        packet.shim = Some(route);
        self.leave(hop, packet, asic);
        is_best
    }

    /// the path of the least cost that has room, its first hop, and whether that is the best of
    /// all. this slot may be over before there is room, so the paths of the next one count too
    fn choose<H, X: Asic<H, Self>>(
        &self,
        now: u32,
        bytes: u64,
        packet: &Descriptor<Option<Route>>,
        asic: &mut X,
    ) -> Option<(Route, (u32, u32), bool)>
    where
        F: Fn(&H) -> u64,
    {
        let Config { paths, alpha, .. } = &self.config;
        let (src, dst) = (packet.src(), packet.dst());
        let (here, to) = (asic.switch(), dst.switch());
        let slots = [now, now + 1].map(|began| (began, paths.levels(began, here, to)));
        let all = || (slots.iter()).flat_map(|(began, levels)| levels.iter().map(|l| (*began, l)));
        let (_, first) = all().next()?;
        let link = asic.port(paths.steps(first.first)[0].port).speed();
        let hop = alpha * link.time(bytes).as_ps() as f64;
        let cost = |(began, level): (u32, &Level)| {
            let slots = f64::from(began - now + level.slots);
            slots * paths.slot.as_ps() as f64 + f64::from(level.hops) * hop
        };
        let flow = [
            u64::from(src.switch().0) << 32 | u64::from(src.port()),
            u64::from(dst.switch().0) << 32 | u64::from(dst.port()),
            packet.entropy().into(),
        ];
        let turn = rapid::hash(&flow, 0) as u32;
        let mut is_best = true;
        let mut after = (f64::NEG_INFINITY, 0);
        // the next one by cost, and of equals by place
        while let Some((at, (began, level))) = (1..)
            .zip(all())
            .filter(|(at, level)| {
                let cost = cost(*level);
                cost > after.0 || cost == after.0 && *at > after.1
            })
            .min_by(|(_, a), (_, b)| cost(*a).total_cmp(&cost(*b)))
        {
            after = (cost((began, level)), at);
            for tie in 0..level.count {
                let path = level.first + (turn % level.count + tie) % level.count;
                let Step { port, wait } = paths.steps(path)[0];
                let hop = (port, began + wait);
                match self.has_room(hop, packet, asic) {
                    None => {}
                    Some(false) => is_best = false,
                    Some(true) => {
                        let made = 0;
                        return Some((Route { path, made, began }, hop, is_best));
                    }
                }
            }
        }
        None
    }
}

impl<H, F: Fn(&H) -> u64 + Clone + Send> Program<H> for Ucmp<F> {
    /// none before the first ToR
    type Shim = Option<Route>;
    type Message = Infallible;
    type Timer = Timer;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = ();

    const EVENTS: Events = Events::NONE.ingress();
    const DUPLICATES_PACKETS: bool = false;

    fn check(&self, _: &Directory) -> Result<(), String> {
        match self.config.paths.slots {
            0 => {
                Err("has no paths, which Paths::new makes from the circuits of the network".into())
            }
            _ => Ok(()),
        }
    }

    fn ingress<X: Asic<H, Self>>(
        &mut self,
        _: u32,
        mut packet: Descriptor<Self::Shim>,
        asic: &mut X,
    ) {
        let to = packet.dst();
        if to.switch() == asic.switch() {
            asic.send(to.port(), packet);
            return;
        }
        self.open(asic);
        let Some(route) = &mut packet.shim else {
            self.counters.routed += 1;
            self.counters.diverted += u64::from(!self.route(packet, asic));
            return;
        };
        route.made += 1;
        let Route { path, made, began } = *route;
        let Step { port, wait } = self.config.paths.steps(path)[made as usize];
        let hop = (port, began + wait);
        if self.has_room(hop, &packet, asic) == Some(true) {
            return self.leave(hop, packet, asic);
        }
        self.counters.rerouted += 1;
        self.route(packet, asic);
    }

    fn timer<X: Asic<H, Self>>(&mut self, _: Timer, asic: &mut X) {
        self.armed = false;
        self.open(asic);
        self.arm(asic);
    }
}
