//! orders and delivers events. knows no protocol: see docs/design.md

mod bounds;
mod bulk;
mod calendar;
mod checksum;
mod edges;
mod error;
mod handler;
mod inbox;
mod inputs;
mod mailboxes;
mod node;
mod parallel;
mod plan;
mod sequential;
mod sort;
mod store;
mod ties;
mod time;
mod timers;
mod trace;
mod wheel;

pub use checksum::Checksum;
pub use error::{InputError, Rule, Violation};
pub use handler::{Effects, EffectsOf, Handler, HandlerNode, handle};
pub use inbox::{Bucket, Delivery, Group, Inbox, Key, Note, Notes, Origin, Place, SortedGroup};
pub use inputs::Inputs;
pub use node::{InEdge, InboxOf, Node, NodeId, OutEdge, Outbox, OutboxOf, Part};
pub use parallel::Parallel;
pub use sequential::Sequential;
pub(crate) use sort::sort;
pub use store::{Slot, Store};
pub use time::{Duration, Time};
pub use timers::Timers;
pub use trace::Sink;
