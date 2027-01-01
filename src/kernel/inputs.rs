//! all a run starts from: nodes, edges, input events. checked as given

use super::error::InputError;
use super::node::{InEdge, Node, NodeId, OutEdge, Part};
use super::ties::{self, Codes};
use super::time::{Duration, Time};
use std::ops::Range;

/// a copy runs the same
pub struct Inputs<N: Node> {
    nodes: Vec<N>,
    /// per node, how many
    parts: Vec<u32>,
    /// from, to, its number there, and the minimum
    edges: Vec<(Part, Part, InEdge, u64)>,
    fan_out: Vec<u32>,
    fan_in: Vec<u32>,
    events: Vec<(u64, Part, N::Input)>,
    seed: u64,
}

/// between two parts, by their places among all
#[derive(Clone, Copy, Default)]
pub(super) struct Edge {
    pub(super) from: u32,
    pub(super) to: u32,
    /// names the edge among those that lead to its node (`Codes`)
    pub(super) code: u32,
    pub(super) minimum: u64,
}

/// what has happened in a run up to now stays as it is. one definition for both executors, so that
/// it depends on how far a run was told to go and not on the events that it happened to have
#[derive(Clone, Copy)]
pub(super) struct Settled {
    /// all before this is done
    pub before: u64,
}

impl Settled {
    pub const NOTHING: Settled = Settled { before: 0 };

    /// after a call of `run`. `last`: of its events so far, if it had any
    pub fn reach(&mut self, until: Time, last: Option<u64>) {
        let done = match until < Time::MAX {
            true => Some(until.as_ps()),
            // nothing is left. what comes next can come right after the last event
            false => last,
        };
        self.before = self.before.max(done.map_or(0, |done| done + 1));
    }

    pub fn now(self) -> Time {
        Time::from_ps(self.before.saturating_sub(1))
    }

    /// picoseconds of an input that is given now
    pub fn instant(self, time: Time) -> Result<u64, InputError> {
        match time.as_ps() < self.before {
            true => Err(InputError::Past(time)),
            false => instant(time),
        }
    }
}

/// picoseconds of a time that an event can be at
pub(super) fn instant(time: Time) -> Result<u64, InputError> {
    let time = (time < Time::MAX).then_some(time.as_ps());
    time.ok_or(InputError::TimeOverflow)
}

/// the places of a node's parts among all. `first`: by node, that of its first
pub(super) fn own_parts(
    first: &[u32],
    all: usize,
    node: NodeId,
) -> Result<Range<usize>, InputError> {
    let at = node.0 as usize;
    let start = *first.get(at).ok_or(InputError::NoSuchNode(node))?;
    let end = first.get(at + 1).map_or(all, |next| *next as usize);
    Ok(start as usize..end)
}

/// of the parts of a node those that an input is for
pub(super) fn meant<N: Node>(
    parts: Range<usize>,
    (id, node): (NodeId, &N),
    input: &N::Input,
) -> Result<Range<usize>, InputError> {
    if !node.accepts(input) {
        return Err(InputError::Refused(id));
    }
    let Some(number) = node.part(input) else {
        return Ok(parts);
    };
    let part = parts.start + number as usize;
    match part < parts.end {
        true => Ok(part..part + 1),
        false => Err(InputError::NoSuchPart(Part { node: id, number })),
    }
}

pub(super) struct Sealed<N: Node> {
    pub(super) nodes: Vec<N>,
    /// those of a node next to each other, in order
    pub(super) parts: Vec<Part>,
    /// those of node `n` are `edges[first[n]..first[n + 1]]`
    first: Vec<u32>,
    edges: Vec<Edge>,
    /// by node: how many edges lead to it
    pub(super) fan_in: Vec<u32>,
    /// in order of time and part, and as given
    pub(super) events: Vec<(u64, u32, N::Input)>,
}

impl<N: Node> Sealed<N> {
    /// the edges from a node, by number
    pub(super) fn edges(&self, node: NodeId) -> &[Edge] {
        &self.edges[self.first[node.0 as usize] as usize..self.first[node.0 as usize + 1] as usize]
    }

    /// all ways on from a part: its edges, and to the next part of its node, which takes no time
    pub(super) fn from(&self, part: u32) -> impl Iterator<Item = Edge> {
        let next = self.next(part).map(|to| Edge {
            from: part,
            to,
            ..Edge::default()
        });
        let edges = self.edges(self.parts[part as usize].node).iter().copied();
        edges.filter(move |edge| edge.from == part).chain(next)
    }

    /// the next part of the same node
    pub(super) fn next(&self, part: u32) -> Option<u32> {
        let next = self.parts.get(part as usize + 1)?;
        (next.node == self.parts[part as usize].node).then_some(part + 1)
    }
}

impl<N: Node + Clone> Clone for Inputs<N>
where
    N::Input: Clone,
{
    fn clone(&self) -> Inputs<N> {
        Inputs {
            nodes: self.nodes.clone(),
            parts: self.parts.clone(),
            edges: self.edges.clone(),
            fan_out: self.fan_out.clone(),
            fan_in: self.fan_in.clone(),
            events: self.events.clone(),
            seed: self.seed,
        }
    }
}

