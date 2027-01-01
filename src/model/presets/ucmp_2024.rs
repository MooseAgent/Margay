#![doc = include_str!("ucmp-2024.md")]

use super::{Source, linux_6_18};
use crate::kernel::Duration;
use crate::model::port::{Link, MarkAt, Marking, Queue, Speed, Trimming};
use crate::model::{ndp, rotor_lb, tcp};

pub const SOURCE: Source = Source {
    name: "ucmp-2024",
    title: "Li et al., Uniform-Cost Multi-Path Routing for Reconfigurable Data Center Networks, SIGCOMM 2024",
    link: "https://doi.org/10.1145/3651890.3672245",
    notes: include_str!("ucmp-2024.md"),
};

pub const TORS: u32 = 108;
pub const HOSTS_PER_TOR: u32 = 6;
pub const ROTORS: u32 = 6;
/// of every link. a rotor switch is halfway between two ToRs
pub const SPEED: Speed = Speed::gbps(100);
pub const FIBER: Link = Link::new(SPEED, Duration::from_ns(250));
/// from one matching to the next, and how much of it is dark
pub const SLOT: Duration = Duration::from_us(50);
pub const RECONFIGURATION: Duration = Duration::from_ns(10);
/// of `program::ucmp::Config`. of this 250 ns are the way to the rotor switch
pub const GUARD: Duration = Duration::from_ns(500);
pub const ALPHA: f64 = 0.5;

/// Opera sends no packet over a circuit that ends sooner: so long can 5 hops take
pub const OPERA_GUARD: Duration = Duration::from_ps(48_800_000);

const PACKET: u32 = 1_500;

/// class 0 has headers and control
pub const fn ndp(initial_window: u32) -> ndp::Config {
    ndp::Config {
        mss: PACKET - 64,
        header_size: 64,
        initial_window,
        pull_interval: SPEED.time(PACKET as u64 - 64),
        class: 1,
    }
}

pub const NDP_QUEUES: [Queue; 2] = [
    Queue::new(80 * PACKET as u64),
    Queue {
        trimming: Some(Trimming {
            size: 64,
            class: 0,
            newest: true,
            last_hop: false,
        }),
        ..Queue::new(80 * PACKET as u64)
    },
];

pub const TCP_DCTCP: tcp::Config = tcp::Config {
    min_rto: Duration::from_ms(5),
    delayed_ack: None,
    ..linux_6_18::TCP_DCTCP
};

pub const DCTCP_QUEUES: [Queue; 1] = [Queue {
    marking: Some(Marking {
        kmin: 65 * PACKET as u64,
        kmax: 65 * PACKET as u64,
        pmax: Marking::ALWAYS,
        at: MarkAt::Enqueue,
        last_hop: true,
    }),
    ..Queue::new(300 * PACKET as u64)
}];

pub const ROTOR_LB: rotor_lb::Config = rotor_lb::Config {
    mss: PACKET - 64,
    header_size: 64,
    line_rate: SPEED,
    guard: Duration::from_us(1),
    indirect: true,
    answer_delay: Duration::from_us(2),
    class: 1,
    control_class: 0,
};
