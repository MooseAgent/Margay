#![doc = include_str!("homa-2018.md")]

use super::Source;
use crate::kernel::Duration;
use crate::model::homa::Config;
use crate::model::leaf_spine::LeafSpine;
use crate::model::port::{Link, Queue, Speed};
use std::sync::Arc;

/// the paper
pub const SOURCE: Source = Source {
    name: "homa-2018",
    title: "Montazeri et al., Homa: A Receiver-Driven Low-Latency Transport Protocol Using Network Priorities, SIGCOMM 2018",
    link: "https://doi.org/10.1145/3230543.3230564",
    notes: include_str!("homa-2018.md"),
};

/// a leaf for each rack. each link to a host has half of what software and NICs take of the way
/// from host to host, and half of a switch. each of the others has one switch
pub const FABRIC: LeafSpine = LeafSpine {
    leaves: 9,
    spines: 4,
    hosts_per_leaf: 16,
    planes: 1,
    latency: Duration::ZERO,
    host_link: link(10, 875),
    fabric_link: link(40, 250),
    switch_queues: &QUEUES,
    host_queues: &QUEUES,
};
const QUEUES: [Queue; 8] = [Queue::new(u64::MAX); 8];

const fn link(gbps: u64, ns: u64) -> Link {
    Link {
        preamble: 8,
        ifg: 12,
        ..Link::new(Speed::gbps(gbps), Duration::from_ns(ns))
    }
}

/// how many of the eight classes are for scheduled packets, for workloads W1 to W5
pub const SCHEDULED_CLASSES: [u8; 5] = [1, 3, 4, 7, 7];

/// with one class for unscheduled packets, until `Config::balance` divides them for a workload
pub fn homa(scheduled: u8) -> Config {
    Config {
        mss: 1_442,
        header_size: 76,
        control_size: 64,
        unscheduled_bytes: 9_328,
        rtt_bytes: 9_328,
        cutoffs: Arc::default(),
        by_bytes_left: false,
        scheduled_classes: scheduled,
        resend_timeout: Some(Duration::from_ms(2)),
    }
}
