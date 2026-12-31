#![doc = include_str!("ipronics-one-32.md")]

use super::Source;
use crate::kernel::Duration;

/// the release of the product
pub const SOURCE: Source = Source {
    name: "ipronics-one-32",
    title: "iPronics ONE-32, a silicon photonics optical circuit switch",
    link: "https://manilatimes.net/2025/03/31/tmt-newswire/globenewswire/ipronics-unveils-worlds-first-silicon-photonics-optical-circuit-switch-for-ai-driven-data-centers-optical-network-transformation/2083411",
    notes: include_str!("ipronics-one-32.md"),
};

/// the most that it takes
pub const RECONFIGURATION: Duration = Duration::from_us(300);
