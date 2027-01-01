//! Shoal: every flow ends in the slot in which it ends in its authors' simulator

mod common;

use common::Both;
use margay::kernel::Time;
use margay::model::presets::shoal_2019::{LINK, SHOAL};
use margay::model::shoal::{Completion, Config};
use margay::model::{Flow, HostId, Random, Record, Shoal};
use std::collections::VecDeque;

/// from, to, cells, and the slot in which it starts
type Row = (usize, usize, u64, u64);

/// how many slots each flow takes
fn run(config: Config, flows: &[Row]) -> Vec<u64> {
    let mut network = Shoal::network(config, LINK, 1).unwrap();
    let payload = u64::from(config.cell_size - config.header_size);
    for (id, &(from, to, cells, at)) in (0..).zip(flows) {
        let flow = Flow::new(HostId(to as u32), id, cells * payload);
        let start = Time::ZERO + config.slot * at;
        network.start(start, HostId(from as u32), flow).unwrap();
    }
    let (inputs, _) = network.build().unwrap();
    let mut trace = Vec::new();
    let mut run = Both::with_checksum(inputs);
    run.run(Time::MAX, &mut trace).unwrap();
    let mut took = vec![0; flows.len()];
    for (.., record) in trace {
        match record {
            Record::Transport(Completion { flow, fct, .. }) => {
                took[flow as usize] = fct.as_ps() / config.slot.as_ps();
            }
            other => panic!("{other:?}"),
        }
    }
    took
}

/// `driver.c` of that simulator: every node acts in every slot, and tells the other one something
/// each time
struct Simulator {
    slow_start: Option<u64>,
    nodes: Vec<Node>,
}

#[derive(Clone, Default)]
struct Node {
    /// by the node that is next: source, destination and flow of each cell
    queues: Vec<VecDeque<(usize, usize, usize)>>,
    /// by the node to send by: destination, what is left to wait, and when it began
    flows: Vec<Vec<(usize, u64, u64)>>,
    /// what is left to wait, by the node to send by, for destinations without a flow
    others: Vec<Vec<u64>>,
    start: Vec<usize>,
    ready: Vec<u64>,
    allocated: Vec<Option<usize>>,
    /// by the other node, the one before the last and the last
    sent: Vec<[Option<usize>; 2]>,
    received: Vec<[Option<usize>; 2]>,
    /// by destination, flows and their cells
    cells: Vec<VecDeque<(usize, u64)>>,
}

const NEVER: u64 = u64::MAX;

impl Simulator {
    fn new(count: usize, slow_start: Option<u64>) -> Simulator {
        let node = Node {
            queues: vec![VecDeque::new(); count],
            flows: vec![Vec::new(); count],
            others: vec![vec![0; count]; count],
            start: vec![0; count],
            ready: vec![0; count],
            allocated: vec![None; count],
            sent: vec![[None; 2]; count],
            received: vec![[None; 2]; count],
            cells: vec![VecDeque::new(); count],
        };
        Simulator {
            slow_start,
            nodes: vec![node; count],
        }
    }

    fn start(&mut self, now: u64, flow: usize, (from, to, cells, _): Row) {
        let node = &mut self.nodes[from];
        if node.cells[to].is_empty() {
            for by in 0..node.flows.len() {
                let wait = std::mem::take(&mut node.others[by][to]);
                node.flows[by].push((to, wait, now));
            }
        }
        node.cells[to].push_back((flow, cells));
    }

    /// `from` sends to `to`: a cell, and two lengths of queues
    fn send(
        &mut self,
        now: u64,
        from: usize,
        to: usize,
    ) -> (Option<(usize, usize, usize)>, [u64; 2]) {
        let count = self.nodes.len();
        let node = &mut self.nodes[from];
        let length = node.queues[to].len() as u64;
        let size = node.flows[to].len();
        let first = if node.start[to] < size {
            node.start[to]
        } else {
            0
        };
        node.ready[to] = 0;
        let mut chosen = None;
        for place in (first..size).chain(0..first) {
            let (_, wait, began) = &mut node.flows[to][place];
            if length >= *wait {
                let age = (self.slow_start).map_or(count as u64, |slots| (now - *began) / slots);
                let open = age as f64 >= (count as f64).log2() || length <= 1 << age;
                if node.allocated[to].is_none() && open {
                    node.allocated[to] = Some(node.flows[to][place].0);
                    node.start[to] = (place + 1) % size;
                    chosen = Some(place);
                } else {
                    node.ready[to] += 1;
                }
            }
            let wait = &mut node.flows[to][place].1;
            if *wait != NEVER {
                *wait = wait.saturating_sub(1);
            }
        }
        if let Some(place) = chosen {
            node.flows[to][place].1 = NEVER;
            let dst = node.flows[to][place].0;
            let (flow, left) = node.cells[dst].pop_front().unwrap();
            node.queues[to].push_back((from, dst, flow));
            if left > 1 {
                node.cells[dst].push_back((flow, left - 1));
            }
            if node.cells[dst].is_empty() {
                for by in 0..count {
                    node.others[by][dst] = node.flows[by].remove(place).1;
                }
            }
        }
        for wait in &mut node.others[to] {
            if *wait != NEVER {
                *wait = wait.saturating_sub(1);
            }
        }
        let cell = node.queues[to].pop_front();
        if cell.is_some_and(|(src, ..)| src == from) {
            node.allocated[to] = None;
        }
        let lengths = node.received[to]
            .map(|queue| queue.map_or(0, |at| node.queues[at].len() as u64 + node.ready[at]));
        (cell, lengths)
    }
    /// `at` hears from `from`. `left`: the destination of its own cell that it sent in this slot
    fn receive(
        &mut self,
        now: u64,
        (at, from): (usize, usize),
        (cell, lengths): (Option<(usize, usize, usize)>, [u64; 2]),
        left: Option<usize>,
    ) {
        let count = self.nodes.len();
        let node = &mut self.nodes[at];
        let offset = |from: usize, to: usize| (to + count - from - 1) % count;
        let meet = offset(at, from) == offset(from, at);
        let latest = if meet { left } else { node.sent[from][1] };
        for (dst, length) in node.sent[from].into_iter().zip(lengths) {
            let Some(dst) = dst.filter(|dst| node.allocated[from] != Some(*dst)) else {
                continue;
            };
            let time = (now % (count as u64 - 1)) as usize;
            let less = dst != from
                && length > 0
                && subtract_one(
                    time,
                    offset(at, from),
                    offset(from, dst),
                    latest == Some(dst),
                );
            let wait = length - u64::from(less);
            match node.flows[from].iter_mut().find(|flow| flow.0 == dst) {
                Some(flow) => flow.1 = wait,
                None => node.others[from][dst] = wait,
            }
        }
        let queue = cell.map(|(_, dst, _)| dst);
        node.received[from] = [node.received[from][1], queue];
        if let Some(cell) = cell.filter(|(_, dst, _)| *dst != at) {
            node.queues[cell.1].push_back(cell);
        }
    }

