#![doc = include_str!("bfc-2022.md")]

use super::{Source, hpcc_2019};
use crate::kernel::Duration;
use crate::model::buffer::Buffer;
use crate::model::leaf_spine::LeafSpine;
use crate::model::port::{Link, Queue, RoundRobin, Speed};
use crate::model::program::bfc;
use crate::model::roce;

/// the paper
pub const SOURCE: Source = Source {
    name: "bfc-2022",
    title: "Goyal et al., Backpressure Flow Control, NSDI 2022",
    link: "https://www.usenix.org/conference/nsdi22/presentation/goyal",
    notes: include_str!("bfc-2022.md"),
};

pub const LINK: Link = Link::new(Speed::gbps(100), Duration::from_us(1));
pub const FABRIC: LeafSpine = LeafSpine {
    leaves: 8,
    spines: 8,
    hosts_per_leaf: 16,
    planes: 1,
    latency: Duration::ZERO,
    host_link: LINK,
    fabric_link: LINK,
    switch_queues: &queues(ROCE.mss + ROCE.header_size),
    host_queues: &queues(ROCE.mss + ROCE.header_size),
};
/// of the longest path
pub const BASE_RTT: Duration = Duration::from_us(8);
/// of a switch
pub const BUFFER: Buffer = Buffer::new(12_000_000);

const HOP_RTT: Duration = Duration::from_us(2);
/// of a port, one of them for ACKs
const QUEUES: usize = 32;

/// class 0 goes first. the others share the link by deficit round robin
pub const fn queues(packet: u32) -> [Queue; QUEUES] {
    let mut queues = [Queue::new(u64::MAX); QUEUES];
    let mut class = 1;
    while class < QUEUES {
        queues[class].round_robin = Some(RoundRobin::Deficit(packet));
        class += 1;
    }
    queues
}

pub const BFC: bfc::Config = bfc::Config {
    first_class: 1,
    pause_threshold: HOP_RTT,
    pause_single: true,
    sticky_time: Duration::from_us(4),
    flow_table_entries: 100 * QUEUES,
};

/// go-back-N. a flow is in one of the 31 queues of its host's NIC
pub const ROCE: roce::Config = roce::Config {
    classes: QUEUES as u8 - 1,
    ..hpcc_2019::roce(48, 60, false, true)
};
