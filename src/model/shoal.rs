//! Shoal (Shrivastav et al., NSDI 2019), as its authors simulate it. circuit switches without
//! buffers join the nodes of a rack by one schedule, whatever the traffic: a node can send a cell
//! to another one in each slot, and to every other once in an epoch. it sends the cells of a flow
//! by all nodes in turn, and each sends them on to their destination. so traffic that is not
//! balanced becomes so, over two hops.
//! a node has a queue for every other one. a cell tells its receiver how much waits where the last
//! two cells from there went. a flow has one cell at most on its way by each node, and the next one
//! goes there once it finds no more before it there than here. so few cells wait anywhere.
//! a host is a node, and a switch that cuts through at once stands for the circuits.
//! simplified: a node with nothing to say leaves its slot empty, where the paper has an empty cell.
//! all nodes have one clock, and nothing is sent again

use super::app::ReceivedFlow;
use super::checks::{check_control, check_cycle, check_less, check_range, check_wait};
use super::directory::HostId;
use super::host::{Flow, Nic, Transport};
use super::network::{Network, NetworkError};
use super::packet::Packet;
use super::port::{Link, Queue};
use super::port_set::PortSet;
use crate::kernel::{Duration, Time};
use std::collections::{BTreeMap, VecDeque};

/// `presets::shoal_2019` has that of the paper's simulations
#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub nodes: u32,
    /// from one circuit of a node to the next
    pub slot: Duration,
    /// a cell leaves this long after the start of its slot: the circuits have changed by then
    pub guard: Duration,
    /// bytes of a cell, and those of them that are its header
    pub cell_size: u32,
    pub header_size: u32,
    /// a flow puts a cell in a queue of `2^n` cells only once it is `n` times this old. none: at
    /// once
    pub slow_start: Option<Duration>,
}

impl Config {
    /// every node has had a circuit to every other one
    pub fn epoch(&self) -> Duration {
        self.slot * u64::from(self.nodes - 1)
    }

    #[track_caller]
    fn check(&self) {
        check_range("nodes", self.nodes, 2..=u32::MAX);
        check_cycle(("nodes", self.nodes), ("slot", self.slot));
        check_less(("guard", self.guard), ("slot", self.slot));
        check_control("cell_size", self.cell_size);
        check_less(
            ("header_size", self.header_size),
            ("cell_size", self.cell_size),
        );
        if let Some(time) = self.slow_start {
            check_wait("slow_start", time);
        }
    }

    /// the slot of an epoch in which `from` can send to `to`
    #[inline(always)]
    fn offset(&self, from: HostId, to: HostId) -> u32 {
        if to.0 > from.0 {
            to.0 - from.0 - 1
        } else {
            to.0 + self.nodes - from.0 - 1
        }
    }

