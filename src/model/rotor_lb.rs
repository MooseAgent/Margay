//! RotorLB (Mellette et al., SIGCOMM 2017): bulk traffic over rotor switches. what a host has to
//! send waits there for a circuit to the rack that it is for. what is left of a circuit takes
//! packets for other racks to hosts of this one, which store them and send them on in the same
//! way, so that no packet takes more than two hops. for that hosts offer and accept at the start
//! of each circuit.
//! a slot of an uplink has a quota for each host of the rack, and each sends at its share of the
//! uplink. of the quota go first the packets that the host has stored, then its own for the rack
//! at the other end, and then those for others.
//! simplified: hosts have the clock of the rotor switches and know their schedule. nothing is
//! sent again, as the switches of a rack hold every packet of a slot

use super::app::ReceivedFlow;
use super::checks::{check_class, check_control, check_sizes, check_span, check_wait};
use super::directory::HostId;
use super::host::{Flow, Nic, Transport, resolve};
use super::ocs::CircuitSchedule;
use super::packet::{Address, Descriptor, Packet, SwitchId};
use super::port::Speed;
use super::program::{Asic, Events, Program};
use super::random::Random;
use crate::kernel::{Duration, Time};
use std::collections::{BTreeMap, VecDeque};
use std::convert::Infallible;
use std::sync::Arc;

#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// payload bytes of a full packet, and header bytes of every packet
    pub mss: u32,
    pub header_size: u32,
    /// of the link of a host
    pub line_rate: Speed,
    /// the quota ends this long before the circuit does
    pub guard: Duration,
    /// hosts offer packets for other racks. without it every packet waits for a direct circuit
    pub indirect: bool,
    /// a host answers the offers of a rack this long after the first of them
    pub answer_delay: Duration,
    /// traffic class of data, and of offers and answers
    pub class: u8,
    pub control_class: u8,
}

/// header of a RotorLB packet, whose entropy value is the uplink that it takes
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Header {
    Data(Data),
    Offer {
        /// packets the host sends to this one in the slot in any case, how many more it has
        /// for it, and how many more its quota has room for
        sends: u32,
        more: u32,
        room: u32,
        /// packets for hosts of other racks
        others: Arc<[(HostId, u32)]>,
    },
    Accept {
        more: u32,
        others: Arc<[(HostId, u32)]>,
    },
}

