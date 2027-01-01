#![doc = include_str!("opera-sim-c098613.md")]

use super::Source;
use crate::kernel::Duration;
use crate::model::ndp::Config;
use crate::model::port::{Queue, Speed, Trimming};
use crate::model::rotor_lb;

/// the simulator
pub const SOURCE: Source = Source {
    name: "opera-sim-c098613",
    title: "opera-sim at commit c098613, the simulator of the Opera paper",
    link: "https://github.com/TritonNetworking/opera-sim/tree/c0986138",
    notes: include_str!("opera-sim-c098613.md"),
};

/// of every link
pub const SPEED: Speed = Speed::gbps(10);
/// from one rack to the next, through a circuit switch
pub const DELAY: Duration = Duration::from_ns(500);
/// before a circuit ends, no packet is sent that would cross it
pub const GUARD: Duration = Duration::from_ps(48_800_000 + 1_700_000);
pub const RECONFIGURATION: Duration = Duration::from_us(10);
/// of a packet, header included
const PACKET: u32 = 1_500;

pub const fn ndp(initial_window: u32) -> Config {
    Config {
        mss: PACKET - 64,
        header_size: 64,
        initial_window,
        pull_interval: SPEED.time(PACKET as u64 - 64),
        class: 1,
    }
}

/// for bulk flows, over one hop alone
pub const ROTOR_LB: rotor_lb::Config = rotor_lb::Config {
    mss: PACKET - 64,
    header_size: 64,
    line_rate: SPEED,
    guard: Duration::from_ps(1_700_000),
    indirect: false,
    answer_delay: Duration::from_us(5),
    class: 1,
    control_class: 0,
};

/// of a port that faces the network: headers and control, then data
pub const QUEUES: [Queue; 2] = [
    Queue::new(8 * PACKET as u64),
    Queue {
        trimming: Some(Trimming {
            size: 64,
            class: 0,
            newest: true,
            last_hop: false,
        }),
        ..Queue::new(8 * PACKET as u64)
    },
];
