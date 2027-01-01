#![doc = include_str!("reverie-2024.md")]

use super::{Source, ns3_datacenter_4dd55d8 as ns3};
use crate::kernel::Duration;
use crate::model::Rate;
use crate::model::buffer::Alpha;
use crate::model::classes::Classes;
use crate::model::leaf_spine::LeafSpine;
use crate::model::port::{Link, Queue, RoundRobin, Speed};
use crate::model::program::mmu::{Config, Sharing};
use crate::model::roce::{self, dcqcn};
use crate::model::tcp::{self, Header, Recovery};

/// the paper
pub const SOURCE: Source = Source {
    name: "reverie-2024",
    title: "Addanki et al., Reverie: Low Pass Filter-Based Switch Buffer Sharing for Datacenters with RDMA and TCP Traffic, NSDI 2024",
    link: "https://www.usenix.org/conference/nsdi24/presentation/addanki-reverie",
    notes: include_str!("reverie-2024.md"),
};

pub const FABRIC: LeafSpine = LeafSpine {
    leaves: 16,
    spines: 4,
    hosts_per_leaf: 16,
    planes: 1,
    latency: Duration::ZERO,
    host_link: LINK,
    fabric_link: LINK,
    switch_queues: &QUEUES,
    host_queues: &QUEUES,
};
/// of a host, and between switches
pub const LINK: Link = Link::new(Speed::gbps(25), Duration::from_us(2));
/// of the longest path, with the transmission of a packet
pub const BASE_RTT: Duration = Duration::from_ns(17_280);

/// traffic classes
pub const TCP_CLASS: u8 = 1;
pub const RDMA_CLASS: u8 = 3;

/// of every port. class 0 goes first, and the others take turns
pub const QUEUES: [Queue; 4] = {
    let turns = Queue {
        round_robin: Some(RoundRobin::Packet),
        marking: Some(ns3::marking(25)),
        ..Queue::new(u64::MAX)
    };
    [Queue::new(u64::MAX), turns, turns, turns]
};

pub fn reverie<H>() -> Config<H> {
    Config {
        size: 2_560_000,
        lossless: Classes::of(&[2, RDMA_CLASS]),
        lossy: Classes::of(&[TCP_CLASS]),
        headroom: 18_456,
        alpha: Alpha::new(1, 1),
        is_unscheduled: |_| false,
        unscheduled_alpha: Alpha::new(1_024, 1),
        sharing: Sharing::Reverie {
            gamma: 0.999,
            congested: 20_480,
        },
        xon_offset: 2_496,
        xon: 1_248,
    }
}

/// what the paper compares with
pub fn sonic<H>() -> Config<H> {
    Config {
        sharing: Sharing::Sonic {
            lossy: Alpha::new(4, 5),
        },
        ..reverie()
    }
}

/// what the authors' program gives `unscheduled_alpha` under Reverie, and the paper does not
/// mention: the first 100 packets of a TCP flow
pub fn is_unscheduled(segment: &Header) -> bool {
    matches!(segment, Header::Data { seq, .. } if *seq < 100_000)
}

/// RoCEv2 and its DCQCN
pub const ROCE: roce::Config = roce::Config {
    class: RDMA_CLASS,
    ack_class: RDMA_CLASS,
    ..ns3::roce(ns3::HEADER_SIZE, ns3::ACK_SIZE, false)
};
pub const DCQCN: dcqcn::Config = dcqcn::Config {
    window_rtt: None,
    ..ns3::dcqcn(Rate::gbps(25))
};

/// TCP, for CUBIC
pub const TCP: tcp::Config = tcp::Config {
    mss: 1_000,
    header_size: 66,
    initial_window: 55,
    handshake_rtt: Some(BASE_RTT),
    recovery: Recovery::Sack,
    class: TCP_CLASS,
    ..tcp::Config::new(Duration::from_ms(1))
};
