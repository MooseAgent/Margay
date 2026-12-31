#![doc = include_str!("mission-apollo-2022.md")]

use super::Source;
use crate::kernel::Duration;

/// the paper
pub const SOURCE: Source = Source {
    name: "mission-apollo-2022",
    title: "Urata et al., Mission Apollo: Landing Optical Circuit Switching at Datacenter Scale, 2022",
    link: "https://arxiv.org/abs/2208.10041",
    notes: include_str!("mission-apollo-2022.md"),
};

/// of the switches on sale, the slower ones
pub const RECONFIGURATION: Duration = Duration::from_ms(20);
