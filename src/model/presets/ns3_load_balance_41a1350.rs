#![doc = include_str!("ns3-load-balance-41a1350.md")]

use super::Source;
use crate::kernel::Duration;
use crate::model::port::{MarkAt, Marking, Queue, Speed};
use crate::model::program::conga;
use crate::model::tcp::{Algorithm, Config, Dctcp, EcnMode, Handshake, Increase, Reduction, Reno};

/// the simulator
pub const SOURCE: Source = Source {
    name: "ns3-load-balance-41a1350",
    title: "ns3-load-balance at commit 41a1350, the ns-3 of the Hermes authors",
    link: "https://github.com/snowzjx/ns3-load-balance/tree/41a13506",
    notes: include_str!("ns3-load-balance-41a1350.md"),
};

pub const SPEED: Speed = Speed::gbps(10);
/// of a link in its asymmetric topologies
pub const SLOW_SPEED: Speed = Speed::gbps(2);
/// of every link
pub const DELAY: Duration = Duration::from_us(10);
/// of a segment, and of a packet with TCP, IP and PPP headers
const MSS: u32 = 1_400;
const HEADER_SIZE: u32 = 54;
/// packets that wait at the device, before the queue that marks
const DEVICE: u64 = 10 * (MSS + HEADER_SIZE) as u64;

/// of every port, those of hosts too
pub const QUEUES: [Queue; 1] = [Queue {
    marking: Some(Marking {
        kmin: 65 * MSS as u64 + DEVICE,
        kmax: 65 * MSS as u64 + DEVICE,
        pmax: Marking::ALWAYS,
        at: MarkAt::Enqueue,
        last_hop: true,
    }),
    ..Queue::new(600 * MSS as u64 + DEVICE)
}];

pub const TCP: Config = Config {
    mss: MSS,
    header_size: HEADER_SIZE,
    initial_window: 10,
    handshake: Some(Handshake {
        timeout: Duration::from_ms(5),
        max_syns: 6,
    }),
    max_burst: Some(2),
    limited_transmit: true,
    ack_duplicates: false,
    ecn: EcnMode::Dctcp(Dctcp {
        shift_g: 4,
        initial_alpha: 1_024,
        reduction: Reduction::Cwr,
        min_cwnd: 1,
        whole_segments: false,
    }),
    ..Config::new(Duration::from_ms(5))
};
pub const RENO: Algorithm = Algorithm::Reno(Reno::new(Increase::PerAck, 1));

pub const CONGA: conga::Config = conga::Config {
    period: Duration::from_us(30),
    share: 200_000,
    bits: 3,
    aging_time: Duration::from_ms(10),
};
/// margay's: entries of a flowlet table
pub const FLOWLETS: usize = 1 << 16;
