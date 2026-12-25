//! a part of a parallel run. no queue orders its events: each node keeps its own. what
//! comes on an edge comes in the order sent, which is the order of arrival, so an edge is
//! a line of messages, and a node's timers and input events are a heap of its own.
//!
//! a node runs as far as the rest of the part allows. nothing reaches it sooner than the
//! earliest moment a neighbour may still send, plus the least delay of the edge between
//! them. up to there it has every event it will get, and handles them in a row

use super::checksum::Checksums;
use super::error::{Rule, Violation};
use super::inputs::Sealed;
use super::node::{Node, NodeId, Outbox, Outgoing, Source};
use super::queue::{Key, by_bytes};
use super::time::{Duration, Time};
use std::cmp::Ordering;
use std::collections::{BinaryHeap, VecDeque};
use std::mem;

/// the nodes of one part of a run, in order of their ids
pub(super) struct Part<N: Node> {
    pub(super) nodes: Vec<N>,
    pub(super) ids: Vec<u32>,
    part: u32,
    /// per incoming edge, what is on its way: arrival and message. those of node `n`
    /// are `lines[into[n]..into[n + 1]]`, in the order of their ranks
    lines: Vec<VecDeque<(u64, N::Message)>>,
    into: Vec<u32>,
    /// per node: its timers and its input events
    own: Vec<BinaryHeap<Own>>,
    /// their messages, by `Own::held`, and the places free for more. apart, so that the
    /// heaps move 24 bytes where a message is three times that
    held: Vec<Option<N::Message>>,
    free: Vec<u32>,
    /// per node: timers set so far
    timers: Vec<u64>,
    /// outgoing edges of node `n`: `out[from[n]..from[n + 1]]`
    out: Vec<Out>,
    from: Vec<u32>,
    /// per incoming edge from a node of this part: that node and the least delay. those
    /// of node `n` are `near[nearby[n]..nearby[n + 1]]`
    near: Vec<(u32, u64)>,
    nearby: Vec<u32>,
    /// per node: every event before this time is delivered, and no other will come
    clock: Vec<u64>,
    /// per node: time of its next event
    next: Vec<Option<u64>>,
    /// arrivals a node is about to take: time, and which of its lines. and room to put
    /// many in order
    due: Vec<(u64, usize)>,
    room: Vec<(u64, usize)>,
    outbox: Outbox<N::Message, N::Record>,
    records: Vec<(u64, u32, N::Record)>,
    pub(super) checksums: Option<Checksums>,
    /// sent to nodes of other parts and not yet handed over: part, key, message
    pub(super) away: Vec<(u32, Key, N::Message)>,
    pub(super) now: u64,
    pub(super) delivered: u64,
}

/// a timer or an input event of a node. least first: time, then input before timer, then
/// the order set
struct Own {
    time: u64,
    rank: u32,
    seq: u64,
    held: u32,
}

struct Out {
    /// part of the node at the far end, its place there, and the edge's line there
    part: u32,
    to: u32,
    line: u32,
    rank: u32,
    minimum: u64,
    /// arrival of the last send
    last: u64,
}

impl Own {
    fn key(&self) -> (u64, u32, u64) {
        (self.time, self.rank, self.seq)
    }
}

impl PartialEq for Own {
    fn eq(&self, other: &Own) -> bool {
        self.key() == other.key()
    }
}

impl Eq for Own {}

