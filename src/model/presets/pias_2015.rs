#![doc = include_str!("pias-2015.md")]

use super::{Source, pfabric_2013};
use crate::kernel::Duration;
use crate::model::port::{MarkAt, Marking, Queue};
use crate::model::tcp::{Config, IdleRestart};

/// the paper
pub const SOURCE: Source = Source {
    name: "pias-2015",
    title: "Bai et al., Information-Agnostic Flow Scheduling for Commodity Data Centers, NSDI 2015",
    link: "https://www.usenix.org/conference/nsdi15/technical-sessions/presentation/bai",
    notes: include_str!("pias-2015.md"),
};

/// what a host adds each time a packet enters or leaves it. the rest of the network is that of
/// `pfabric-2013`
pub const HOST_DELAY: Duration = Duration::from_us(20);

/// DCTCP as the paper compares with it
pub const TCP_DCTCP: Config = Config {
    initial_window: 70,
    persistent_connections: Some(IdleRestart::Ns2),
    receive_window: Some(239),
    min_rto: Duration::from_ms(2),
    max_rto: Duration::from_ms(2),
    ..pfabric_2013::TCP_DCTCP
};

/// of each class, under DCTCP and PIAS
pub const QUEUE: Queue = Queue {
    marking: Some(Marking {
        kmin: 97_500,
        kmax: 97_500,
        pmax: Marking::ALWAYS,
        at: MarkAt::Port,
        last_hop: true,
    }),
    ..Queue::new(360_000)
};

/// `Config::demotion` for eight classes at 50%, 60%, 70%, 80% and 90% load, with the flows of
/// `pfabric_2013::WEB_SEARCH` and of `DATA_MINING` there
pub const WEB_SEARCH_THRESHOLDS: [[u64; 7]; 5] = after([
    [1_059, 1_412, 1_643, 1_869, 2_008, 2_115, 2_184],
    [956, 1_381, 1_718, 2_028, 2_297, 2_551, 2_660],
    [999, 1_305, 1_564, 1_763, 1_956, 2_149, 2_309],
    [909, 1_329, 1_648, 1_960, 2_143, 2_337, 2_484],
    [759, 1_132, 1_456, 1_737, 2_010, 2_199, 2_325],
]);
pub const DATA_MINING_THRESHOLDS: [[u64; 7]; 5] = after([
    [805, 1_106, 1_401, 10_693, 11_970, 21_162, 22_272],
    [840, 1_232, 1_617, 11_950, 12_238, 21_494, 25_720],
    [907, 1_301, 1_619, 12_166, 12_915, 21_313, 26_374],
    [745, 1_083, 1_391, 13_689, 14_936, 21_149, 27_245],
    [750, 1_083, 1_416, 13_705, 14_952, 21_125, 28_253],
]);

/// in bytes, not in packets
const fn after(mut thresholds: [[u64; 7]; 5]) -> [[u64; 7]; 5] {
    let mut at = 0;
    while at < 35 {
        thresholds[at / 7][at % 7] *= 1_460;
        at += 1;
    }
    thresholds
}

/// pFabric as the paper compares with it
pub const PFABRIC: Config = Config {
    initial_window: 70,
    persistent_connections: Some(IdleRestart::Ns2),
    receive_window: Some(139),
    min_rto: Duration::from_us(250),
    max_rto: Duration::from_us(250),
    probe_mode_after: None,
    ..pfabric_2013::PFABRIC
};
pub const PFABRIC_QUEUE: Queue = Queue {
    size: 210_000,
    ..pfabric_2013::QUEUE
};
