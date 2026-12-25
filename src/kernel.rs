//! orders and delivers events. knows no protocol: see docs/design.md

mod checksum;
mod engine;
mod error;
mod inputs;
mod node;
mod parallel;
mod part;
mod parts;
mod queue;
mod sequential;
mod time;
mod trace;

pub use checksum::Checksum;
pub use error::{InputError, Rule, Violation};
pub use inputs::Inputs;
pub use node::{Incoming, Node, NodeId, Outbox, Outgoing, Source};
pub use parallel::Parallel;
pub use sequential::Sequential;
pub use time::{Duration, Time};
pub use trace::Sink;