    /// how many slots each flow takes
    fn run(mut self, rows: &[Row]) -> Vec<u64> {
        let count = self.nodes.len();
        let mut missing: Vec<u64> = rows.iter().map(|row| row.2).collect();
        let mut took = vec![0; rows.len()];
        for now in 0.. {
            for (flow, row) in rows.iter().enumerate().filter(|(_, row)| row.3 == now) {
                self.start(now, flow, *row);
            }
            let to = |from: usize| (from + (now % (count as u64 - 1)) as usize + 1) % count;
            let sent: Vec<_> = (0..count)
                .map(|from| self.send(now, from, to(from)))
                .collect();
            let left = |from: usize| {
                let own = sent[from].0.filter(|(src, ..)| *src == from);
                own.map(|(_, dst, _)| dst)
            };
            for (from, cell) in sent.iter().enumerate() {
                self.receive(now, (to(from), from), *cell, left(to(from)));
                if let Some((_, dst, flow)) = cell.0.filter(|cell| cell.1 == to(from)) {
                    assert_eq!(rows[flow].1, dst);
                    missing[flow] -= 1;
                    if missing[flow] == 0 {
                        took[flow] = now + 1 - rows[flow].3;
                    }
                }
            }
            for (from, node) in self.nodes.iter_mut().enumerate() {
                let to = to(from);
                node.sent[to] = [node.sent[to][1], left(from)];
            }
            if missing.iter().all(|missing| *missing == 0) {
                break;
            }
        }
        took
    }
}

/// its function of this name. slots of an epoch: this one, that in which a cell went to the node
/// in between, and that in which the node sends it on
fn subtract_one(now: usize, to: usize, on: usize, sent: bool) -> bool {
    if now < on && on <= to || on < to && to < now {
        return true;
    }
    if on < to && to == now || to == now && now < on {
        return !sent;
    }
    to < now && now < on
}

#[test]
fn flows_end_when_they_do_in_the_simulator_of_its_authors() {
    for case in 0..240 {
        let mut dice = Random::new(7, case, 0);
        let mut dice = |below: u64| dice.below(below);
        let nodes = [2, 3, 4, 5, 8, 9, 16, 21][case as usize % 8];
        let slow_start = (dice(3) == 0).then(|| 1 + dice(2 * u64::from(nodes)));
        let (longest, until) = (1 + dice(80), 1 + dice(300));
        // some pairs have several flows, and some nodes many
        let few = 1 + dice(u64::from(nodes));
        let mut rows: Vec<Row> = (0..1 + dice(40))
            .map(|_| {
                let from = dice(few);
                let to = (from + 1 + dice(u64::from(nodes) - 1)) % u64::from(nodes);
                (from as usize, to as usize, 1 + dice(longest), dice(until))
            })
            .collect();
        rows.sort_by_key(|row| row.3);
        let config = Config {
            nodes,
            slow_start: slow_start.map(|slots| SHOAL.slot * slots),
            ..SHOAL
        };
        let theirs = Simulator::new(nodes as usize, slow_start).run(&rows);
        assert_eq!(run(config, &rows), theirs, "case {case}: {rows:?}");
    }
}

/// a flow alone: a cell goes in each slot, and each of them but the one that goes straight there
/// waits for the circuit of the node in between
#[test]
fn a_flow_alone_has_the_whole_link() {
    let config = Config { nodes: 9, ..SHOAL };
    let epoch = 8;
    for (to, cells) in [(1, 1), (5, 1), (3, 8), (3, 800)] {
        // cell `n` leaves in slot `n`, for the node that is then next
        let last = (0..cells).map(|slot| {
            let by = (slot % epoch) as usize + 1;
            let on = (to + 9 - by - 1) as u64 % 9;
            let waits = (on + epoch - slot % epoch - 1) % epoch + 1;
            slot + if by == to { 0 } else { waits }
        });
        let took = last.max().unwrap() + 1;
        assert_eq!(run(config, &[(0, to, cells, 0)]), [took], "{to} {cells}");
    }
}
