#![doc = include_str!("flowbender-2014.md")]

use super::{Source, dctcp_2010};
use crate::kernel::Duration;
use crate::model::paths::Repathing;
use crate::model::port::{Link, MarkAt, Marking, Speed};
use crate::model::tcp::{Config, Dctcp, EcnMode};

/// the paper
pub const SOURCE: Source = Source {
    name: "flowbender-2014",
    title: "Kabbani et al., FlowBender: Flow-level Adaptive Routing for Improved Latency and Throughput in Datacenter Networks, CoNEXT 2014",
    link: "https://doi.org/10.1145/2674005.2674985",
    notes: include_str!("flowbender-2014.md"),
};

/// T, N, and a new path at once after an RTO
pub const FLOWBENDER: Repathing = Repathing {
    congestion_threshold: 50_000,
    rounds: 1,
    idle_rounds: 1,
    suspend_after_rto: Duration::ZERO,
};

pub const TCP: Config = Config {
    protective_reroute: true,
    ecn: EcnMode::Dctcp(Dctcp {
        shift_g: 4,
        ..dctcp_2010::DCTCP
    }),
    ..Config::new(Duration::from_ms(10))
};

pub const MARKING: Marking = Marking {
    kmin: 90_000,
    kmax: 90_000,
    pmax: Marking::ALWAYS,
    at: MarkAt::Enqueue,
    last_hop: true,
};

/// between two pods, each through a core switch of its own
pub const PATHS: u32 = 8;
/// between switches
pub const FABRIC_LINK: Link = Link::new(Speed::gbps(10), Duration::ZERO);
/// to a server, with what the server takes for a packet
pub const HOST_LINK: Link = Link::new(Speed::gbps(10), Duration::from_us(20));
pub const LATENCY: Duration = Duration::from_us(1);
