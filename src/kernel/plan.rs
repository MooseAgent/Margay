//! how `Parallel` goes through the parts of the nodes. a pass takes every part one step
//! further in time. some run ahead of others, each by its reach: the minimum delay on a path to
//! it from the first nodes, which in a network are best the hosts. so none is ahead of another
//! by more than a message between them takes. a pass visits a part after those it hears from,
//! and a message can be for the same pass. in a loop some edge leads back, and what comes over
//! it is for a later one. the least that such an edge has to spare is the step: in a network,
//! the way from a host to its switch and back. (Lubachevsky's bounded lag, 1989, and Ayani's
//! distance between objects, 1989, bound a node by such distances too.)
//!
//! what a visit sends is in the cache for the next: the order of a pass goes from a part
//! straight to those it leads to. so a switch is followed by its hosts. a thread has whole
//! clusters, such as a switch and its hosts, and what is of no cluster, such as a spine, is
//! shared out. what a part gets from another thread in the same pass is of an earlier phase

use super::bounds::{self, Visit};
use super::inputs::{Edge, Sealed};
use super::node::{Node, Part};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, VecDeque};

/// all by the places of the parts in `Sealed::parts`
pub(super) struct Plan {
    pub(super) visits: Vec<Visit>,
    /// parts of a pass. threads meet at the beginning of each
    pub(super) phases: usize,
    pub(super) step: u64,
    /// how many passes after the one that sends it a message is for, at most, if it takes no
    /// longer than its edge says
    pub(super) ahead: Vec<u64>,
    /// the thread, which is one for all of a node, and the place among the parts there. a
    /// thread visits those of a phase in the order of their places
    pub(super) placement: Vec<(u32, u32)>,
}

impl Plan {
    /// whether no message can come late, over any edge or from part to part
    pub(super) fn is_safe<N: Node>(&self, sealed: &Sealed<N>) -> bool {
        let is_safe = |from: usize, to: usize, delay| {
            let (visit, next) = (self.visits[from], self.visits[to]);
            let ((thread, place), (other, later)) = (self.placement[from], self.placement[to]);
            // threads hand over what they send at the beginning of a phase
            let after = visit.phase < next.phase
                || visit.phase == next.phase && thread == other && place < later;
            bounds::is_safe(self.step, visit, next, delay, after)
        };
        (0..sealed.parts.len()).all(|from| {
            let mut edges = sealed.from(from as u32);
            edges.all(|edge| is_safe(from, edge.to as usize, edge.minimum))
        })
    }
}

pub(super) fn plan<N: Node>(sealed: &Sealed<N>, threads: usize) -> Plan {
    let parts = sealed.parts.len();
    // the hosts are nodes that few others send to: we try some that are alike in that
    let mut few = sealed.fan_in.clone();
    few.sort_unstable();
    few.dedup();
    let graphs = (few.into_iter().take(3)).map(|fan_in| Graph::new(sealed, fan_in));
    let longest = graphs.reduce(|best, next| match next.step() > best.step() {
        true => next,
        false => best,
    });
    let mut graph = longest.unwrap_or_else(|| Graph::new(sealed, 0));
    let step = graph.step();
    let cluster = graph.clusters(threads);
    let thread = graph.threads(&cluster, threads);
    graph.begin(step, &thread);
    let mut phase = graph.phases(&thread);
    let (mut placement, mut places) = (vec![(0, 0); parts], vec![0; threads]);
    for part in graph.turns(&cluster) {
        let at = part as usize;
        let place = &mut places[thread[at] as usize];
        placement[at] = (thread[at], *place);
        *place += 1;
    }
    if let Some(lag) = graph.one_phase(step, &thread) {
        graph.lag = lag;
        phase.fill(0);
    }
    let mut ahead = vec![0; parts];
    for from in 0..parts as u32 {
        for edge in sealed.from(from) {
            let to = edge.to as usize;
            ahead[to] = (graph.spare(edge) / step + 1).max(ahead[to]);
        }
    }
    let visit = |(phase, lag)| Visit { phase, lag };
    Plan {
        phases: phase.iter().max().map_or(1, |last| *last as usize + 1),
        step,
        ahead,
        visits: phase.into_iter().zip(graph.lag).map(visit).collect(),
        placement,
    }
}

