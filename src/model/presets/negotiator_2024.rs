#![doc = include_str!("negotiator-2024.md")]

use super::{Source, hpcc_2019};
use crate::kernel::Duration;
use crate::model::negotiator::{Config, Fabric, Phase};
use crate::model::port::{Link, Speed};
use crate::model::rate::Rate;
use crate::model::workload::FlowSizeCdf;

pub const SOURCE: Source = Source {
    name: "negotiator-2024",
    title: "Liang et al., NegotiaToR: Towards A Simple Yet Effective On-demand Reconfigurable \
            Datacenter Network, SIGCOMM 2024",
    link: "https://doi.org/10.1145/3651890.3672222",
    notes: include_str!("negotiator-2024.md"),
};

/// from a ToR to an AWGR
pub const LINK: Link = Link::new(Speed::gbps(100), Duration::from_us(1));
/// of all servers of a ToR
pub const HOST_RATE: Rate = Rate::gbps(400);
pub const FLOW_SIZES: FlowSizeCdf<'static> = hpcc_2019::HADOOP;

const PIGGYBACK: u32 = 595;

/// 8 AWGRs of 128 ports
pub const PARALLEL: Config = Config {
    tors: 128,
    uplinks: 8,
    fabric: Fabric::Parallel,
    predefined: Phase {
        slots: 16,
        slot: Duration::from_ns(60),
        guard: Duration::from_ns(10),
        header_size: 30,
        payload_size: PIGGYBACK,
    },
    scheduled: Phase {
        slots: 30,
        slot: Duration::from_ns(90),
        guard: Duration::ZERO,
        header_size: 10,
        payload_size: 1_115,
    },
    request_threshold: 3 * PIGGYBACK as u64,
    demotion_thresholds: &[1_000, 10_000],
};

/// 64 AWGRs of 16 ports
pub const THIN_CLOS: Config = Config {
    fabric: Fabric::ThinClos(16),
    request_threshold: 2 * PIGGYBACK as u64,
    ..PARALLEL
};

/// `config` with no data in the predefined phase. the epoch stays as long
pub const fn without_piggybacking(config: Config) -> Config {
    Config {
        predefined: Phase {
            slot: Duration::from_ns(15),
            payload_size: 0,
            ..config.predefined
        },
        scheduled: Phase {
            slots: 38,
            ..config.scheduled
        },
        request_threshold: 0,
        ..config
    }
}
