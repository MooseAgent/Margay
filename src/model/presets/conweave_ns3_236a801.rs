#![doc = include_str!("conweave-ns3-236a801.md")]

use super::{Source, hpcc_2019, irn_2018};
use crate::kernel::Duration;
use crate::model::buffer::{Alpha, Buffer, Pfc, Xoff};
use crate::model::classes::Classes;
use crate::model::leaf_spine::LeafSpine;
use crate::model::port::{Link, Marking, Queue, Speed};
use crate::model::program::{conga, conweave};
use crate::model::rate::Rate;
use crate::model::roce::{Config, Irn, dcqcn};
use crate::model::workload::FlowSizeCdf;

/// the simulator
pub const SOURCE: Source = Source {
    name: "conweave-ns3-236a801",
    title: "conweave-ns3 at commit 236a801, the simulator of ConWeave (SIGCOMM 2023)",
    link: "https://github.com/conweave-project/conweave-ns3/tree/236a801",
    notes: include_str!("conweave-ns3-236a801.md"),
};

pub const LINK: Link = Link::new(Speed::gbps(100), Duration::from_us(1));
/// class 0 is for ACKs. a switch has a shared buffer besides
pub const FABRIC: LeafSpine = LeafSpine {
    leaves: 8,
    spines: 8,
    hosts_per_leaf: 16,
    planes: 1,
    latency: Duration::ZERO,
    host_link: LINK,
    fabric_link: LINK,
    switch_queues: &[Queue::new(u64::MAX); 2],
    host_queues: &[Queue::new(u64::MAX); 2],
};

pub const ROCE: Config = Config {
    nack_interval: Duration::from_us(4),
    cnp_with_nack: true,
    rto: Some(Duration::from_ms(4)),
    ..hpcc_2019::roce(48, 60, false, true)
};

pub const IRN: Config = Config {
    nack_interval: ROCE.nack_interval,
    cnp_with_nack: true,
    irn: Some(Irn {
        bdp_cap: 104,
        rto_low_packets: 4,
        rto_low: Duration::from_us(100),
    }),
    ..irn_2018::IRN
};

/// what the queues of a leaf share of `size` bytes, without PFC
pub const fn lossy(size: u64) -> Buffer {
    Buffer {
        alpha: Some(Alpha::new(1, 1)),
        ..Buffer::new(size - 24 * 8 * 1_048)
    }
}

/// and with it
pub const fn lossless(size: u64) -> Buffer {
    Buffer {
        pfc: Some(Pfc {
            classes: Classes::of(&[1]),
            xoff: Xoff::Free(Alpha::new(1, 16)),
            xon_offset: 0,
        }),
        ..Buffer::new(size - 24 * (8 * 1_048 + 27_096))
    }
}

pub const DCQCN: dcqcn::Config = dcqcn::Config {
    additive_increase: Rate::mbps(40),
    hyper_increase: Rate::mbps(100),
    ..hpcc_2019::dcqcn(Rate::of(LINK.speed))
};

pub const MARKING: Marking = Marking {
    kmin: 100_000,
    kmax: 400_000,
    ..hpcc_2019::marking(100)
};

/// for `FABRIC`
pub const CONWEAVE: conweave::Config = conweave::Config {
    classes: Classes::of(&[1]),
    paths: FABRIC.spines,
    reply: Duration::from_us(8),
    inactive: Duration::from_us(300),
    path_busy: Duration::from_us(16),
    resume_extra: Duration::from_us(16),
    resume_default: Duration::from_us(200),
    control_class: 0,
    control_size: 64,
};

pub const CONGA: conga::Config = conga::Config {
    period: Duration::from_us(50),
    share: 200_000,
    bits: 3,
    aging_time: Duration::from_us(500),
};
/// the pause after which CONGA and LetFlow begin a flowlet
pub const FLOWLET_GAP: Duration = Duration::from_us(100);

pub const ALI_STORAGE: FlowSizeCdf<'static> = FlowSizeCdf::read(&[
    (0, 0),
    (4_000, 2_293),
    (8_000, 6_921),
    (16_000, 8_061),
    (32_000, 9_047),
    (64_000, 9_353),
    (128_000, 9_677),
    (256_000, 9_753),
    (2_000_000, 10_000),
]);