/// a data packet of a flow
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub struct Data {
    pub from: HostId,
    pub to: HostId,
    /// `Flow::id`, how many packets and how many bytes it has, `Flow::tag`, and
    /// `Transport::start` of it
    pub flow: u32,
    pub packets: u32,
    pub size: u64,
    pub tag: u64,
    pub start: Time,
    /// bytes that this packet carries
    pub payload: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Timer {
    /// uplink `.0` gets its next circuit
    Slot(u32),
    /// the offers from rack `.0` are answered
    Decide(SwitchId),
    /// a packet may leave by the pace
    Pace,
}

/// written by a receiver when every packet of a flow has arrived
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub struct Completion {
    pub flow: u32,
    pub src: HostId,
    pub size: u64,
    /// flow completion time: from `Transport::start` at the sender to the last arrival
    pub fct: Duration,
}

/// RotorLB at one host
#[derive(Clone)]
pub struct RotorLb {
    config: Config,
    circuits: Arc<CircuitSchedule>,
    random: Random,
    /// what it has to send to other racks, by host, and to hosts of its own
    own: BTreeMap<HostId, Backlog>,
    near: Backlog,
    /// what it has stored for others, by host
    stored: BTreeMap<HostId, VecDeque<Data>>,
    uplinks: Vec<Uplink>,
    /// by rack, those not yet answered
    offers: BTreeMap<SwitchId, Vec<Offer>>,
    /// packets that have come, by flow
    incoming: BTreeMap<(HostId, u32), u32>,
    /// `port_idle` is to come
    busy: bool,
    /// of the timer `Pace`
    wake: Option<Time>,
}

/// flows that go one after another, each with its start and the packets that have left
#[derive(Clone, Default)]
struct Backlog {
    flows: VecDeque<(Flow, Time, u32)>,
    packets: u32,
}

impl Backlog {
    fn add(&mut self, flow: Flow, start: Time, packets: u32) {
        self.flows.push_back((flow, start, 0));
        self.packets += packets;
    }

    /// the next packet, and the flow if it is the last of it
    fn take(&mut self, mss: u32, from: HostId) -> Option<(Data, Option<Flow>)> {
        let (flow, start, sent) = self.flows.front_mut()?;
        let (flow, start) = (*flow, *start);
        let left = flow.size - u64::from(*sent) * u64::from(mss);
        *sent += 1;
        self.packets -= 1;
        let last = left <= u64::from(mss);
        if last {
            self.flows.pop_front();
        }
        let piece = Data {
            from,
            to: flow.dst,
            flow: flow.id,
            packets: flow.packets(mss),
            size: flow.size,
            tag: flow.tag,
            start,
            payload: left.min(mss.into()) as u32,
        };
        Some((piece, last.then_some(flow)))
    }
}

/// the next that waits for `host`. nothing is kept for a host once nothing waits
fn take(
    own: &mut BTreeMap<HostId, Backlog>,
    host: HostId,
    mss: u32,
    from: HostId,
) -> Option<(Data, Option<Flow>)> {
    let backlog = own.get_mut(&host)?;
    let piece = backlog.take(mss, from);
    if backlog.packets == 0 {
        own.remove(&host);
    }
    piece
}

#[derive(Clone)]
struct Offer {
    from: Address,
    sends: u32,
    more: u32,
    room: u32,
    others: Arc<[(HostId, u32)]>,
}

/// the slot of an uplink
#[derive(Clone)]
struct Uplink {
    /// rack at the far end, and what may go to each of its hosts. false: all of it has gone
    peer: Option<SwitchId>,
    grants: Vec<Grant>,
    ready: bool,
    /// of the quota
    room: u32,
    /// no packet leaves after this
    until: Time,
    /// when the next may, and the time between two
    due: Time,
    pace: Duration,
    /// the host that comes next
    turn: usize,
    /// its timer is pending
    armed: bool,
}

impl Uplink {
    /// a packet may leave on it, now or later
    fn is_open(&self, now: Time) -> bool {
        self.ready && self.due.max(now) < self.until
    }
}

/// packets
#[derive(Clone)]
struct Grant {
    host: HostId,
    stored: u32,
    own: u32,
    /// for others, by this one
    others: Vec<(HostId, u32)>,
}

/// `capacity` split among `wants` so that none gets less than another unless it wants no more.
/// what does not divide goes to one at random and those after it
fn share(wants: &[u32], mut capacity: u32, random: &mut Random) -> Vec<u32> {
    let mut gets = vec![0; wants.len()];
    loop {
        let open = |(want, got): (&u32, &u32)| want > got;
        let count = wants.iter().zip(&gets).filter(|pair| open(*pair)).count() as u32;
        if count == 0 || capacity == 0 {
            return gets;
        }
        let each = (capacity / count).max(1);
        let first = random.below(wants.len() as u64) as usize;
        for at in (first..wants.len()).chain(0..first) {
            let more = each.min(wants[at] - gets[at]).min(capacity);
            gets[at] += more;
            capacity -= more;
        }
    }
}

impl Config {
    /// of a full packet at the speed of a host
    fn time(&self) -> Duration {
        self.line_rate.time((self.mss + self.header_size).into())
    }

    /// packets that each of `hosts` may send over an uplink until `until`
    fn quota(&self, now: Time, until: Time, hosts: u32) -> u32 {
        let left = until
            .as_ps()
            .saturating_sub(self.guard.as_ps() + now.as_ps());
        let quota = left / (self.time() * u64::from(hosts)).as_ps();
        quota.try_into().unwrap_or(u32::MAX)
    }
}

impl RotorLb {
    /// `circuits`: of the network it runs in, whose switches run `Direct`
    #[track_caller]
    pub fn new(config: Config, circuits: Arc<CircuitSchedule>, random: Random) -> RotorLb {
        check_sizes(config.mss, config.header_size);
        check_control("header_size", config.header_size);
        check_span("guard", config.guard);
        check_wait("answer_delay", config.answer_delay);
        check_class("class", config.class);
        check_class("control_class", config.control_class);
        RotorLb {
            config,
            circuits,
            random,
            own: BTreeMap::new(),
            near: Backlog::default(),
            stored: BTreeMap::new(),
            uplinks: Vec::new(),
            offers: BTreeMap::new(),
            incoming: BTreeMap::new(),
            busy: false,
            wake: None,
        }
    }

    /// packets that wait here: its own, and those it has stored
    pub fn waiting(&self) -> (usize, usize) {
        let own = self.own.values().map(|own| own.packets as usize).sum();
        (own, self.stored.values().map(VecDeque::len).sum())
    }

    /// there is something to send: every uplink is told of its next circuit
    fn arm(&mut self, nic: &mut impl Nic<RotorLb>) {
        let (rack, now) = (nic.address(0).switch(), nic.now());
        if self.uplinks.is_empty() {
            let closed = Uplink {
                peer: None,
                grants: Vec::new(),
                ready: false,
                room: 0,
                until: Time::ZERO,
                due: Time::ZERO,
                pace: Duration::ZERO,
                turn: 0,
                armed: false,
            };
            self.uplinks = vec![closed; self.circuits.uplinks(rack) as usize];
        }
        for (number, uplink) in (0..).zip(&mut self.uplinks) {
            if !std::mem::replace(&mut uplink.armed, true) {
                let mut circuit = self.circuits.circuit(rack, number, now);
                if circuit.from <= now {
                    circuit = self.circuits.next(rack, number, now);
                }
                nic.timer(circuit.from - now, Timer::Slot(number));
            }
        }
    }

    /// a circuit is there: how much goes to which host, and what is offered
    fn open(&mut self, number: u32, nic: &mut impl Nic<RotorLb>) {
        let (rack, now) = (nic.address(0).switch(), nic.now());
        let circuit = self.circuits.circuit(rack, number, now);
        let uplink = &mut self.uplinks[number as usize];
        (uplink.armed, uplink.peer) = (false, circuit.peer);
        uplink.grants.clear();
        uplink.ready = false;
        if self.own.is_empty() && self.stored.is_empty() {
            return;
        }
        self.arm(nic);
        let Some(peer) = circuit.peer else {
            return;
        };
        // what may still go over the other uplinks in the slots they are in
        let mut promised: BTreeMap<HostId, (u32, u32)> = BTreeMap::new();
        for uplink in self.uplinks.iter().filter(|uplink| uplink.is_open(now)) {
            for grant in &uplink.grants {
                let promised = promised.entry(grant.host).or_default();
                *promised = (promised.0 + grant.stored, promised.1 + grant.own);
            }
            for (host, packets) in uplink.grants.iter().flat_map(|grant| &grant.others) {
                promised.entry(*host).or_default().1 += packets;
            }
        }
        let promised = |host: &HostId| promised.get(host).copied().unwrap_or_default();
        let mates = nic.directory().hosts_at(rack).count() as u32;
        let hosts: Vec<HostId> = nic.directory().hosts_at(peer).collect();
        let quota = self.config.quota(now, circuit.until, mates);
        // what every host of that rack has room for, whatever the others here send
        let each = quota / (hosts.len() as u32).max(1);
        let stored = |host: &HostId| {
            let stored = self.stored.get(host).map_or(0, VecDeque::len) as u32;
            stored.saturating_sub(promised(host).0)
        };
        let own = |host: &HostId| {
            let own = self.own.get(host).map_or(0, |own| own.packets);
            own.saturating_sub(promised(host).1)
        };
        let stored: Vec<u32> = hosts.iter().map(|host| stored(host).min(each)).collect();
        let mut room = quota - stored.iter().sum::<u32>();
        let wants = hosts
            .iter()
            .zip(&stored)
            .map(|(host, stored)| own(host).min(each - stored));
        let gets = share(&wants.collect::<Vec<_>>(), room, &mut self.random);
        room -= gets.iter().sum::<u32>();
        let mut offers = Vec::new();
        if room > 0 {
            let racks = |host: &HostId| nic.directory().address(*host, 0).map(|at| at.switch());
            let others = self
                .own
                .iter()
                .filter(|(host, _)| racks(host) != Some(peer));
            let others: Vec<(HostId, u32)> = others.map(|(host, _)| (*host, own(host))).collect();
            let wants: Vec<u32> = others.iter().map(|(_, packets)| *packets).collect();
            let offered = match self.config.indirect {
                true => share(&wants, room, &mut self.random),
                false => vec![0; wants.len()],
            };
            let others = others
                .iter()
                .zip(offered)
                .filter(|(_, offered)| *offered > 0);
            let others: Arc<[_]> = others
                .map(|((host, _), offered)| (*host, offered))
                .collect();
            for ((host, stored), gets) in hosts.iter().zip(&stored).zip(&gets) {
                let more = own(host) - gets;
                if more > 0 || !others.is_empty() {
                    let offer = Header::Offer {
                        sends: stored + gets,
                        more,
                        room,
                        others: others.clone(),
                    };
                    offers.push((*host, offer));
                }
            }
        }
        let grants = hosts.iter().zip(stored).zip(gets);
        let uplink = &mut self.uplinks[number as usize];
        uplink.grants = grants
            .map(|((host, stored), own)| Grant {
                host: *host,
                stored,
                own,
                others: Vec::new(),
            })
            .collect();
        (uplink.room, uplink.due, uplink.ready) = (room, now, true);
        uplink.pace = self.config.time() * u64::from(mates);
        uplink.until = now + uplink.pace * u64::from(quota);
        // hosts of a rack begin with different ones
        let place = nic
            .directory()
            .hosts_at(rack)
            .position(|host| host == nic.host());
        uplink.turn = place.unwrap_or(0) % hosts.len().max(1);
        for (host, offer) in offers {
            self.control(host, number, offer, nic);
        }
        self.serve(nic);
    }

    fn control(&self, to: HostId, uplink: u32, segment: Header, nic: &mut impl Nic<RotorLb>) {
        let entries = match &segment {
            Header::Offer { others, .. } | Header::Accept { others, .. } => others.len(),
            Header::Data(_) => 0,
        };
        let dst = nic.directory().address(to, 0).expect("a host of that rack");
        let bytes = self.config.header_size + 4 * entries as u32;
        let packet = Packet {
            entropy: uplink,
            class: self.config.control_class,
            ..Packet::new(dst, nic.address(0), bytes, segment)
        };
        nic.send(0, packet);
    }

    /// the uplink that has a circuit to `rack`
    fn uplink_to(&self, rack: SwitchId, nic: &impl Nic<RotorLb>) -> Option<u32> {
        let (here, now) = (nic.address(0).switch(), nic.now());
        (0..self.circuits.uplinks(here)).find(|uplink| {
            let circuit = self.circuits.circuit(here, *uplink, now);
            circuit.peer == Some(rack) && circuit.from <= now
        })
    }

    /// answers the offers of the hosts of `rack`
    fn decide(&mut self, rack: SwitchId, nic: &mut impl Nic<RotorLb>) {
        let offers = self.offers.remove(&rack).unwrap_or_default();
        let Some(uplink) = self.uplink_to(rack, nic) else {
            return;
        };
        let (here, now) = (nic.address(0).switch(), nic.now());
        let circuit = self.circuits.circuit(here, uplink, now);
        let hosts = nic.directory().hosts_at(rack).count() as u32;
        let mates = nic.directory().hosts_at(here).count() as u32;
        let quota = self.config.quota(circuit.from, circuit.until, hosts);
        let each = quota / mates.max(1);
        // a host that offers nothing is taken to send nothing. what comes too much waits at the
        // switch of the rack
        let sent: u32 = offers.iter().map(|offer| offer.sends).sum();
        let mut room = quota.saturating_sub(sent);
        let wants: Vec<u32> = offers
            .iter()
            .map(|offer| offer.more.min(offer.room))
            .collect();
        let more = share(&wants, room, &mut self.random);
        room -= more.iter().sum::<u32>();
        // of each host of other racks as much as leaves with one more circuit to it
        let mut free = BTreeMap::new();
        for (host, _) in offers.iter().flat_map(|offer| offer.others.iter()) {
            free.entry(*host).or_insert_with(|| {
                let own = self.own.get(host).map_or(0, |own| own.packets);
                let stored = self.stored.get(host).map_or(0, VecDeque::len) as u32;
                (2 * each).saturating_sub(own + stored)
            });
        }
        let mut accepted: Vec<Vec<(HostId, u32)>> = vec![Vec::new(); offers.len()];
        let wants: Vec<(usize, HostId, u32)> = (offers.iter().enumerate())
            .flat_map(|(at, offer)| {
                offer
                    .others
                    .iter()
                    .map(move |(host, packets)| (at, *host, *packets))
            })
            .collect();
        let mut left: Vec<u32> = wants.iter().map(|(.., packets)| *packets).collect();
        let mut gets = vec![0; wants.len()];
        loop {
            let open: Vec<u32> = (wants.iter().zip(&left))
                .map(|((_, host, _), left)| (*left).min(free[host]))
                .collect();
            let mut any = false;
            for (at, part) in share(&open, room, &mut self.random).into_iter().enumerate() {
                let free = free.get_mut(&wants[at].1).expect("offered");
                let part = part.min(*free);
                *free -= part;
                room -= part;
                left[at] -= part;
                gets[at] += part;
                any |= part > 0;
            }
            if !any {
                break;
            }
        }
        for ((at, host, _), gets) in wants.iter().zip(gets) {
            if gets > 0 {
                accepted[*at].push((*host, gets));
            }
        }
        for ((offer, more), others) in offers.iter().zip(more).zip(accepted) {
            if let Some(host) = nic.directory().host(offer.from)
                && (more > 0 || !others.is_empty())
            {
                let others = others.into();
                self.control(host, uplink, Header::Accept { more, others }, nic);
            }
        }
    }

    /// `src` takes more in this slot
    fn accepted(
        &mut self,
        src: Address,
        (more, others): (u32, &[(HostId, u32)]),
        nic: &mut impl Nic<RotorLb>,
    ) {
        let (uplink, host) = (self.uplink_to(src.switch(), nic), nic.directory().host(src));
        let Some((uplink, host)) = uplink.zip(host) else {
            return;
        };
        let uplink = &mut self.uplinks[uplink as usize];
        if uplink.peer != Some(src.switch()) {
            return;
        }
        let Some(grant) = uplink.grants.iter_mut().find(|grant| grant.host == host) else {
            return;
        };
        let more = more.min(uplink.room);
        uplink.ready = true;
        grant.own += more;
        uplink.room -= more;
        for (to, packets) in others {
            let packets = (*packets).min(uplink.room);
            if packets > 0 {
                grant.others.push((*to, packets));
                uplink.room -= packets;
            }
        }
        self.serve(nic);
    }

    /// the next packet for one of the uplink's hosts and that host, and the flow if it is its
    /// last
    fn next(&mut self, number: usize, from: HostId) -> Option<(HostId, Data, Option<Flow>)> {
        let (own, mss) = (&mut self.own, self.config.mss);
        let uplink = &mut self.uplinks[number];
        let hosts = uplink.grants.len();
        for step in 0..hosts {
            let at = (uplink.turn + step) % hosts;
            let grant = &mut uplink.grants[at];
            let mut piece = None;
            if grant.stored > 0
                && let Some(queue) = self.stored.get_mut(&grant.host)
            {
                piece = queue.pop_front().map(|piece| (piece, None));
                if queue.is_empty() {
                    self.stored.remove(&grant.host);
                }
            }
            grant.stored = piece.map_or(0, |_| grant.stored - 1);
            if piece.is_none() && grant.own > 0 {
                piece = take(own, grant.host, mss, from);
                grant.own = piece.map_or(0, |_| grant.own - 1);
            }
            while piece.is_none()
                && let Some((to, packets)) = grant.others.last_mut()
            {
                piece = take(own, *to, mss, from);
                *packets = piece.map_or(0, |_| *packets - 1);
                if *packets == 0 {
                    grant.others.pop();
                }
            }
            if let Some((piece, ended)) = piece {
                uplink.turn = (at + 1) % hosts;
                return Some((grant.host, piece, ended));
            }
        }
        uplink.ready = false;
        None
    }

    /// gives the port the next packet that is due, or one for its own rack, or waits for the
    /// first that will be due
    fn serve(&mut self, nic: &mut impl Nic<RotorLb>) {
        if self.busy {
            return;
        }
        let (now, here) = (nic.now(), nic.host());
        loop {
            let open = (0..).zip(&self.uplinks);
            let open = open.filter(|(_, uplink)| uplink.is_open(now));
            let first = open.map(|(number, uplink)| (uplink.due, number)).min();
            if let Some((due, number)) = first.filter(|(due, _)| *due <= now) {
                let Some((host, piece, ended)) = self.next(number, here) else {
                    continue;
                };
                // time lost is not made up, as the hosts of a rack together are as fast as the
                // uplink
                let uplink = &mut self.uplinks[number];
                uplink.due = (due + uplink.pace).max(now);
                return self.send(host, number as u32, (piece, ended), nic);
            }
            if let Some(piece) = self.near.take(self.config.mss, here) {
                return self.send(piece.0.to, 0, piece, nic);
            }
            if let Some((due, _)) = first
                && self.wake.is_none_or(|wake| wake > due || wake <= now)
            {
                self.wake = Some(due);
                nic.timer(due - now, Timer::Pace);
            }
            return;
        }
    }

    /// `piece` to `host`, which may store it, and the flow if it is its last
    fn send(
        &mut self,
        host: HostId,
        uplink: u32,
        (piece, ended): (Data, Option<Flow>),
        nic: &mut impl Nic<RotorLb>,
    ) {
        let dst = nic.directory().address(host, 0).expect("a host it knows");
        let bytes = self.config.header_size + piece.payload;
        let packet = Packet {
            entropy: uplink,
            class: self.config.class,
            ..Packet::new(dst, nic.address(0), bytes, Header::Data(piece))
        };
        nic.send(0, packet);
        self.busy = true;
        nic.notify_idle(0);
        if let Some(flow) = ended {
            nic.sent(flow);
        }
    }

    fn on_data(&mut self, piece: Data, nic: &mut impl Nic<RotorLb>) {
        let Data {
            from,
            to,
            flow,
            packets,
            size,
            tag,
            start,
            ..
        } = piece;
        if to != nic.host() {
            self.stored.entry(to).or_default().push_back(piece);
            return self.arm(nic);
        }
        let came = self.incoming.entry((from, flow)).or_insert(0);
        *came += 1;
        if *came == packets {
            self.incoming.remove(&(from, flow));
            let done = Completion {
                flow,
                src: from,
                size,
                fct: nic.now().since(start),
            };
            nic.record(|| done);
            nic.received(ReceivedFlow::new(from, flow, tag));
        }
    }
}

impl Transport for RotorLb {
    type Header = Header;
    type Timer = Timer;
    type Record = Completion;

    const HANDLES_INIT: bool = false;

    fn start<N: Nic<RotorLb>>(&mut self, flow: Flow, nic: &mut N) {
        let dst = resolve(nic, 0, flow.dst);
        let packets = flow.packets(self.config.mss);
        if dst.switch() == nic.address(0).switch() {
            self.near.add(flow, nic.now(), packets);
            return self.serve(nic);
        }
        let own = self.own.entry(flow.dst).or_default();
        own.add(flow, nic.now(), packets);
        self.arm(nic);
    }

    fn receive<N: Nic<RotorLb>>(&mut self, _: u32, packet: Packet<Header>, nic: &mut N) {
        let from = packet.src;
        match packet.header {
            Header::Data(piece) => self.on_data(piece, nic),
            Header::Offer {
                sends,
                more,
                room,
                others,
            } => {
                let offers = self.offers.entry(from.switch()).or_default();
                offers.push(Offer {
                    from,
                    sends,
                    more,
                    room,
                    others,
                });
                if offers.len() == 1 {
                    nic.timer(self.config.answer_delay, Timer::Decide(from.switch()));
                }
            }
            Header::Accept { more, others } => self.accepted(from, (more, &others), nic),
        }
    }

    fn timer<N: Nic<RotorLb>>(&mut self, timer: Timer, nic: &mut N) {
        match timer {
            Timer::Slot(uplink) => self.open(uplink, nic),
            Timer::Decide(rack) => self.decide(rack, nic),
            Timer::Pace => self.serve(nic),
        }
    }

    fn port_idle<N: Nic<RotorLb>>(&mut self, _: u32, nic: &mut N) {
        self.busy = false;
        self.serve(nic);
    }
}

/// what the switch of a rack does for RotorLB: a packet for another rack takes the uplink that
/// its entropy value names
#[derive(Clone, Default, Debug)]
pub struct Direct(pub Arc<CircuitSchedule>);

impl<H> Program<H> for Direct {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = ();

    const EVENTS: Events = Events::NONE.ingress();
    const DUPLICATES_PACKETS: bool = false;

    fn ingress<X: Asic<H, Self>>(&mut self, _: u32, packet: Descriptor, asic: &mut X) {
        let (here, dst) = (asic.switch(), packet.dst());
        let port = match dst.switch() == here {
            true => dst.port(),
            false => self.0.circuit(here, packet.entropy(), asic.now()).port,
        };
        asic.send(port, packet);
    }
}
