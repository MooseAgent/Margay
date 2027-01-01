#![doc = include_str!("retcp-2020.md")]

use super::{Source, linux_6_18};
use crate::kernel::Duration;
use crate::model::port::Speed;
use crate::model::tcp::{Config, Recovery};

/// the paper
pub const SOURCE: Source = Source {
    name: "retcp-2020",
    title: "Mukerjee et al., Adapting TCP for Reconfigurable Datacenter Networks, NSDI 2020",
    link: "https://www.usenix.org/conference/nsdi20/presentation/mukerjee",
    notes: include_str!("retcp-2020.md"),
};

/// each has a circuit to every other once a week
pub const RACKS: u64 = 25;
pub const HOSTS_PER_RACK: u32 = 16;
/// of a host, and of a rack into the packet network
pub const HOST_SPEED: Speed = Speed::gbps(40);
pub const PACKET_SPEED: Speed = Speed::gbps(10);
pub const CIRCUIT_SPEED: Speed = Speed::gbps(80);
/// across one link of the packet network. there are two
pub const PACKET_DELAY: Duration = Duration::from_us(5);
/// across a circuit
pub const CIRCUIT_DELAY: Duration = Duration::from_us(30);
/// a circuit stays for a day. in the night after it there is none
pub const DAY: Duration = Duration::from_us(180);
pub const NIGHT: Duration = Duration::from_us(20);
/// packets a rack holds for another, and once it makes room
pub const VOQ_PACKETS: usize = 16;
pub const RESIZED_VOQ_PACKETS: usize = 50;
/// packets from which a rack marks them for DCTCP, with each of the two
pub const MARKING_THRESHOLDS: [usize; 2] = [10, 31];

/// Linux with jumbo frames
pub const TCP: Config = Config {
    mss: 8_948,
    header_size: 52,
    recovery: Recovery::Rack,
    delayed_ack: None,
    min_rto: Duration::from_ms(10),
    timer_margin: Duration::from_us(400),
    max_rto: Duration::from_s(6),
    ..linux_6_18::TCP
};
