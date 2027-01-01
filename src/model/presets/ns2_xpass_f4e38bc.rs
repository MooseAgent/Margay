#![doc = include_str!("ns2-xpass-f4e38bc.md")]

use super::Source;
use crate::kernel::Duration;
use crate::model::expresspass::Config;
use crate::model::port::{Link, Queue, Speed};
use crate::model::{Rate, Shaper};

/// the ns-2 of the paper's authors
pub const SOURCE: Source = Source {
    name: "ns2-xpass-f4e38bc",
    title: "ns-2 with ExpressPass (Cho, Jang and Han, SIGCOMM 2017)",
    link: "https://github.com/kaist-ina/ns2-xpass/tree/f4e38bc",
    notes: include_str!("ns2-xpass-f4e38bc.md"),
};

pub const PODS: u32 = 8;
pub const CORES: u32 = 8;
/// aggregation switches of a pod
pub const AGGREGATIONS: u32 = 2;
/// of a pod
pub const TORS: u32 = 4;
pub const HOSTS_PER_TOR: u32 = 6;

/// between switches, and from a ToR to a host. the way from a host takes 1 µs more
pub const LINK: Link = Link::new(Speed::gbps(10), Duration::from_us(4));

/// of every 84 + 1,538 bytes that `link` carries, 84. in whole bytes a second
const fn credits(link: Speed) -> Rate {
    Rate(Rate::of(link).0 / 8 * 84 / (84 + 1_538) * 8)
}

/// of every port: credits, and all else
pub const fn queues(link: Speed) -> [Queue; 2] {
    let shaper = Shaper {
        rate: credits(link),
        burst: 2 * 84,
    };
    let shaped = Queue {
        shaper: Some(shaper),
        ..Queue::new(8 * 84)
    };
    [shaped, Queue::new(250 * 1_538)]
}

/// `large-scale-fattree.tcl`, for hosts with a `link` like this
pub const fn expresspass(link: Speed) -> Config {
    Config {
        mss: 1_460,
        header_size: 78,
        control_size: 84,
        credit_size: 84,
        credit_spread: 8,
        max_rate: credits(link),
        alpha: 0.5,
        alpha_packets: 40,
        w_init: 0.0625,
        w_min: 0.01,
        w_max: 0.5,
        w_step: 0.05,
        target_loss: 0.125,
        jitter: 0.1,
        rto: Duration::from_us(100),
    }
}
