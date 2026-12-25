//! the definition of a run: one queue of pending events, least first

use super::checksum::{Checksum, Checksums};
use super::engine::Engine;
use super::error::Violation;
use super::inputs::Inputs;
use super::node::{Node, NodeId};
use super::queue::Key;
use super::time::Time;
use super::trace::Sink;

/// delivers events one at a time, in order of time, node, source, sending
pub struct Sequential<N: Node> {
    engine: Engine<N>,
    stopped: Option<Violation>,
}

impl<N: Node> Sequential<N> {
    /// a run at time zero
    pub fn new(inputs: Inputs<N>) -> Sequential<N> {
        Sequential::start(inputs, false)
    }

    /// the same run, hashing every event it delivers
    pub fn with_checksum(inputs: Inputs<N>) -> Sequential<N> {
        Sequential::start(inputs, true)
    }

    fn start(inputs: Inputs<N>, checksum: bool) -> Sequential<N> {
        Sequential {
            engine: Engine::new(inputs.seal(), checksum),
            stopped: None,
        }
    }

    /// delivers every event up to and including `until`
    pub fn run(&mut self, until: Time, sink: &mut impl Sink<N::Record>) -> Result<(), Violation> {
        if let Some(violation) = self.stopped {
            return Err(violation);
        }
        let keeps = sink.keeps();
        let record = |key: Key, node, record| sink.record(Time::from_ps(key.time), node, record);
        let outcome = self.engine.advance(until.as_ps(), keeps, record);
        self.stopped = outcome.err();
        outcome
    }

    /// time of the last event delivered
    pub fn now(&self) -> Time {
        Time::from_ps(self.engine.now)
    }

    /// time of the next event, if one is pending
    pub fn next(&self) -> Option<Time> {
        self.engine.next().map(Time::from_ps)
    }

    /// events delivered so far
    pub fn delivered(&self) -> u64 {
        self.engine.delivered
    }

    /// a node
    pub fn node(&self, id: NodeId) -> &N {
        &self.engine.nodes[id.0 as usize]
    }

    /// nodes, in the order they were added
    pub fn nodes(&self) -> impl Iterator<Item = &N> {
        self.engine.nodes.iter()
    }

    /// checksum of the events delivered so far, if the run hashes them
    pub fn checksum(&self) -> Option<Checksum> {
        let checksums = self.engine.checksums.as_ref()?;
        Some(Checksums::total(checksums.chains().iter().copied()))
    }
}