impl<N: Node> Default for Inputs<N> {
    fn default() -> Inputs<N> {
        Inputs {
            nodes: Vec::new(),
            parts: Vec::new(),
            edges: Vec::new(),
            fan_out: Vec::new(),
            fan_in: Vec::new(),
            events: Vec::new(),
            seed: 0,
        }
    }
}

impl<N: Node> Inputs<N> {
    pub fn new() -> Inputs<N> {
        Inputs::default()
    }

    /// a node gets messages of one time from several edges in an order that depends on this. 0
    /// unless given
    pub fn seed(&mut self, seed: u64) {
        self.seed = seed;
    }

    pub fn node(&mut self, node: N) -> Result<NodeId, InputError> {
        let id = u32::try_from(self.nodes.len()).map_err(|_| InputError::TooLarge)?;
        self.nodes.push(node);
        self.parts.push(1);
        self.fan_out.push(0);
        self.fan_in.push(0);
        Ok(NodeId(id))
    }

    /// divides a node that has no edges yet into so many parts, one at least. a message goes on
    /// from the part it came to, or is passed on to the next. so a loop that no message takes
    /// is none for the kernel, whose steps are as long as the shortest loop
    pub fn divide(&mut self, node: NodeId, parts: u32) -> Result<(), InputError> {
        self.known(node)?;
        let at = node.0 as usize;
        if self.fan_out[at] + self.fan_in[at] > 0 {
            return Err(InputError::HasEdges(node));
        }
        self.parts[at] = parts.max(1);
        Ok(())
    }

    fn has(&self, part: Part) -> Result<(), InputError> {
        self.known(part.node)?;
        match part.number < self.parts[part.node.0 as usize] {
            true => Ok(()),
            false => Err(InputError::NoSuchPart(part)),
        }
    }

    /// from a node to a node, or from a part to a part. returns the edge's number at each end,
    /// among all of the node
    pub fn edge(
        &mut self,
        from: impl Into<Part>,
        to: impl Into<Part>,
        minimum: Duration,
    ) -> Result<(OutEdge, InEdge), InputError> {
        let (from, to) = (from.into(), to.into());
        self.has(from)?;
        self.has(to)?;
        if minimum == Duration::ZERO {
            return Err(InputError::ZeroDelay {
                from: from.node,
                to: to.node,
            });
        }
        if self.edges.len() >= u32::MAX as usize {
            return Err(InputError::TooLarge);
        }
        let out = &mut self.fan_out[from.node.0 as usize];
        let into = &mut self.fan_in[to.node.0 as usize];
        if *into == ties::MOST {
            return Err(InputError::TooManyEdges(to.node));
        }
        let ends = (OutEdge(*out), InEdge(*into));
        (*out, *into) = (*out + 1, *into + 1);
        self.edges.push((from, to, ends.1, minimum.as_ps()));
        Ok(ends)
    }

    /// simultaneous input events of a node keep the order given
    pub fn event(&mut self, time: Time, node: NodeId, input: N::Input) -> Result<(), InputError> {
        self.known(node)?;
        let (at, time) = (node.0 as usize, instant(time)?);
        let parts = 0..self.parts[at] as usize;
        for number in meant(parts, (node, &self.nodes[at]), &input)? {
            let number = number as u32;
            let part = Part { node, number };
            self.events.push((time, part, input.clone()));
        }
        Ok(())
    }

    fn known(&self, node: NodeId) -> Result<(), InputError> {
        match (node.0 as usize) < self.nodes.len() {
            true => Ok(()),
            false => Err(InputError::NoSuchNode(node)),
        }
    }

    pub(super) fn seal(self) -> Sealed<N> {
        let mut first = Vec::with_capacity(self.nodes.len() + 1);
        let mut total = 0;
        for count in &self.fan_out {
            first.push(total);
            total += count;
        }
        first.push(total);
        let (mut parts, mut own) = (Vec::new(), Vec::with_capacity(self.nodes.len()));
        for (node, count) in (0..).map(NodeId).zip(&self.parts) {
            own.push(parts.len() as u32);
            parts.extend((0..*count).map(|number| Part { node, number }));
        }
        let place = |part: Part| own[part.node.0 as usize] + part.number;
        // both stable: an edge's number at its sender is its place in the group
        let (mut edges, nodes) = (self.edges, self.nodes);
        edges.sort_by_key(|(from, ..)| from.node);
        let edges = edges.into_iter().map(|(from, to, number, minimum)| Edge {
            from: place(from),
            to: place(to),
            code: Codes::new(self.fan_in[to.node.0 as usize]).code(self.seed, to.node, number),
            minimum,
        });
        let events = self.events.into_iter();
        let events = events.map(|(time, part, input)| (time, place(part), input));
        let (edges, mut events) = (edges.collect(), events.collect::<Vec<_>>());
        events.sort_by_key(|(time, part, _)| (*time, *part));
        Sealed {
            nodes,
            parts,
            first,
            edges,
            fan_in: self.fan_in,
            events,
        }
    }
}
