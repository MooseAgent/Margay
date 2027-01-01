#![doc = include_str!("pfabric-2013.md")]

use super::Source;
use crate::kernel::Duration;
use crate::model::leaf_spine::LeafSpine;
use crate::model::port::{Link, MarkAt, Marking, Queue, QueueDiscipline, Speed};
use crate::model::tcp::{
    Algorithm, Config, Dctcp, EcnMode, Increase, Rank, Recovery, Reduction, Reno,
};
use crate::model::workload::FlowSizeCdf;

/// the paper
pub const SOURCE: Source = Source {
    name: "pfabric-2013",
    title: "Alizadeh et al., pFabric: Minimal Near-Optimal Datacenter Transport, SIGCOMM 2013",
    link: "https://people.csail.mit.edu/alizadeh/papers/pfabric-sigcomm13.pdf",
    notes: include_str!("pfabric-2013.md"),
};

/// under pFabric. each link has the delay of its cable
pub const FABRIC: LeafSpine = LeafSpine {
    leaves: 9,
    spines: 4,
    hosts_per_leaf: 16,
    planes: 1,
    latency: Duration::ZERO,
    host_link: Link::new(Speed::gbps(10), CABLE),
    fabric_link: Link::new(Speed::gbps(40), CABLE),
    switch_queues: &[QUEUE],
    host_queues: &[QUEUE],
};
const CABLE: Duration = Duration::from_ns(200);

/// what a host adds each time a packet enters or leaves it
pub const HOST_DELAY: Duration = Duration::from_ns(2_500);

/// least remaining flow size first
pub const QUEUE: Queue = Queue {
    discipline: QueueDiscipline::Pfabric,
    ..Queue::new(36_000)
};

/// growth of cwnd in the authors' ns-2, under every scheme
pub const RENO: Algorithm = Algorithm::Reno(Reno::new(
    Increase::PerWindow {
        restart: true,
        round_up: true,
    },
    1,
));

/// a window of a BDP at once, a short RTO, and nothing else to find losses
pub const PFABRIC: Config = Config {
    initial_window: 12,
    receive_window: Some(23),
    max_rto: RTO,
    recovery: Recovery::Timeout,
    probe_mode_after: Some(5),
    rank: Rank::Srpt,
    ..Config::new(RTO)
};
const RTO: Duration = Duration::from_us(45);

/// of the switches under DCTCP
pub const DCTCP_QUEUE: Queue = Queue {
    marking: Some(Marking {
        kmin: 22_500,
        kmax: 22_500,
        pmax: Marking::ALWAYS,
        at: MarkAt::Enqueue,
        last_hop: true,
    }),
    ..Queue::new(225_000)
};

/// DCTCP as the paper compares with it: no fast retransmit, since switches spray packets
pub const TCP_DCTCP: Config = Config {
    initial_window: 12,
    receive_window: Some(149),
    max_rto: Duration::from_us(200),
    recovery: Recovery::Timeout,
    ecn: EcnMode::Dctcp(Dctcp {
        shift_g: 4,
        initial_alpha: 60,
        reduction: Reduction::Immediate,
        min_cwnd: 1,
        whole_segments: false,
    }),
    ..Config::new(Duration::from_us(200))
};

/// payload of a full packet, in which the two distributions count
const MSS: u64 = 1_460;

/// flow sizes of the web search cluster of the DCTCP paper
pub const WEB_SEARCH: FlowSizeCdf<'static> = FlowSizeCdf::read(&[
    (6 * MSS - 1, 0),
    (6 * MSS, 1_500),
    (13 * MSS, 2_000),
    (19 * MSS, 3_000),
    (33 * MSS, 4_000),
    (53 * MSS, 5_300),
    (133 * MSS, 6_000),
    (667 * MSS, 7_000),
    (1_333 * MSS, 8_000),
    (3_333 * MSS, 9_000),
    (6_667 * MSS, 9_700),
    (20_000 * MSS, 10_000),
]);

/// flow sizes of the data mining cluster of the VL2 paper
pub const DATA_MINING: FlowSizeCdf<'static> = FlowSizeCdf::read(&[
    (MSS - 1, 0),
    (MSS, 5_000),
    (2 * MSS, 6_000),
    (3 * MSS, 7_000),
    (7 * MSS, 8_000),
    (267 * MSS, 9_000),
    (2_107 * MSS, 9_500),
    (66_667 * MSS, 9_900),
    (666_667 * MSS, 10_000),
]);
