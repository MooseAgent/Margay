#![doc = include_str!("bolt-2023.md")]

use super::Source;
use crate::kernel::Duration;
use crate::model::Rate;
use crate::model::port::Speed;
use crate::model::{program, roce};

/// the paper
pub const SOURCE: Source = Source {
    name: "bolt-2023",
    title: "Arslan et al., Bolt: Sub-RTT Congestion Control for Ultra-Low Latency, NSDI 2023",
    link: "https://www.usenix.org/conference/nsdi23/presentation/arslan",
    notes: include_str!("bolt-2023.md"),
};

pub const SPEED: Speed = Speed::gbps(100);
/// of the star
pub const STAR_RTT: Duration = Duration::from_us(5);
/// of the dumbbell
pub const DUMBBELL_RTT: Duration = Duration::from_us(8);

/// bytes of a full packet
pub const PACKET_SIZE: u32 = 1_500;
/// Ethernet, IPv4, UDP and Bolt
pub const HEADER_SIZE: u32 = 18 + 20 + 8 + 9;
/// an ACK or a notification: the shortest frame of Ethernet
pub const ACK_SIZE: u32 = 64;

/// at a host whose link has `speed`, with full packets of `mtu` bytes. a flow begins with a BDP
pub fn bolt(speed: Speed, base_rtt: Duration, mtu: u32) -> roce::bolt::Config {
    let line_rate = Rate::of(speed);
    roce::bolt::Config {
        line_rate,
        base_rtt,
        mtu,
        mss: mtu - HEADER_SIZE,
        initial_window: line_rate.bytes(base_rtt).div_ceil(mtu.into()) as u32,
    }
}

/// at a switch. notifications go in class 0
pub const fn switch(mtu: u32) -> program::bolt::Config {
    program::bolt::Config {
        congestion_threshold: mtu as u64,
        mtu,
        notification: (ACK_SIZE, 0),
        proactive_ramp_up: true,
        supply_matching: true,
    }
}
