#![doc = include_str!("opus-2026.md")]

use super::Source;
use crate::kernel::Duration;

/// the paper
pub const SOURCE: Source = Source {
    name: "opus-2026",
    title: "Ding et al., Photonic Rails in ML Datacenters with Opus, 2026",
    link: "https://arxiv.org/html/2602.12521v2",
    notes: include_str!("opus-2026.md"),
};

/// of the switch on the testbed
pub const RECONFIGURATION: Duration = Duration::from_ms(200);
/// of a NIC on the testbed. for `Network::fiber`, whose receiver counts it as time to lock
pub const LINK_UP: Duration = Duration::from_s(6);
/// without auto-negotiation
pub const LINK_UP_FIXED_SPEED: Duration = Duration::from_s(3);
