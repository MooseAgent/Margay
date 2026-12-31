//! what the kernel refuses: bad input before a run, a broken rule during one

use super::node::{NodeId, OutEdge, Part};
use super::time::{Duration, Time};
use std::error::Error;
use std::fmt;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum InputError {
    NoSuchNode(NodeId),
    NoSuchPart(Part),
    /// the node does not take such an input: `Node::accepts`
    Refused(NodeId),
    /// too late to divide it
    HasEdges(NodeId),
    ZeroDelay {
        from: NodeId,
        to: NodeId,
    },
    /// more nodes or edges than 32 bits count
    TooLarge,
    /// more than 65,536 lead to a node
    TooManyEdges(NodeId),
    /// an event for a run that is as far, or further
    Past(Time),
    /// an event at `Time::MAX`, or later
    TimeOverflow,
}

/// a handler broke a rule of the kernel. the run is over
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Violation {
    /// as the node says
    pub time: Time,
    pub node: NodeId,
    pub rule: Rule,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Rule {
    NoSuchEdge(OutEdge),
    /// the last part of a node passes a message on
    NoNextPart,
    ShortDelay {
        edge: OutEdge,
        delay: Duration,
        minimum: Duration,
    },
    /// send that would arrive before an earlier one on the same edge
    OutOfOrder {
        edge: OutEdge,
        arrival: Time,
        /// arrival of the send before
        last: Time,
    },
    ZeroTimer,
    /// a message said to leave at this time, before it came or before the visit
    Past(Time),
    /// message or timer at `Time::MAX`, or later
    TimeOverflow,
}

impl fmt::Display for InputError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            InputError::NoSuchNode(node) => write!(f, "no node {}", node.0),
            InputError::NoSuchPart(part) => {
                write!(f, "node {} has no part {}", part.node.0, part.number)
            }
            InputError::Refused(node) => write!(f, "node {} takes no such input", node.0),
            InputError::HasEdges(node) => {
                write!(f, "node {} has edges, and is divided before that", node.0)
            }
            InputError::ZeroDelay { from, to } => {
                write!(f, "edge from node {} to node {} has no delay", from.0, to.0)
            }
            InputError::TooLarge => write!(f, "more than 2^32 nodes or edges"),
            InputError::TooManyEdges(node) => {
                write!(f, "more than 65,536 edges lead to node {}", node.0)
            }
            InputError::Past(time) => write!(f, "event at {time}, which the run has passed"),
            InputError::TimeOverflow => {
                write!(f, "event at 2^63 ps or later, past the end of time")
            }
        }
    }
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "node {} at {}: {}", self.node.0, self.time, self.rule)
    }
}

impl fmt::Display for Rule {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Rule::NoSuchEdge(edge) => write!(f, "no outgoing edge {}", edge.0),
            Rule::NoNextPart => write!(f, "message passed on by the last part"),
            Rule::ShortDelay {
                edge,
                delay,
                minimum,
            } => write!(f, "delay {delay} on edge {}, minimum {minimum}", edge.0),
            Rule::OutOfOrder {
                edge,
                arrival,
                last,
            } => write!(
                f,
                "arrival {arrival} on edge {}, after one at {last}",
                edge.0
            ),
            Rule::ZeroTimer => write!(f, "timer with no delay"),
            Rule::Past(leaves) => write!(f, "message that left at {leaves}"),
            Rule::TimeOverflow => write!(f, "message or timer at 2^63 ps or later"),
        }
    }
}

impl Error for InputError {}
impl Error for Violation {}