struct Graph<'a, N: Node> {
    sealed: &'a Sealed<N>,
    /// by part (`Visit::lag`)
    lag: Vec<u64>,
    /// the parts, each before those it leads to, but where an edge closes a loop
    order: Vec<u32>,
    /// by part, its place there
    rank: Vec<u32>,
    /// places in `order` where a pass may begin as well
    cuts: Vec<usize>,
    /// by part, the fewest edges from where paths begin
    hops: Vec<u32>,
}

/// a part that hears from several clusters alike
const SHARED: u32 = u32::MAX;

/// we try no more places than this to begin a pass at
const CUTS: usize = 16;

impl<N: Node> Graph<'_, N> {
    /// paths begin at the nodes that `first` edges lead to
    fn new(sealed: &Sealed<N>, first: u32) -> Graph<'_, N> {
        let mut graph = Graph {
            sealed,
            lag: Vec::new(),
            order: (0..sealed.parts.len() as u32).collect(),
            rank: vec![0; sealed.parts.len()],
            cuts: Vec::new(),
            hops: Vec::new(),
        };
        let (reach, is_first) = graph.measure(first);
        let level = graph.levels(&is_first);
        graph.hops = graph.hops(&is_first);
        (graph.order).sort_by_key(|part| (level[*part as usize], reach[*part as usize], *part));
        let of = |at: usize| level[graph.order[at] as usize];
        let is_cut = |at: &usize| *at == 0 || of(*at) != of(*at - 1);
        graph.cuts = (0..graph.order.len()).filter(is_cut).take(CUTS).collect();
        let farthest = reach.iter().max().copied().unwrap_or(0);
        graph.lag = reach.iter().map(|reach| farthest - reach).collect();
        graph.rank();
        graph
    }

    fn rank(&mut self) {
        for (rank, part) in (0..).zip(&self.order) {
            self.rank[*part as usize] = rank;
        }
    }

    /// the shortest paths from the nodes with `first` incoming edges, or from one of them if
    /// some are next to each other. and from one more of those that are left as long as some are
    /// not on any. returns, by part, how long they are, and whether paths begin there
    fn measure(&self, first: u32) -> (Vec<u64>, Vec<bool>) {
        let sealed = self.sealed;
        let fan_in = |part: u32| sealed.fan_in[sealed.parts[part as usize].node.0 as usize];
        let is_first = |part: u32| fan_in(part) == first;
        let mut order = self.order.clone();
        order.sort_by_key(|part| (!is_first(*part), fan_in(*part)));
        let mut edges =
            (order.iter().take_while(|part| is_first(**part))).flat_map(|part| sealed.from(*part));
        let apart = !edges.any(|edge| is_first(edge.to));
        let mut reach = vec![u64::MAX; order.len()];
        let (mut from, mut begins) = (BinaryHeap::new(), vec![false; order.len()]);
        for part in order {
            if !apart || !is_first(part) {
                self.spread(&mut from, &mut reach);
            }
            if reach[part as usize] == u64::MAX {
                reach[part as usize] = 0;
                begins[part as usize] = true;
                from.push(Reverse((0, part)));
            }
        }
        self.spread(&mut from, &mut reach);
        (reach, begins)
    }

    fn spread(&self, from: &mut BinaryHeap<Reverse<(u64, u32)>>, reach: &mut [u64]) {
        while let Some(Reverse((so_far, part))) = from.pop() {
            if so_far > reach[part as usize] {
                continue;
            }
            for edge in self.sealed.from(part) {
                let further = so_far.saturating_add(edge.minimum);
                let reach = &mut reach[edge.to as usize];
                if further < *reach {
                    *reach = further;
                    from.push(Reverse((further, edge.to)));
                }
            }
        }
    }

    /// by part: an edge leads from a lower level to a higher one, unless it is in a loop, whose
    /// parts are all of one level. edges to where paths begin do not count
    fn levels(&self, is_first: &[bool]) -> Vec<u32> {
        let ring = self.loops(is_first);
        let mut order = self.order.clone();
        order.sort_by_key(|part| Reverse(ring[*part as usize]));
        let mut level = vec![0; order.len()];
        for part in order {
            let own = ring[part as usize];
            for edge in self.sealed.from(part) {
                let to = ring[edge.to as usize];
                if to != own && !is_first[edge.to as usize] {
                    level[to as usize] = level[to as usize].max(level[own as usize] + 1);
                }
            }
        }
        ring.iter().map(|ring| level[*ring as usize]).collect()
    }

    /// by part: one number for all that lead to each other, and a lower one for what they lead
    /// to beside (Tarjan's strongly connected components, 1972)
    fn loops(&self, is_first: &[bool]) -> Vec<u32> {
        const NONE: u32 = u32::MAX;
        let count = self.order.len();
        let (mut found, mut least, mut ring) =
            (vec![NONE; count], vec![NONE; count], vec![NONE; count]);
        let (mut open, mut finds, mut rings) = (Vec::new(), 0, 0);
        for start in 0..count as u32 {
            let mut path = Vec::new();
            let mut next = (found[start as usize] == NONE).then_some(start);
            loop {
                if let Some(part) = next.take() {
                    (found[part as usize], least[part as usize]) = (finds, finds);
                    finds += 1;
                    open.push(part);
                    path.push((part, self.sealed.from(part)));
                }
                let Some((part, edges)) = path.last_mut() else {
                    break;
                };
                let at = *part as usize;
                if let Some(edge) = edges.find(|edge| !is_first[edge.to as usize]) {
                    let to = edge.to as usize;
                    if found[to] == NONE {
                        next = Some(edge.to);
                    } else if ring[to] == NONE {
                        least[at] = least[at].min(found[to]);
                    }
                    continue;
                }
                path.pop();
                if let Some((before, _)) = path.last() {
                    least[*before as usize] = least[*before as usize].min(least[at]);
                }
                if least[at] == found[at] {
                    let own = open.iter().rposition(|part| *part as usize == at);
                    for part in open.drain(own.unwrap_or(0)..) {
                        ring[part as usize] = rings;
                    }
                    rings += 1;
                }
            }
        }
        ring
    }

    /// whether a pass visits `to` after `from`
    fn is_ahead(&self, from: u32, to: u32) -> bool {
        self.rank[from as usize] < self.rank[to as usize]
    }

    /// the parts that `part` leads to and that a pass visits after it
    fn ahead(&self, part: u32) -> impl Iterator<Item = usize> {
        let edges = self.sealed.from(part).map(|edge| edge.to);
        (edges.filter(move |to| self.is_ahead(part, *to))).map(|to| to as usize)
    }

    /// how far a message over the edge, if it takes no longer than that says, is ahead of the
    /// part it is for when it is sent
    fn spare(&self, edge: Edge) -> u64 {
        let time = edge.minimum.saturating_add(self.lag[edge.to as usize]);
        time.saturating_sub(self.lag[edge.from as usize])
    }

    /// where no edge leads back a pass could run to the end, and would hold all that is sent
    /// until then: it goes 64 of the longest edges far. and a message that waits has 32 bits for
    /// its time in the pass
    fn step(&self) -> u64 {
        let (mut step, mut longest) = (u64::MAX, 0);
        for part in &self.order {
            for edge in self.sealed.from(*part) {
                longest = edge.minimum.max(longest);
                if !self.is_ahead(*part, edge.to) {
                    step = step.min(self.spare(edge));
                }
            }
        }
        let step = match longest {
            0 => step,
            _ => step.min(longest.saturating_mul(64)),
        };
        step.min(u32::MAX.into())
    }

    /// passes follow each other, so one may begin at any level: the parts from there on come
    /// first, a step behind where they were. what a part sends to one that was before it in the
    /// pass waits for the next, out of the cache. we begin where fewest parts get messages so,
    /// and of these where threads meet least often. in a network that is with the switches,
    /// whose hosts then take what comes from them right after
    fn begin(&mut self, step: u64, thread: &[u32]) {
        let mut best = None;
        let mut begun = 0;
        for cut in std::mem::take(&mut self.cuts) {
            self.rotate(cut - begun);
            begun = cut;
            let mut waits = vec![false; self.order.len()];
            for part in &self.order {
                let back = |edge: &Edge| !self.is_ahead(edge.from, edge.to);
                let edges = self.sealed.from(*part).filter(back);
                edges.for_each(|edge| waits[edge.to as usize] = true);
            }
            let waits = waits.iter().filter(|waits| **waits).count();
            let key = (waits, self.phases(thread).into_iter().max(), cut);
            best = best.into_iter().chain([key]).min();
        }
        let cut = best.map_or(0, |(.., cut)| cut);
        self.rotate(self.order.len() - begun + cut);
        if cut > 0 {
            for part in &self.order[..self.order.len() - cut] {
                self.lag[*part as usize] += step;
            }
        }
    }

    /// the part at place `by` is the first
    fn rotate(&mut self, by: usize) {
        let count = self.order.len().max(1);
        self.order.rotate_left(by % count);
        self.rank();
    }

    /// by part, the first phase in which it can have what others send it in the same pass
    fn phases(&self, thread: &[u32]) -> Vec<u32> {
        let mut phase = vec![0; self.order.len()];
        for part in &self.order {
            let from = *part as usize;
            for to in self.ahead(*part) {
                let next = phase[from] + u32::from(thread[from] != thread[to]);
                phase[to] = next.max(phase[to]);
            }
        }
        phase
    }

    /// by part, the fewest edges on a way to it from where paths begin
    fn hops(&self, is_first: &[bool]) -> Vec<u32> {
        let mut hops = vec![u32::MAX; is_first.len()];
        let begins = (0..).zip(is_first).filter(|(_, is_first)| **is_first);
        let mut found: VecDeque<u32> = begins.map(|(part, _)| part).collect();
        found.iter().for_each(|part| hops[*part as usize] = 0);
        while let Some(part) = found.pop_front() {
            for edge in self.sealed.from(part) {
                if hops[edge.to as usize] == u32::MAX {
                    hops[edge.to as usize] = hops[part as usize] + 1;
                    found.push_back(edge.to);
                }
            }
        }
        hops
    }

    /// by part, which cluster it is of, or `SHARED`. the parts of a node are together. those
    /// that send to one part a hop further are of one cluster with it, as long as no cluster
    /// gets too large for a thread: so there is one for each rack, or for each pod. from that
    /// hop on, a part that hears from several is of none
    fn clusters(&self, threads: usize) -> Vec<u32> {
        let before = |(at, part): (u32, &Part)| at - u32::from(part.number > 0);
        let mut sets = Sets((0..).zip(&self.sealed.parts).map(before).collect());
        let mut shared = vec![false; self.order.len()];
        let hop = |part: u32| self.hops[part as usize];
        let edges = (0..self.order.len() as u32).flat_map(|part| self.sealed.from(part));
        let mut edges: Vec<Edge> = edges.filter(|edge| hop(edge.from) < hop(edge.to)).collect();
        edges.sort_by_key(|edge| (hop(edge.to), edge.to));
        for (tried, edges) in edges.chunk_by(|a, b| hop(a.to) == hop(b.to)).enumerate() {
            if tried < CUTS {
                let mut larger = sets.clone();
                for edge in edges {
                    if !shared[larger.of(edge.from) as usize] {
                        larger.unite(edge.from, edge.to);
                    }
                }
                let set = |part| Some(larger.of(part)).filter(|set| !shared[*set as usize]);
                if is_even(&self.weigh(set), threads) {
                    sets = larger;
                    continue;
                }
            }
            for edges in edges.chunk_by(|a, b| a.to == b.to) {
                let (from, to) = (sets.of(edges[0].from), edges[0].to);
                let is_one = edges.iter().all(|edge| sets.of(edge.from) == from);
                match is_one && !shared[from as usize] {
                    true => sets.unite(from, to),
                    false => shared[sets.of(to) as usize] = true,
                }
            }
        }
        let mut numbers = BTreeMap::new();
        let parts = 0..self.order.len() as u32;
        parts
            .map(|part| match sets.of(part) {
                set if shared[set as usize] => SHARED,
                set => {
                    let next = numbers.len() as u32;
                    *numbers.entry(set).or_insert(next)
                }
            })
            .collect()
    }

    fn weight(&self, part: u32) -> u64 {
        1 + self.sealed.from(part).count() as u64
    }

    /// the weight of all in one set, if it is in one
    fn weigh(&self, set: impl FnMut(u32) -> Option<u32>) -> BTreeMap<u32, u64> {
        let mut weights = BTreeMap::new();
        for (part, set) in (0..).zip((0..self.order.len() as u32).map(set)) {
            if let Some(set) = set {
                *weights.entry(set).or_insert(0) += self.weight(part);
            }
        }
        weights
    }

    /// an order for a pass. what a part leads to is visited right after it, if all that leads
    /// there has been: then what it is sent is still in the cache
    fn turns(&self, cluster: &[u32]) -> Vec<u32> {
        let mut left = vec![0u32; self.order.len()];
        for part in &self.order {
            self.ahead(*part).for_each(|to| left[to] += 1);
        }
        let is_ready = |part: &u32| left[*part as usize] == 0;
        let mut ready: Vec<u32> = self.order.iter().copied().filter(is_ready).collect();
        // those that send to the same part next to each other. the next is taken from the end
        ready.sort_by_key(|part| {
            let to = self.sealed.from(*part).next().map(|edge| edge.to);
            let at = *part as usize;
            Reverse((cluster[at], to, self.rank[at]))
        });
        let mut turns = Vec::with_capacity(left.len());
        while let Some(part) = ready.pop() {
            turns.push(part);
            let next = ready.len();
            for to in self.ahead(part) {
                left[to] -= 1;
                if left[to] == 0 {
                    ready.push(to as u32);
                }
            }
            ready[next..].reverse();
        }
        turns
    }

    /// lags with which nothing that one thread sends to another is for the same pass, so that
    /// they meet once in it. none if we find none
    fn one_phase(&self, step: u64, thread: &[u32]) -> Option<Vec<u64>> {
        let mut lag = self.lag.clone();
        // a path has few edges that lead back
        for _ in 0..8 {
            let mut is_done = true;
            for part in &self.order {
                for edge in self.sealed.from(*part) {
                    let (from, to) = (edge.from as usize, edge.to as usize);
                    let is_later = thread[from] != thread[to] || !self.is_ahead(edge.from, edge.to);
                    let after = lag[from].saturating_add(if is_later { step } else { 0 });
                    let least = after.saturating_sub(edge.minimum);
                    if lag[to] < least {
                        (lag[to], is_done) = (least, false);
                    }
                }
            }
            if is_done {
                let least = lag.iter().min().copied().unwrap_or(0);
                lag.iter_mut().for_each(|lag| *lag -= least);
                return Some(lag);
            }
        }
        None
    }

    /// a thread for each part: one for all of a cluster. of the parts of none, those that are as
    /// far from where paths begin are shared out, so that a phase has work for every thread.
    /// clusters next to each other are for different threads, since a job is often on such
    fn threads(&self, cluster: &[u32], threads: usize) -> Vec<u32> {
        let first = |part: u32| part - self.sealed.parts[part as usize].number;
        let unit = |part: u32| match cluster[part as usize] {
            SHARED => (self.hops[first(part) as usize], first(part)),
            cluster => (0, cluster),
        };
        let parts = 0..cluster.len() as u32;
        let mut units = BTreeMap::new();
        for part in parts.clone() {
            *units.entry(unit(part)).or_insert(0) += self.weight(part);
        }
        let mut loads = BTreeMap::new();
        let thread = |((group, unit), weight): ((u32, u32), u64)| {
            // the one with the least so far
            let loads = loads.entry(group).or_insert_with(|| vec![0; threads]);
            let least = (0..threads)
                .min_by_key(|thread| loads[*thread])
                .unwrap_or(0);
            loads[least] += weight;
            ((group, unit), least as u32)
        };
        let thread: BTreeMap<(u32, u32), u32> = units.into_iter().map(thread).collect();
        parts.map(|part| thread[&unit(part)]).collect()
    }
}

