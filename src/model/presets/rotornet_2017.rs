#![doc = include_str!("rotornet-2017.md")]

use super::Source;
use crate::kernel::Duration;
use crate::model::port::{Link, Speed};
use crate::model::rotor_lb::Config;

/// the paper
pub const SOURCE: Source = Source {
    name: "rotornet-2017",
    title: "Mellette et al., RotorNet: A Scalable, Low-Complexity, Optical Datacenter Network, SIGCOMM 2017",
    link: "https://leed.sysnet.ucsd.edu/papers/RotorNet.pdf",
    notes: include_str!("rotornet-2017.md"),
};

/// of a host, and to a rotor switch
pub const LINK: Link = Link::new(Speed::gbps(100), Duration::from_ns(500));
/// from one matching to the next, and how much of it is dark
pub const SLOT: Duration = Duration::from_us(200);
pub const RECONFIGURATION: Duration = Duration::from_us(20);

pub const ROTOR_LB: Config = Config {
    mss: 1_436,
    header_size: 64,
    line_rate: LINK.speed,
    guard: Duration::from_us(3),
    indirect: true,
    answer_delay: Duration::from_us(2),
    class: 1,
    control_class: 0,
};