impl PartialOrd for Own {
    fn partial_cmp(&self, other: &Own) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Own {
    /// the heap gives its greatest: the least key
    fn cmp(&self, other: &Own) -> Ordering {
        other.key().cmp(&self.key())
    }
}

impl<N: Node> Part<N> {
    /// one per part. `part_of[n]`: the part of node `n`
    pub(super) fn split(
        sealed: Sealed<N>,
        part_of: &[u32],
        parts: usize,
        checksum: bool,
    ) -> Vec<Part<N>> {
        let mut made: Vec<Part<N>> = (0..parts as u32)
            .map(|part| Part {
                nodes: Vec::new(),
                ids: Vec::new(),
                part,
                lines: Vec::new(),
                into: vec![0],
                own: Vec::new(),
                held: Vec::new(),
                free: Vec::new(),
                timers: Vec::new(),
                out: Vec::new(),
                from: vec![0],
                near: Vec::new(),
                nearby: vec![0],
                clock: Vec::new(),
                next: Vec::new(),
                due: Vec::new(),
                room: Vec::new(),
                outbox: Outbox::new(),
                records: Vec::new(),
                checksums: None,
                away: Vec::new(),
                now: 0,
                delivered: 0,
            })
            .collect();
        let count = sealed.nodes.len();
        let mut fan_in = vec![0u32; count];
        let mut near: Vec<Vec<(u32, u64)>> = vec![Vec::new(); count];
        let mut place = vec![0u32; count];
        for (id, part) in part_of.iter().enumerate() {
            let part = &mut made[*part as usize];
            place[id] = part.ids.len() as u32;
            part.ids.push(id as u32);
        }
        for from in 0..count {
            let edges = sealed.first[from] as usize..sealed.first[from + 1] as usize;
            for edge in &sealed.edges[edges] {
                fan_in[edge.to as usize] += 1;
                if part_of[from] == part_of[edge.to as usize] {
                    near[edge.to as usize].push((place[from], edge.minimum));
                }
            }
        }
        // where the lines of each node start in its part
        let mut start = vec![0u32; count];
        for (id, part) in part_of.iter().enumerate() {
            let part = &mut made[*part as usize];
            start[id] = part.lines.len() as u32;
            let lines = (0..fan_in[id]).map(|_| VecDeque::new());
            part.lines.extend(lines);
            part.into.push(part.lines.len() as u32);
            part.near.append(&mut near[id]);
            part.nearby.push(part.near.len() as u32);
        }
        let mut edges = sealed.edges.into_iter();
        for (id, node) in sealed.nodes.into_iter().enumerate() {
            let part = &mut made[part_of[id] as usize];
            part.nodes.push(node);
            part.own.push(BinaryHeap::new());
            part.timers.push(0);
            part.clock.push(0);
            part.next.push(None);
            let out = sealed.first[id + 1] - sealed.first[id];
            part.out
                .extend(edges.by_ref().take(out as usize).map(|edge| Out {
                    part: part_of[edge.to as usize],
                    to: place[edge.to as usize],
                    line: start[edge.to as usize] + edge.rank - Source::EDGES,
                    rank: edge.rank,
                    minimum: edge.minimum,
                    last: 0,
                }));
            part.from.push(part.out.len() as u32);
        }
        for ((time, node, message), seq) in sealed.events.into_iter().zip(0..) {
            let (part, node) = (
                &mut made[part_of[node as usize] as usize],
                place[node as usize],
            );
            part.keep(node as usize, (time, Source::INPUT, seq), message);
            part.next[node as usize] = sooner(part.next[node as usize], time);
        }
        for part in &mut made {
            part.checksums = checksum.then(|| Checksums::new(part.nodes.len()));
        }
        made
    }

    /// delivers every event up to and including `limit`. `record`: key of the event, node,
    /// record, in the order of a sequential run
    pub(super) fn advance(
        &mut self,
        limit: u64,
        recording: bool,
        mut record: impl FnMut(Key, NodeId, N::Record),
    ) -> Result<(), Violation> {
        self.outbox.recording = recording;
        let (mut limit, mut stop, mut stopped) = (limit, None::<Violation>, Vec::new());
        loop {
            // a node that broke a rule runs no more
            let running = (0..self.nodes.len()).filter(|node| !stopped.contains(node));
            let floor = running.filter_map(|node| self.next[node]).min();
            let Some(floor) = floor.filter(|floor| *floor <= limit) else {
                break;
            };
            // every node gets as far as `floor` at least, so the next floor is later
            for node in 0..self.nodes.len() {
                let near = self.nearby[node] as usize..self.nearby[node + 1] as usize;
                let through = self.near[near]
                    .iter()
                    .fold(limit, |through, (from, delay)| {
                        let earliest = self.clock[*from as usize].max(floor);
                        through.min(
                            earliest
                                .checked_add(*delay)
                                .map_or(u64::MAX, |time| time - 1),
                        )
                    });
                let due = self.next[node].is_some_and(|next| next <= through);
                if due
                    && !stopped.contains(&node)
                    && let Err((time, rule)) = self.run(node, through)
                {
                    let (time, id) = (Time::from_ps(time), NodeId(self.ids[node]));
                    let broken = Violation {
                        time,
                        node: id,
                        rule,
                    };
                    let first = stop.is_none_or(|stop| before(&broken, &stop));
                    stop = if first { Some(broken) } else { stop };
                    limit = limit.min(time.as_ps());
                    stopped.push(node);
                }
                self.clock[node] = self.clock[node].max(through.saturating_add(1));
            }
        }
        // stable: a node's records are in order already
        self.records.sort_by_key(|(time, node, _)| (*time, *node));
        for (time, node, entry) in self.records.drain(..) {
            if stop.is_none_or(|stop| (time, node) <= (stop.time.as_ps(), stop.node.0)) {
                let (place, seq) = (0, 0);
                record(Key { time, place, seq }, NodeId(node), entry);
            }
        }
        stop.map_or(Ok(()), Err)
    }

