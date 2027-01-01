#![doc = include_str!("shoal-2019.md")]

use super::Source;
use crate::kernel::Duration;
use crate::model::port::{Link, Speed};
use crate::model::shoal::Config;

pub const SOURCE: Source = Source {
    name: "shoal-2019",
    title: "Shrivastav et al., Shoal: A Network Architecture for Disaggregated Racks, NSDI 2019",
    link: "https://www.usenix.org/conference/nsdi19/presentation/shrivastav",
    notes: include_str!("shoal-2019.md"),
};

/// of a node, to the circuits and from them
pub const LINK: Link = Link::new(Speed::gbps(100), Duration::from_ps(1));

pub const SHOAL: Config = Config {
    nodes: 512,
    slot: Duration::from_ps(5_632),
    guard: Duration::from_ps(512),
    cell_size: 64,
    header_size: 8,
    slow_start: None,
};