    fn cells(&self, bytes: u64) -> u64 {
        bytes.div_ceil((self.cell_size - self.header_size).into())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Header {
    /// that it is sent in
    epoch: u32,
    /// cells that wait where the last two cells from its receiver went, the older one first
    queued: [u16; 2],
    cell: Option<Cell>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Cell {
    src: HostId,
    dst: HostId,
    /// `Flow::id`, `Flow::size` and `Flow::tag`
    flow: u32,
    size: u64,
    tag: u64,
    start: Time,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Timer {
    /// the circuits of a slot are there
    Slot,
}

/// written by a receiver when every cell of a flow has arrived
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub struct Completion {
    pub flow: u32,
    pub src: HostId,
    pub size: u64,
    /// flow completion time: from `Transport::start` at the sender to the last arrival
    pub fct: Duration,
}

/// Shoal at one node
#[derive(Clone)]
pub struct Shoal {
    config: Config,
    peers: Vec<Peer>,
    /// flows that have cells left to queue, in the order in which their destinations came up
    streams: Vec<Stream>,
    /// `Stream::due` of other destinations. without one all are 0
    idle: BTreeMap<HostId, Box<[u32]>>,
    /// those of `idle` by age
    retired: VecDeque<HostId>,
    /// offsets of slots in which a cell leaves, or a node is told of queues, even if no flow has
    /// cells left
    busy: PortSet,
    /// the slot in which it acts next
    next: Option<Slot>,
    /// that is the next one of all
    every: bool,
    /// cells in all queues
    waiting: u64,
    /// by `Flow::id`: flows from here, and how many of their cells have not left
    leaving: BTreeMap<u32, (Flow, u64)>,
    /// cells that have come, of flows that are not complete
    incoming: BTreeMap<(HostId, u32), u64>,
    longest: u32,
    most: u64,
}

/// another node
#[derive(Clone, Default)]
struct Peer {
    /// what waits for the circuit to it
    queue: VecDeque<Cell>,
    /// the destination of the one cell there that is from here, if there is one
    own: Option<HostId>,
    /// place in `Shoal::streams` of the one that is asked first for such a cell
    turn: usize,
    /// streams that had to leave their turn to another, in this epoch
    ready: (u32, u32),
    /// cells from here that went to it: in which epoch, and their destination. it speaks of the
    /// last two before its own slot, which can be the one in which another has just left
    sent: [Option<(u32, HostId)>; 3],
    /// the same of the last two that came from it
    heard: [Option<(u32, HostId)>; 2],
    /// what it said in epochs before this one is dealt with
    reported: u32,
}

/// flows to one destination. they take turns
#[derive(Clone)]
struct Stream {
    dst: HostId,
    flows: VecDeque<Sending>,
    start: Time,
    /// by node: a cell may go there by an epoch and so many cells waiting here for it that
    /// together are not less than this
    due: Box<[u32]>,
}

#[derive(Clone)]
struct Sending {
    flow: Flow,
    start: Time,
    /// not queued yet
    cells: u64,
}

/// when a cell leaves in it, its epoch and its offset there
type Slot = (Time, u32, u32);

/// of a run. sums of an epoch and the length of a queue fit in 32 bits
const EPOCHS: u32 = 1 << 31;

/// a cell is on its way by this node
const BLOCKED: u32 = u32::MAX;

/// the epoch of the last slot at `offset` that is before the one at `then` in `epoch`
fn before(offset: u32, then: u32, epoch: u32) -> Option<u32> {
    if offset < then {
        Some(epoch)
    } else {
        epoch.checked_sub(1)
    }
}

impl Shoal {
    #[track_caller]
    pub fn new(config: Config) -> Shoal {
        config.check();
        Shoal {
            config,
            peers: vec![Peer::default(); config.nodes as usize],
            streams: Vec::new(),
            idle: BTreeMap::new(),
            retired: VecDeque::new(),
            busy: PortSet::new(config.nodes as usize),
            next: None,
            every: false,
            waiting: 0,
            leaving: BTreeMap::new(),
            incoming: BTreeMap::new(),
            longest: 0,
            most: 0,
        }
    }

    /// nodes, and the circuits between them. `link`: from a node to the circuit switches
    #[track_caller]
    pub fn network(config: Config, link: Link, seed: u64) -> Result<Network<Shoal>, NetworkError> {
        config.check();
        let (slot, guard, takes) = (config.slot, config.guard, link.interval(config.cell_size));
        assert!(
            guard + takes <= slot,
            "slot is {slot} with a guard of {guard}, and a cell takes {takes}"
        );
        let mut network = Network::new(seed);
        network.cut_through(0);
        network.min_packet(config.cell_size);
        let fabric = network.switch(Duration::ZERO);
        // circuits have no buffer. a cell that comes as the one before it ends finds that there
        let down = [Queue::new(2 * u64::from(config.cell_size))];
        let up = [Queue::new(u64::MAX)];
        for _ in 0..config.nodes {
            network.host(fabric, link, (&down, &up), Shoal::new(config), ())?;
        }
        Ok(network)
    }

    /// the most cells that one queue had as its circuit was there
    pub fn max_queue_length(&self) -> u32 {
        self.longest
    }

    /// the most cells that waited here at one time
    pub fn max_queued(&self) -> u64 {
        self.most
    }

    /// there is something to do that was not there
    fn wake<N: Nic<Shoal>>(&mut self, nic: &mut N) {
        // with flows it acts in every slot
        if self.next.is_some() && !self.streams.is_empty() && self.every {
            return;
        }
        let Config { slot, guard, .. } = self.config;
        let (now, slot, guard) = (nic.now().as_ps(), slot.as_ps(), guard.as_ps());
        let epoch = u64::from(self.config.nodes - 1);
        let first = (now + slot - guard) / slot;
        let at = Time::from_ps(first * slot + guard);
        let number = (first / epoch).min(EPOCHS.into()) as u32;
        self.act((at, number, (first % epoch) as u32), nic);
    }

    /// acts next in the slot `first` or the first one after it in which there is something to do,
    /// if not before
    fn act<N: Nic<Shoal>>(&mut self, first: Slot, nic: &mut N) {
        let (at, epoch, to) = first;
        assert!(epoch < EPOCHS, "a run of Shoal has 2^31 epochs at most");
        self.every = !self.streams.is_empty();
        let next = if self.every {
            first
        } else {
            let slots = self.config.nodes - 1;
            let Some(busy) = self.busy.next(to) else {
                return;
            };
            let wraps = busy < to;
            let ahead = busy + if wraps { slots } else { 0 } - to;
            let at = at + self.config.slot * u64::from(ahead);
            (at, epoch + u32::from(wraps), busy)
        };
        if self.next.is_none_or(|(at, ..)| next.0 < at) {
            self.next = Some(next);
            nic.timer(next.0 - nic.now(), Timer::Slot);
        }
    }

    fn due(&mut self, by: HostId, dst: HostId, due: u32) {
        let by = by.0 as usize;
        if let Some(stream) = self.streams.iter_mut().find(|stream| stream.dst == dst) {
            stream.due[by] = due;
        } else if let Some(all) = self.idle.get_mut(&dst) {
            all[by] = due;
        } else if due > 0 {
            let all = vec![0; self.config.nodes as usize];
            let all = self.idle.entry(dst).or_insert(all.into());
            all[by] = due;
            self.retired.push_back(dst);
        }
    }

    /// `peer` says in `epoch` how long the queues are. it said nothing in epochs before that of
    /// which nothing is known: then they were empty
    fn learn(&mut self, here: HostId, peer: HostId, epoch: u32, queued: [u32; 2]) {
        let (to, from) = (
            self.config.offset(here, peer),
            self.config.offset(peer, here),
        );
        let Peer {
            sent,
            own,
            reported,
            ..
        } = self.peers[peer.0 as usize];
        for (left, dst) in sent.into_iter().flatten() {
            // it speaks of a cell twice
            let first = if from > to { left } else { left + 1 };
            for (again, said) in [(1, first), (0, first + 1)] {
                if said < reported || said > epoch || own == Some(dst) {
                    continue;
                }
                let length = if said == epoch { queued[again] } else { 0 };
                let due = match length {
                    0 => 0,
                    _ => {
                        let next = if to > from { said } else { said + 1 };
                        let same = sent.contains(&Some((said, dst)));
                        let on = self.config.offset(peer, dst);
                        next + length - u32::from(drains((from, to, on), same))
                    }
                };
                self.due(peer, dst, due);
            }
        }
        self.peers[peer.0 as usize].reported = epoch + 1;
    }

    /// of the streams that may send a cell by `peer`, the next one puts it in the queue
    fn queue(&mut self, here: HostId, peer: HostId, epoch: u32, now: Time) {
        let (slow_start, nodes) = (self.config.slow_start, self.config.nodes);
        let by = peer.0 as usize;
        let node = &mut self.peers[by];
        let length = node.queue.len() as u32;
        let count = self.streams.len();
        let first = if node.turn < count { node.turn } else { 0 };
        let (mut ready, mut chosen) = (0, None);
        for place in (first..count).chain(0..first) {
            let stream = &self.streams[place];
            if length + epoch < stream.due[by] {
                continue;
            }
            let open = slow_start.is_none_or(|interval| {
                let age = (now - stream.start).as_ps() / interval.as_ps();
                age >= u64::from(nodes.ilog2()) || length <= 1 << age
            });
            if open && chosen.is_none() && node.own.is_none() {
                chosen = Some(place);
            } else {
                ready += 1;
            }
        }
        node.ready = (epoch, ready);
        let Some(place) = chosen else {
            return;
        };
        node.turn = (place + 1) % count;
        let stream = &mut self.streams[place];
        stream.due[by] = BLOCKED;
        let mut sending = stream.flows.pop_front().expect("has cells");
        let Flow { id, size, tag, .. } = sending.flow;
        node.queue.push_back(Cell {
            src: here,
            dst: stream.dst,
            flow: id,
            size,
            tag,
            start: sending.start,
        });
        node.own = Some(stream.dst);
        self.waiting += 1;
        sending.cells -= 1;
        if sending.cells > 0 {
            stream.flows.push_back(sending);
        }
        if stream.flows.is_empty() {
            let stream = self.streams.remove(place);
            self.idle.insert(stream.dst, stream.due);
            self.retired.push_back(stream.dst);
            self.forget(epoch);
        }
    }

    /// what is known of a destination that had no flow for long is as good as nothing
    fn forget(&mut self, epoch: u32) {
        for _ in 0..2 {
            let Some(dst) = self.retired.pop_front() else {
                return;
            };
            let Some(due) = self.idle.get(&dst) else {
                continue;
            };
            if due.iter().all(|due| *due <= epoch) {
                self.idle.remove(&dst);
            } else {
                self.retired.push_back(dst);
            }
        }
    }

    /// cells that wait where the last two cells from `peer` went, for the slot at `to` in `epoch`
    fn lengths(&self, here: HostId, peer: HostId, epoch: u32) -> [u32; 2] {
        let to = self.config.offset(here, peer);
        let last = before(self.config.offset(peer, here), to, epoch);
        let length = |came: Option<u32>| {
            let heard = self.peers[peer.0 as usize].heard.iter().flatten();
            let cell = heard.copied().find(|(at, _)| Some(*at) == came);
            let Some((_, dst)) = cell.filter(|(_, dst)| *dst != here) else {
                return 0;
            };
            let node = &self.peers[dst.0 as usize];
            let seen = match self.config.offset(here, dst) <= to {
                true => Some(epoch),
                false => epoch.checked_sub(1),
            };
            let (at, ready) = node.ready;
            node.queue.len() as u32 + if Some(at) == seen { ready } else { 0 }
        };
        [
            length(last.and_then(|last| last.checked_sub(1))),
            length(last),
        ]
    }
}

/// whether the queue that a cell went to sends one before this node can send there again: by the
/// offsets of the slot in which its length was told, of that to there, and of that from there on.
/// `same`: one for the same destination left in that very slot
fn drains((told, to, on): (u32, u32, u32), same: bool) -> bool {
    let again = told < on && on <= to || on < to && to < told || to < told && told < on;
    again || to == told && on != to && !same
}

impl Transport for Shoal {
    type Header = Header;
    type Timer = Timer;
    type Record = Completion;

    const HANDLES_INIT: bool = false;

    fn start<N: Nic<Shoal>>(&mut self, flow: Flow, nic: &mut N) {
        let cells = self.config.cells(flow.size);
        self.leaving.insert(flow.id, (flow, cells));
        let sending = Sending {
            flow,
            start: nic.now(),
            cells,
        };
        let place = (self.streams.iter()).position(|stream| stream.dst == flow.dst);
        let place = place.unwrap_or_else(|| {
            let due = self.idle.remove(&flow.dst);
            self.streams.push(Stream {
                dst: flow.dst,
                flows: VecDeque::new(),
                start: nic.now(),
                due: due.unwrap_or_else(|| vec![0; self.config.nodes as usize].into()),
            });
            self.streams.len() - 1
        });
        self.streams[place].flows.push_back(sending);
        self.wake(nic);
    }

    fn receive<N: Nic<Shoal>>(&mut self, _: u32, packet: Packet<Header>, nic: &mut N) {
        let here = nic.host();
        let Some(peer) = nic.directory().host(packet.src) else {
            return;
        };
        let Header {
            epoch,
            queued,
            cell,
        } = packet.header;
        self.learn(here, peer, epoch, queued.map(u32::from));
        let Some(cell) = cell else {
            return;
        };
        let heard = &mut self.peers[peer.0 as usize].heard;
        *heard = [heard[1], Some((epoch, cell.dst))];
        if cell.dst != here {
            self.peers[cell.dst.0 as usize].queue.push_back(cell);
            self.waiting += 1;
            self.most = self.most.max(self.waiting);
            self.busy.insert(self.config.offset(here, cell.dst));
            self.busy.insert(self.config.offset(here, peer));
            return self.wake(nic);
        }
        let key = (cell.src, cell.flow);
        let come = self.incoming.get(&key).unwrap_or(&0) + 1;
        if come < self.config.cells(cell.size) {
            self.incoming.insert(key, come);
            return;
        }
        self.incoming.remove(&key);
        let fct = nic.now().since(cell.start);
        nic.record(|| Completion {
            flow: cell.flow,
            src: cell.src,
            size: cell.size,
            fct,
        });
        nic.received(ReceivedFlow::new(cell.src, cell.flow, cell.tag));
    }

    fn timer<N: Nic<Shoal>>(&mut self, _: Timer, nic: &mut N) {
        let (here, now) = (nic.host(), nic.now());
        // it may have acted since, or will before
        let Some((_, epoch, to)) = self.next.take_if(|(at, ..)| *at == now) else {
            return;
        };
        let peer = HostId((here.0 + to + 1) % self.config.nodes);
        let by = peer.0 as usize;
        self.longest = self.longest.max(self.peers[by].queue.len() as u32);
        // of a slot without a cell
        let last = before(self.config.offset(peer, here), to, epoch);
        if let Some(last) = last.filter(|last| self.peers[by].reported <= *last) {
            self.learn(here, peer, last, [0, 0]);
        }
        self.queue(here, peer, epoch, now);
        let node = &mut self.peers[by];
        let cell = node.queue.pop_front();
        // it is told of a cell twice
        let more = node.heard[1].is_some_and(|(at, _)| Some(at) == last);
        self.busy.set(to, more || !node.queue.is_empty());
        if let Some(cell) = cell {
            self.waiting -= 1;
            if cell.src == here {
                node.own = None;
                node.sent = [node.sent[1], node.sent[2], Some((epoch, cell.dst))];
                let (flow, left) = self.leaving.get_mut(&cell.flow).expect("has cells");
                *left -= 1;
                if *left == 0 {
                    nic.sent(*flow);
                    self.leaving.remove(&cell.flow);
                }
            }
        }
        let queued = (self.lengths(here, peer, epoch)).map(|length| length as u16);
        if cell.is_some() || queued != [0, 0] {
            let dst = nic.remote_address(0, peer).expect("a node of the rack");
            let header = Header {
                epoch,
                queued,
                cell,
            };
            nic.send(
                0,
                Packet::new(dst, nic.address(0), self.config.cell_size, header),
            );
        }
        let after = match to + 2 < self.config.nodes {
            true => (epoch, to + 1),
            false => (epoch + 1, 0),
        };
        self.act((now + self.config.slot, after.0, after.1), nic);
    }
}
