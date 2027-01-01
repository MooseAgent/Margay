#![doc = include_str!("linkguardian-2023.md")]

use super::Source;
use super::ieee_802_3dj_2026::ethernet;
use crate::kernel::Duration;
use crate::model::port::Link;
use crate::model::program::linkguardian::{Config, Reordering};

pub const SOURCE: Source = Source {
    name: "linkguardian-2023",
    title: "Joshi et al., Masking Corruption Packet Losses in Datacenter Networks with \
            Link-local Retransmission, SIGCOMM 2023",
    link: "https://doi.org/10.1145/3603269.3604853",
    notes: include_str!("linkguardian-2023.md"),
};

/// from one switch to the other, pipelines and all
pub const DELAY: Duration = Duration::from_ns(740);

/// of the buffer of a Tofino
const CELL: u64 = 80;

/// for a link of 100 Gb/s
pub const REORDERING_100G: Reordering = Reordering {
    timeout: Duration::from_us(7),
    pause_threshold: 500 * CELL,
    resume_threshold: 460 * CELL,
};

pub const REORDERING_25G: Reordering = Reordering {
    timeout: Duration::from_ns(7_500),
    pause_threshold: 537 * CELL,
    resume_threshold: 497 * CELL,
};

pub const REORDERING_10G: Reordering = Reordering {
    timeout: Duration::from_ns(13_500),
    pause_threshold: 662 * CELL,
    resume_threshold: 622 * CELL,
};

/// for a link of 100 Gb/s that loses 1 packet in 10,000 or fewer. class 1 is protected
pub const LINKGUARDIAN: Config = Config {
    copies: 1,
    loopback: LOOPBACK,
    reordering: Some(REORDERING_100G),
    dummies: 3,
    header_size: 3,
    control_size: 64,
    first_class: 0,
    last_class: 2,
};

pub const LOOPBACK: Link = ethernet(100, Duration::from_ns(1_110));
