#![doc = include_str!("swing-2024.md")]

use super::Source;
use crate::kernel::Duration;
use crate::model::port::{Link, Queue, RoundRobin, Speed};
use crate::model::torus::Torus;

/// the paper, and the authors' simulator
pub const SOURCE: Source = Source {
    name: "swing-2024",
    title: "De Sensi et al., Swing: Short-cutting Rings for Higher Bandwidth Allreduce, NSDI 2024",
    link: "https://www.usenix.org/conference/nsdi24/presentation/de-sensi",
    notes: include_str!("swing-2024.md"),
};

pub const LINK: Link = Link::new(Speed::gbps(400), Duration::from_ns(100));

const VIRTUAL_CHANNEL: Queue = Queue {
    round_robin: Some(RoundRobin::Packet),
    ..Queue::new(u64::MAX)
};

/// for the program `DimensionOrder`. a switch at each host, which has a link to it for each of its
/// neighbors
pub const FABRIC: Torus = Torus {
    shape: &[64, 64],
    hosts_per_switch: 1,
    links_per_host: 4,
    latency: Duration::from_ns(300),
    host_link: LINK,
    fabric_link: LINK,
    switch_queues: &[VIRTUAL_CHANNEL; 2],
    host_queues: &[Queue::new(u64::MAX)],
};

/// bytes that a full packet carries
pub const PACKET_SIZE: u32 = 8_192;
/// a packet is so many bytes or a multiple of it. for `Network::cut_through` too
pub const FLIT: u32 = 256;
