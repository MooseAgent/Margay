//! delivers the events of a run in order, from one queue: the whole of a sequential run

use super::checksum::Checksums;
use super::error::{Rule, Violation};
use super::inputs::Sealed;
use super::node::{Node, NodeId, Outbox, Outgoing, Source};
use super::queue::{Key, Queue};
use super::time::{Duration, Time};

/// the nodes of a run, by id
pub(super) struct Engine<N: Node> {
    pub(super) nodes: Vec<N>,
    wires: Wires,
    queue: Queue<N::Message>,
    /// events of the time being delivered
    batch: Vec<(Key, N::Message)>,
    outbox: Outbox<N::Message, N::Record>,
    pub(super) checksums: Option<Checksums>,
    pub(super) now: u64,
    pub(super) delivered: u64,
}

struct Wires {
    /// edges of node `n`: `edges[first[n]..first[n + 1]]`
    first: Vec<u32>,
    edges: Vec<Edge>,
    /// per node: timers set so far
    timers: Vec<u64>,
}

struct Edge {
    to: u32,
    rank: u32,
    minimum: u64,
    /// arrival of the last send
    last: u64,
    sent: u64,
}

impl<N: Node> Engine<N> {
    pub(super) fn new(sealed: Sealed<N>, checksum: bool) -> Engine<N> {
        let nodes = sealed.nodes.len();
        let edges = sealed.edges.into_iter().map(|edge| Edge {
            to: edge.to,
            rank: edge.rank,
            minimum: edge.minimum,
            last: 0,
            sent: 0,
        });
        let mut queue = Queue::new();
        for ((time, node, message), seq) in sealed.events.into_iter().zip(0..) {
            let place = spot(node, Source::INPUT);
            queue.push(Key { time, place, seq }, message);
        }
        Engine {
            nodes: sealed.nodes,
            wires: Wires {
                first: sealed.first,
                edges: edges.collect(),
                timers: vec![0; nodes],
            },
            queue,
            batch: Vec::new(),
            outbox: Outbox::new(),
            checksums: checksum.then(|| Checksums::new(nodes)),
            now: 0,
            delivered: 0,
        }
    }

    /// delivers every event up to and including `limit`. `record`: key of the event, node, record
    pub(super) fn advance(
        &mut self,
        limit: u64,
        recording: bool,
        mut record: impl FnMut(Key, NodeId, N::Record),
    ) -> Result<(), Violation> {
        self.outbox.recording = recording;
        loop {
            self.queue.take(limit, &mut self.batch);
            if self.batch.is_empty() {
                return Ok(());
            }
            for (key, message) in self.batch.drain(..) {
                let (node, rank) = ((key.place >> 32) as u32, key.place as u32);
                self.now = key.time;
                self.delivered += 1;
                if let Some(checksums) = &mut self.checksums {
                    checksums.event(node as usize, key.time, rank, &message);
                }
                let now = Time::from_ps(key.time);
                self.nodes[node as usize].handle(now, Source::of(rank), message, &mut self.outbox);
                for (edge, delay, message) in self.outbox.sent.drain(..) {
                    match self.wires.key(node, key.time, edge, delay) {
                        Ok(key) => self.queue.push(key, message),
                        Err(rule) => {
                            let node = NodeId(node);
                            return Err(Violation {
                                time: now,
                                node,
                                rule,
                            });
                        }
                    }
                }
                for entry in self.outbox.records.drain(..) {
                    record(key, NodeId(node), entry);
                }
            }
        }
    }

    /// time of its next event
    pub(super) fn next(&self) -> Option<u64> {
        self.queue.least()
    }
}

impl Wires {
    /// checks one send or timer of `node`, and gives its place in the order
    fn key(
        &mut self,
        node: u32,
        now: u64,
        edge: Option<Outgoing>,
        delay: Duration,
    ) -> Result<Key, Rule> {
        let arrival = now.checked_add(delay.as_ps()).ok_or(Rule::TimeOverflow)?;
        let Some(number) = edge else {
            if delay == Duration::ZERO {
                return Err(Rule::ZeroTimer);
            }
            let seq = &mut self.timers[node as usize];
            *seq += 1;
            return Ok(Key {
                time: arrival,
                place: spot(node, Source::TIMER),
                seq: *seq,
            });
        };
        let (first, end) = (self.first[node as usize], self.first[node as usize + 1]);
        if number.0 >= end - first {
            return Err(Rule::NoSuchEdge(number));
        }
        let edge = &mut self.edges[(first + number.0) as usize];
        if delay.as_ps() < edge.minimum {
            let minimum = Duration::from_ps(edge.minimum);
            return Err(Rule::ShortDelay {
                edge: number,
                delay,
                minimum,
            });
        }
        if arrival < edge.last {
            let (arrival, last) = (Time::from_ps(arrival), Time::from_ps(edge.last));
            return Err(Rule::OutOfOrder {
                edge: number,
                arrival,
                last,
            });
        }
        edge.last = arrival;
        edge.sent += 1;
        Ok(Key {
            time: arrival,
            place: spot(edge.to, edge.rank),
            seq: edge.sent,
        })
    }
}

fn spot(node: u32, rank: u32) -> u64 {
    (node as u64) << 32 | rank as u64
}
