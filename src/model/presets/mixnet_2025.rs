#![doc = include_str!("mixnet-2025.md")]

use super::Source;
use crate::kernel::Duration;

/// the paper
pub const SOURCE: Source = Source {
    name: "mixnet-2025",
    title: "Liao et al., MixNet: A Runtime Reconfigurable Optical-Electrical Fabric for Distributed Mixture-of-Experts Training, SIGCOMM 2025",
    link: "https://arxiv.org/abs/2501.03905",
    notes: include_str!("mixnet-2025.md"),
};

/// of the switch on the testbed, with its software
pub const RECONFIGURATION: Duration = Duration::from_us(41_440);
/// of a NIC on the testbed. for `Network::fiber`, whose receiver counts it as time to lock
pub const LINK_UP: Duration = Duration::from_ms(5_670);
/// in the simulations, where a link comes up at once
pub const SIMULATED_RECONFIGURATION: Duration = Duration::from_ms(25);