/// whether no cluster has much more than the share of a thread
fn is_even(weights: &BTreeMap<u32, u64>, threads: usize) -> bool {
    let most = weights.values().max().copied().unwrap_or(0);
    2 * most * threads as u64 <= 3 * weights.values().sum::<u64>()
}

/// which parts are together: each stands with another or for its set, that with itself
#[derive(Clone)]
struct Sets(Vec<u32>);

impl Sets {
    /// the one that stands for the set of `part`
    fn of(&mut self, mut part: u32) -> u32 {
        while self.0[part as usize] != part {
            let next = self.0[part as usize];
            self.0[part as usize] = self.0[next as usize];
            part = next;
        }
        part
    }

    fn unite(&mut self, a: u32, b: u32) {
        let (a, b) = (self.of(a), self.of(b));
        self.0[b as usize] = a;
    }
}

#[cfg(test)]
mod tests {
    use super::super::handler::{EffectsOf, Handler, HandlerNode};
    use super::super::inbox::Delivery;
    use super::super::inputs::Inputs;
    use super::super::node::NodeId;
    use super::super::time::{Duration, Time};
    use super::plan;
    use std::convert::Infallible;

    #[derive(Clone)]
    struct Quiet;

    impl Handler for Quiet {
        type Message = ();
        type Body = Infallible;
        type Timer = Infallible;
        type Input = ();
        type Record = ();

