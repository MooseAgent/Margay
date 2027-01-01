#![doc = include_str!("low-2000.md")]

use super::Source;
use crate::kernel::Duration;
use crate::model::port::Speed;
use crate::model::tcp::{Algorithm, Config, Vegas, vegas};

/// the paper
pub const SOURCE: Source = Source {
    name: "low-2000",
    title: "Low, Peterson and Wang, Understanding TCP Vegas: A Duality Model, Princeton TR-628-00, 2000",
    link: "https://www.cs.princeton.edu/techreports/2000/628.pdf",
    notes: include_str!("low-2000.md"),
};

/// two segments queued by each flow
pub const VEGAS: Algorithm = Algorithm::Vegas(Vegas::new(vegas::Config {
    alpha: 2,
    beta: 2,
    gamma: 1,
    rtt: vegas::Rtt::Mean,
}));
/// packets of 1 KB
pub const TCP: Config = Config {
    mss: 960,
    header_size: 40,
    ..Config::new(Duration::from_ms(200))
};
pub const HOST_SPEED: Speed = Speed::mbps(100);
/// 48 Mb/s, to a third of a nanosecond in a packet of 1,000 bytes
pub const BOTTLENECK_SPEED: Speed = Speed::per_byte(Duration::from_ps(166_667));
/// propagation both ways, of each flow
pub const BASE_RTTS: [Duration; 5] = [
    Duration::from_ms(15),
    Duration::from_ms(15),
    Duration::from_ms(20),
    Duration::from_ms(30),
    Duration::from_ms(40),
];
