#![doc = include_str!("sird-2025.md")]

use super::Source;
use crate::kernel::Duration;
use crate::model::leaf_spine::LeafSpine;
use crate::model::port::{Link, MarkAt, Marking, Queue, Speed};
use crate::model::sird::Config;

/// the paper
pub const SOURCE: Source = Source {
    name: "sird-2025",
    title: "Prasopoulos et al., SIRD: A Sender-Informed, Receiver-Driven Datacenter Transport Protocol, NSDI 2025",
    link: "https://www.usenix.org/conference/nsdi25/presentation/prasopoulos",
    notes: include_str!("sird-2025.md"),
};

/// nothing is lost in it
pub const FABRIC: LeafSpine = LeafSpine {
    leaves: 9,
    spines: 4,
    hosts_per_leaf: 16,
    planes: 1,
    latency: Duration::ZERO,
    host_link: link(100, 1_250),
    fabric_link: link(400, 500),
    switch_queues: &[Queue {
        marking: Some(MARKING),
        ..Queue::new(u64::MAX)
    }; 2],
    host_queues: &[Queue::new(u64::MAX); 2],
};
/// `NThr`, at the links between leaves and spines
const MARKING: Marking = Marking {
    kmin: 82 * 1_500,
    kmax: 82 * 1_500,
    pmax: Marking::ALWAYS,
    at: MarkAt::Enqueue,
    last_hop: false,
};

const fn link(gbps: u64, ns: u64) -> Link {
    Link {
        preamble: 8,
        ifg: 12,
        ..Link::new(Speed::gbps(gbps), Duration::from_ns(ns))
    }
}

/// bytes, as credit counts them
pub const BDP: u64 = 100_000;

pub const SIRD: Config = Config {
    mss: 1_458,
    header_size: 60,
    control_size: 64,
    wire_overhead: 20,
    line_rate: Speed::gbps(100),
    bdp: BDP,
    max_credit: BDP * 3 / 2,
    unscheduled_threshold: BDP,
    sender_threshold: 33 * 1_458,
    gain: 0.08,
    min_sender_limit: BDP / 10,
    min_network_limit: BDP * 3 / 100,
    every_packet: true,
    unscheduled_class: 0,
    scheduled_class: 1,
    resend_timeout: Some(Duration::from_ms(2)),
};
