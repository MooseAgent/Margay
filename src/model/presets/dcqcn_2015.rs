#![doc = include_str!("dcqcn-2015.md")]

use super::Source;
use crate::kernel::Duration;
use crate::model::Rate;
use crate::model::buffer::{Alpha, Buffer, Pfc, Xoff};
use crate::model::classes::Classes;
use crate::model::port::{MarkAt, Marking, Speed};
use crate::model::roce::{Config, dcqcn};

/// the paper
pub const SOURCE: Source = Source {
    name: "dcqcn-2015",
    title: "Zhu et al., Congestion Control for Large-Scale RDMA Deployments, SIGCOMM 2015",
    link: "https://doi.org/10.1145/2785956.2787484",
    notes: include_str!("dcqcn-2015.md"),
};

pub const SPEED: Speed = Speed::gbps(40);

/// RoCEv2 with an MTU of 1,024 bytes, data in a class that PFC pauses
pub const ROCE: Config = Config {
    mss: 1_024,
    header_size: 62,
    ack_size: 66,
    class: 1,
    classes: 1,
    ack_class: 0,
    ack_every: 1,
    nack_interval: Duration::from_us(500),
    cnp_with_nack: false,
    rto: None,
    irn: None,
    reschedule: false,
};

pub const DCQCN: dcqcn::Config = dcqcn::Config {
    line_rate: Rate::gbps(40),
    min_rate: Rate::mbps(10),
    gain: 0.003_906_25,
    alpha_interval: Duration::from_us(55),
    cut: dcqcn::Cut::OnCnp(Duration::from_us(50)),
    clamp_target: false,
    increase_timer: Duration::from_us(55),
    byte_counter: Some(10_000_000),
    fast_recovery_steps: 5,
    additive_increase: Rate::mbps(40),
    hyper_increase: Rate::mbps(400),
    window_rtt: None,
};

pub const MARKING: Marking = Marking {
    kmin: 5_000,
    kmax: 200_000,
    pmax: 10_000,
    at: MarkAt::Enqueue,
    last_hop: true,
};

/// of a switch: 12 MB without the headroom of 32 ports of 8 classes, 22.4 kB each. an
/// ingress port pauses when it holds as much as is free
pub const BUFFER: Buffer = Buffer {
    pfc: Some(Pfc {
        classes: Classes::of(&[1]),
        xoff: Xoff::Free(Alpha::new(1, 1)),
        xon_offset: 3_000,
    }),
    ..Buffer::new(12_000_000 - 32 * 8 * 22_400)
};