        fn message(&mut self, _: &Delivery<()>, _: &mut EffectsOf<Quiet>) {}
        fn timer(&mut self, _: Time, _: Infallible, _: &mut EffectsOf<Quiet>) {}
        fn input(&mut self, _: Time, _: (), _: &mut EffectsOf<Quiet>) {}
    }

    /// 2 spines, then 8 racks of a leaf and 3 hosts. a rack is on one thread, and those next to
    /// each other are on different ones
    #[test]
    fn a_job_on_neighboring_racks_is_on_all_threads() {
        let mut inputs = Inputs::new();
        let node = |inputs: &mut Inputs<_>| inputs.node(HandlerNode::new(Quiet)).unwrap();
        let spines = [(); 2].map(|()| node(&mut inputs));
        let link = |inputs: &mut Inputs<_>, a: NodeId, b: NodeId| {
            inputs.edge(a, b, Duration::from_ns(100)).unwrap();
            inputs.edge(b, a, Duration::from_ns(100)).unwrap();
        };
        for _ in 0..8 {
            let leaf = node(&mut inputs);
            spines
                .iter()
                .for_each(|spine| link(&mut inputs, leaf, *spine));
            for _ in 0..3 {
                let host = node(&mut inputs);
                link(&mut inputs, leaf, host);
            }
        }
        let placement = plan(&inputs.seal(), 4).placement;
        let threads: Vec<u32> = placement[2..].iter().map(|(thread, _)| *thread).collect();
        let racks: Vec<&[u32]> = threads.chunks(4).collect();
        assert!(
            racks
                .iter()
                .all(|rack| rack.iter().all(|thread| *thread == rack[0]))
        );
        for job in racks.windows(4) {
            let mut threads: Vec<u32> = job.iter().map(|rack| rack[0]).collect();
            threads.sort_unstable();
            assert_eq!(threads, [0, 1, 2, 3]);
        }
    }
}
