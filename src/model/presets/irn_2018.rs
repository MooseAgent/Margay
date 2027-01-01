#![doc = include_str!("irn-2018.md")]

use super::{Source, hpcc_2019};
use crate::kernel::Duration;
use crate::model::buffer::{Alpha, Buffer, Pfc, Xoff};
use crate::model::classes::Classes;
use crate::model::fat_tree::FatTree;
use crate::model::port::{Link, Queue, Speed};
use crate::model::roce::{Config, Irn};
use crate::model::workload::FlowSizeCdf;

/// the paper
pub const SOURCE: Source = Source {
    name: "irn-2018",
    title: "Mittal et al., Revisiting Network Support for RDMA, SIGCOMM 2018",
    link: "https://doi.org/10.1145/3230543.3230557",
    notes: include_str!("irn-2018.md"),
};

pub const LINK: Link = Link::new(Speed::gbps(40), Duration::from_us(2));
/// class 0 is for ACKs. a switch has a shared buffer besides
pub const FABRIC: FatTree = FatTree {
    k: 6,
    hosts_per_edge: 3,
    latency: Duration::ZERO,
    host_link: LINK,
    fabric_link: LINK,
    switch_queues: &[Queue::new(u64::MAX); 2],
    host_queues: &[Queue::new(u64::MAX); 2],
};
pub const BDP: u64 = 120_000;

/// RoCEv2 for a lossless class
pub const ROCE: Config = hpcc_2019::roce(48, 60, false, true);

pub const IRN: Config = Config {
    rto: Some(Duration::from_us(320)),
    irn: Some(Irn {
        bdp_cap: 110,
        rto_low_packets: 3,
        rto_low: Duration::from_us(100),
    }),
    ..ROCE
};

/// two BDPs for each of a switch's ports, as one buffer
pub const LOSSY: Buffer = Buffer {
    alpha: Some(Alpha::new(1, 1)),
    ..Buffer::new(2 * BDP * FABRIC.k as u64)
};

/// the same, with a pause for the port whose packets hold all but the BDP of its link, and
/// room for what comes after
pub const LOSSLESS: Buffer = Buffer {
    pfc: Some(Pfc {
        classes: Classes::of(&[1]),
        xoff: Xoff::Bytes(2 * BDP - BDP / 6),
        xon_offset: 0,
    }),
    ..Buffer::new((2 * BDP + 5_000) * FABRIC.k as u64)
};

pub const FLOW_SIZES: FlowSizeCdf<'static> = FlowSizeCdf::read(&[
    (0, 0),
    (1_000, 5_000),
    (200_000, 8_500),
    (3_000_000, 10_000),
]);
