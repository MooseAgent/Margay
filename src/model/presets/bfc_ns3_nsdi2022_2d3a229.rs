#![doc = include_str!("bfc-ns3-nsdi2022-2d3a229.md")]

use super::{Source, bfc_2022};
use crate::kernel::Duration;
use crate::model::program::bfc;
use crate::model::roce;

/// the simulator of the BFC authors
pub const SOURCE: Source = Source {
    name: "bfc-ns3-nsdi2022-2d3a229",
    title: "simulator of the BFC authors, prateshg/BFC_NS3_NSDI2022 at 2d3a229",
    link: "https://github.com/prateshg/BFC_NS3_NSDI2022/tree/2d3a229303a957d9a8b16ec5b63fea6bbf9d657a",
    notes: include_str!("bfc-ns3-nsdi2022-2d3a229.md"),
};

pub const BFC: bfc::Config = bfc::Config {
    first_class: 1,
    pause_threshold: Duration::from_us(3),
    pause_single: false,
    sticky_time: Duration::from_us(6),
    flow_table_entries: 7_200,
};

/// packets of 1,000 bytes, headers included
pub const ROCE: roce::Config = roce::Config {
    mss: 1_000,
    header_size: 0,
    ack_size: 30,
    ..bfc_2022::ROCE
};