    /// delivers the events of `node` up to and including `through`, in order: none can
    /// come that would go before one of them. a broken rule ends it, with its time
    fn run(&mut self, node: usize, through: u64) -> Result<(), (u64, Rule)> {
        let lines = self.into[node] as usize..self.into[node + 1] as usize;
        self.due.clear();
        let mut sources = 0;
        for (index, line) in self.lines[lines.clone()].iter().enumerate() {
            let before = self.due.len();
            let times = line.iter().map(|(time, _)| *time);
            (self.due).extend(
                times
                    .take_while(|time| *time <= through)
                    .map(|time| (time, index)),
            );
            sources += usize::from(self.due.len() > before);
        }
        // both keep equals as they came: at one time the lines are in the order of their
        // ranks. counting pays from about 64, as in the queue
        match (sources, self.due.len()) {
            (..2, _) => {}
            (_, ..64) => self.due.sort_by_key(|(time, _)| *time),
            _ => by_bytes(&mut self.due, &mut self.room),
        }
        let mut taken = 0;
        let outcome = loop {
            let own = self.own[node].peek().map(|own| own.time);
            let own = own.filter(|time| *time <= through);
            let arrived = self.due.get(taken).copied();
            let (time, rank, message) = match (own, arrived) {
                (Some(own), arrived) if arrived.is_none_or(|(time, _)| own <= time) => {
                    let own = self.own[node].pop().expect("peeked");
                    self.free.push(own.held);
                    let message = self.held[own.held as usize].take().expect("kept");
                    (own.time, own.rank, message)
                }
                (_, Some((time, index))) => {
                    taken += 1;
                    let line = &mut self.lines[lines.start + index];
                    let (_, message) = line.pop_front().expect("counted");
                    (time, Source::EDGES + index as u32, message)
                }
                (_, None) => break Ok(()),
            };
            if let Err(rule) = self.deliver(node, time, rank, message) {
                break Err((time, rule));
            }
        };
        let lines = self.lines[lines].iter();
        let arrivals = lines.filter_map(|line| line.front().map(|(time, _)| *time));
        let own = self.own[node].peek().map(|own| own.time);
        self.next[node] = arrivals.chain(own).min();
        outcome
    }

    fn deliver(
        &mut self,
        node: usize,
        time: u64,
        rank: u32,
        message: N::Message,
    ) -> Result<(), Rule> {
        self.now = self.now.max(time);
        self.delivered += 1;
        if let Some(checksums) = &mut self.checksums {
            checksums.event(node, time, rank, &message);
        }
        let now = Time::from_ps(time);
        self.nodes[node].handle(now, Source::of(rank), message, &mut self.outbox);
        let mut sent = mem::take(&mut self.outbox.sent);
        let outcome = (sent.drain(..))
            .try_for_each(|(edge, delay, message)| self.send(node, time, (edge, delay), message));
        self.outbox.sent = sent;
        if outcome.is_err() {
            self.outbox.records.clear();
        }
        outcome?;
        let id = self.ids[node];
        let records = self.outbox.records.drain(..);
        self.records.extend(records.map(|entry| (time, id, entry)));
        Ok(())
    }

    /// checks one send or timer of `node`, and puts it where it will be taken from
    fn send(
        &mut self,
        node: usize,
        now: u64,
        (edge, delay): (Option<Outgoing>, Duration),
        message: N::Message,
    ) -> Result<(), Rule> {
        let time = now.checked_add(delay.as_ps()).ok_or(Rule::TimeOverflow)?;
        let Some(number) = edge else {
            if delay == Duration::ZERO {
                return Err(Rule::ZeroTimer);
            }
            self.timers[node] += 1;
            self.keep(node, (time, Source::TIMER, self.timers[node]), message);
            return Ok(());
        };
        let (first, end) = (self.from[node], self.from[node + 1]);
        if number.0 >= end - first {
            return Err(Rule::NoSuchEdge(number));
        }
        let out = &mut self.out[(first + number.0) as usize];
        if delay.as_ps() < out.minimum {
            let minimum = Duration::from_ps(out.minimum);
            return Err(Rule::ShortDelay {
                edge: number,
                delay,
                minimum,
            });
        }
        if time < out.last {
            let (arrival, last) = (Time::from_ps(time), Time::from_ps(out.last));
            return Err(Rule::OutOfOrder {
                edge: number,
                arrival,
                last,
            });
        }
        out.last = time;
        if out.part == self.part {
            self.lines[out.line as usize].push_back((time, message));
            self.next[out.to as usize] = sooner(self.next[out.to as usize], time);
        } else {
            let (place, seq) = (u64::from(out.to) << 32 | u64::from(out.rank), 0);
            self.away
                .push((out.part, Key { time, place, seq }, message));
        }
        Ok(())
    }

    /// files a timer or an input event of `node`
    fn keep(&mut self, node: usize, (time, rank, seq): (u64, u32, u64), message: N::Message) {
        let held = match self.free.pop() {
            Some(held) => {
                self.held[held as usize] = Some(message);
                held
            }
            None => {
                self.held.push(Some(message));
                self.held.len() as u32 - 1
            }
        };
        self.own[node].push(Own {
            time,
            rank,
            seq,
            held,
        });
    }

    /// takes an event sent from another part. those of one edge come in the order sent
    pub(super) fn accept(&mut self, key: Key, message: N::Message) {
        let (node, rank) = ((key.place >> 32) as usize, key.place as u32);
        let line = self.into[node] + rank - Source::EDGES;
        self.lines[line as usize].push_back((key.time, message));
        self.next[node] = sooner(self.next[node], key.time);
    }

    /// time of its next event
    pub(super) fn next(&self) -> Option<u64> {
        self.next.iter().flatten().min().copied()
    }
}

fn sooner(known: Option<u64>, time: u64) -> Option<u64> {
    Some(known.map_or(time, |known| known.min(time)))
}

/// a sequential run meets `a` first
fn before(a: &Violation, b: &Violation) -> bool {
    (a.time, a.node) < (b.time, b.node)
}
