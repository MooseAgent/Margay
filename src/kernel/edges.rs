//! the edges from the nodes of one thread, and what they allow

use super::bounds::{END, is_from};
use super::error::Rule;
use super::inputs::Edge;
use super::node::{At, OutEdge};
use super::time::{Duration, Time};

#[derive(Clone, Default)]
pub(super) struct Edges {
    /// those of a node next to each other
    edges: Vec<EdgeState>,
}

#[derive(Clone, Copy)]
pub(super) struct EdgeState {
    pub(super) minimum: u64,
    /// arrival of the last message
    pub(super) last: u64,
    /// the next message goes where the last one went if it arrives before `until`
    pub(super) until: u64,
    pub(super) slot: u32,
    /// names the edge at its far end (`Codes`)
    pub(super) code: u32,
    /// the part there: its place among those that this thread sends to
    pub(super) to: u32,
    /// place of the part it is from
    from: u32,
}

impl Edges {
    /// adds those of a node. `place`: that of a part. returns where they begin
    pub(super) fn node(&mut self, edges: &[Edge], mut place: impl FnMut(u32) -> u32) -> u32 {
        let first = self.edges.len() as u32;
        self.edges.extend(edges.iter().map(|edge| EdgeState {
            minimum: edge.minimum,
            last: 0,
            until: 0,
            slot: 0,
            code: edge.code,
            to: place(edge.to),
            from: place(edge.from),
        }));
        first
    }

    /// where the last message over an edge went, by its place here
    #[inline(always)]
    pub(super) fn slot(&self, edge: u32) -> u32 {
        self.edges[edge as usize].slot
    }

    /// the edges to places from `local` on, which are of other domains, and where each is from
    pub(super) fn leaving(&self, local: u32) -> impl Iterator<Item = (u32, u32)> {
        let edges = (0..).zip(&self.edges);
        let edges = edges.filter(move |(_, edge)| edge.to >= local);
        edges.map(|(number, edge)| (number, edge.from))
    }

    /// all messages of a run have been rebuilt
    pub(super) fn forget(&mut self) {
        self.edges.iter_mut().for_each(|edge| edge.until = 0);
    }

    /// the edge, if a message from the part `at` may take it that leaves at `now` and takes
    /// `delay`, and goes where the last one went. `last` is when it arrives
    #[inline(always)]
    pub(super) fn send_near(
        &mut self,
        at: &At,
        number: OutEdge,
        (now, delay): (u64, u64),
    ) -> Option<&mut EdgeState> {
        let edge = (self.edges).get_mut(at.edges as usize + number.0 as usize)?;
        // neither is `END` or more by now, and the sum has room
        let time = now.wrapping_add(delay);
        let is_right = is_from(edge.minimum, delay) && time >= edge.last && time < edge.until;
        if edge.from != at.place || !is_right {
            return None;
        }
        edge.last = time;
        Some(edge)
    }

    /// an edge of the part `at`, if the last message over it went where the next one may go
    #[inline(always)]
    pub(super) fn open(&mut self, at: &At, number: OutEdge) -> Option<&mut EdgeState> {
        let edge = (self.edges).get_mut(at.edges as usize + number.0 as usize)?;
        (edge.from == at.place && edge.last < edge.until).then_some(edge)
    }

    /// checks a message from the part `at` that leaves at `now` and takes `delay`. `last` is when
    /// it arrives, and `until` is to be set
    #[inline(always)]
    pub(super) fn send(
        &mut self,
        at: &At,
        number: OutEdge,
        (now, delay): (u64, u64),
    ) -> Result<&mut EdgeState, Rule> {
        let edge = self.edges.get_mut(at.edges as usize + number.0 as usize);
        let Some(edge) = edge.filter(|edge| edge.from == at.place) else {
            return Err(Rule::NoSuchEdge(number));
        };
        let time = now.saturating_add(delay);
        if delay < edge.minimum || time < edge.last || time >= END {
            return Err(edge.violation(number, (delay, time)));
        }
        edge.last = time;
        Ok(edge)
    }
}

impl EdgeState {
    #[cold]
    fn violation(&self, edge: OutEdge, (delay, time): (u64, u64)) -> Rule {
        if time >= END {
            Rule::TimeOverflow
        } else if delay < self.minimum {
            Rule::ShortDelay {
                edge,
                delay: Duration::from_ps(delay),
                minimum: Duration::from_ps(self.minimum),
            }
        } else {
            Rule::OutOfOrder {
                edge,
                arrival: Time::from_ps(time),
                last: Time::from_ps(self.last),
            }
        }
    }
}
