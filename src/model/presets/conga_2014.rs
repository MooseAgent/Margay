#![doc = include_str!("conga-2014.md")]

use super::Source;
use crate::kernel::Duration;
use crate::model::program::conga::Config;

/// the paper
pub const SOURCE: Source = Source {
    name: "conga-2014",
    title: "Alizadeh et al., CONGA: Distributed Congestion-Aware Load Balancing for Datacenters, SIGCOMM 2014",
    link: "https://people.csail.mit.edu/alizadeh/papers/conga-sigcomm14.pdf",
    notes: include_str!("conga-2014.md"),
};

pub const CONGA: Config = Config {
    period: Duration::from_us(32),
    share: 200_000,
    bits: 3,
    aging_time: Duration::from_ms(10),
};
/// Tfl: a pause between flowlets
pub const FLOWLET_GAP: Duration = Duration::from_us(500);
/// entries of the flowlet table
pub const FLOWLETS: usize = 1 << 16;
