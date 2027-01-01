#![doc = include_str!("abm-2022.md")]

use super::Source;
use crate::kernel::Duration;
use crate::model::buffer::Alpha;
use crate::model::leaf_spine::LeafSpine;
use crate::model::port::{Link, Queue, RoundRobin, Speed};
use crate::model::program::abm::Config;
use crate::model::tcp::Header;
use std::sync::Arc;

/// the paper
pub const SOURCE: Source = Source {
    name: "abm-2022",
    title: "Addanki et al., ABM: Active Buffer Management in Datacenters, SIGCOMM 2022",
    link: "https://doi.org/10.1145/3544216.3544252",
    notes: include_str!("abm-2022.md"),
};

pub const LINK: Link = Link::new(Speed::gbps(10), Duration::from_us(10));
/// ACKs and data take turns at a switch, which has a shared buffer besides, and are in one queue
/// at a host
pub const FABRIC: LeafSpine = LeafSpine {
    leaves: 8,
    spines: 8,
    hosts_per_leaf: 32,
    planes: 1,
    latency: Duration::ZERO,
    host_link: LINK,
    fabric_link: LINK,
    switch_queues: &QUEUES,
    host_queues: &[Queue::new(u64::MAX)],
};
const QUEUES: [Queue; 2] = [Queue {
    round_robin: Some(RoundRobin::Packet),
    ..Queue::new(u64::MAX)
}; 2];
pub const BASE_RTT: Duration = Duration::from_us(80);
/// of a switch
pub const BUFFER_SIZE: u64 = 3_932_160;

/// for TCP with ACKs in class 0 and data in class 1
pub fn abm() -> Config<Header> {
    Config {
        alphas: Arc::new([Alpha::new(1, 2); 2]),
        is_unscheduled: |segment| match segment {
            Header::Data { seq, .. } => *seq < 100_000,
            Header::Ack { .. } | Header::Paths(_) => true,
        },
        unscheduled_alpha: Alpha::new(64, 1),
        interval: BASE_RTT,
        congested: |queued, threshold| 1_024 * u64::from(queued * 10 >= threshold * 9),
    }
}
