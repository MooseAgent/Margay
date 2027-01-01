#![doc = include_str!("hpcc-2019.md")]

use super::Source;
use super::ns3_datacenter_4dd55d8 as fork;
use crate::kernel::Duration;
use crate::model::Rate;
use crate::model::buffer::Buffer;
use crate::model::port::{MarkAt, Marking};
use crate::model::roce::{Config, dcqcn, dctcp, hpcc, timely};
use crate::model::workload::FlowSizeCdf;

/// the repository of the paper's authors
pub const SOURCE: Source = Source {
    name: "hpcc-2019",
    title: "Li et al., HPCC: High Precision Congestion Control, SIGCOMM 2019: the simulator its authors published",
    link: "https://github.com/alibaba-edu/High-Precision-Congestion-Control",
    notes: include_str!("hpcc-2019.md"),
};

/// flow sizes of a web search cluster, as the DCTCP paper measured it
pub const WEB_SEARCH: FlowSizeCdf<'static> = FlowSizeCdf::read(&[
    (0, 0),
    (10_000, 1_500),
    (20_000, 2_000),
    (30_000, 3_000),
    (50_000, 4_000),
    (80_000, 5_300),
    (200_000, 6_000),
    (1_000_000, 7_000),
    (2_000_000, 8_000),
    (5_000_000, 9_000),
    (10_000_000, 9_700),
    (30_000_000, 10_000),
]);

/// flow sizes of a Hadoop cluster at Facebook
pub const HADOOP: FlowSizeCdf<'static> = FlowSizeCdf::read(&[
    (0, 0),
    (100, 100),
    (200, 200),
    (300, 500),
    (350, 1_500),
    (400, 2_000),
    (500, 3_000),
    (600, 4_000),
    (700, 5_000),
    (1_000, 6_000),
    (2_000, 6_700),
    (7_000, 7_000),
    (30_000, 7_200),
    (50_000, 8_200),
    (80_000, 8_700),
    (120_000, 9_000),
    (300_000, 9_500),
    (1_000_000, 9_750),
    (2_000_000, 9_900),
    (10_000_000, 10_000),
]);

/// `line` is that of a NIC. rates below grow with it, and are given at 25 Gb/s
const fn scaled(mbps_at_25g: u64, line_rate: Rate) -> Rate {
    Rate(Rate::mbps(mbps_at_25g).0 / 25 * (line_rate.0 / 1_000_000_000))
}

/// `hp`. `base_rtt`: the longest of the network, for one packet and no ACK
pub const fn hpcc(line_rate: Rate, base_rtt: Duration) -> hpcc::Config {
    hpcc::Config {
        line_rate,
        min_rate: fork::MIN_RATE,
        base_rtt,
        target_utilization: 0.95,
        max_stage: 0,
        additive_increase: scaled(10, line_rate),
    }
}

/// `dcqcn`: with the timers of a NIC, and no window
pub const fn dcqcn(line_rate: Rate) -> dcqcn::Config {
    dcqcn::Config {
        line_rate,
        min_rate: fork::MIN_RATE,
        gain: 0.003_906_25,
        alpha_interval: Duration::from_us(1),
        cut: dcqcn::Cut::Every(Duration::from_us(4)),
        clamp_target: false,
        increase_timer: Duration::from_us(300),
        byte_counter: None,
        fast_recovery_steps: 1,
        additive_increase: scaled(5, line_rate),
        hyper_increase: scaled(50, line_rate),
        window_rtt: None,
    }
}

/// `timely`: no window
pub const fn timely(line_rate: Rate) -> timely::Config {
    timely::Config {
        additive_increase: scaled(25, line_rate),
        hyper_increase: scaled(125, line_rate),
        window_rtt: None,
        ..fork::timely(line_rate)
    }
}

/// `dctcp`: a packet more each round trip of 13 us
pub const fn dctcp(line_rate: Rate, base_rtt: Duration) -> dctcp::Config {
    dctcp::Config {
        line_rate,
        min_rate: fork::MIN_RATE,
        mss: fork::MSS,
        gain: 0.0625,
        additive_increase: Rate::mbps(615),
        window_rtt: Some(base_rtt),
    }
}

/// the class of ACKs is ahead of data for DCQCN and TIMELY, and the same for the others
pub const fn roce(header: u32, ack_size: u32, reschedule: bool, acks_first: bool) -> Config {
    Config {
        ack_class: if acks_first { 0 } else { 1 },
        ..fork::roce(header, ack_size, reschedule)
    }
}

/// at a port of `gbps`: 100 kB and 400 kB at 25 Gb/s, with Pmax 0.2
pub const fn marking(gbps: u64) -> Marking {
    fork::marking(gbps)
}

/// for DCTCP: 30 kB at 10 Gb/s
pub const fn dctcp_marking(gbps: u64) -> Marking {
    Marking {
        kmin: 3_000 * gbps,
        kmax: 3_000 * gbps,
        pmax: Marking::ALWAYS,
        at: MarkAt::Dequeue,
        last_hop: true,
    }
}

/// 32 MiB where NICs have 100 Gb/s
pub const fn buffer(gbps: u64) -> Buffer {
    Buffer {
        size: gbps * 16 / 50 * (1 << 20),
        ..fork::buffer(0)
    }
}
