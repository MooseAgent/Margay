#![doc = include_str!("bbr-2016.md")]

use super::{Source, linux_6_18};
use crate::kernel::Duration;
use crate::model::tcp::{Algorithm, Bbr, Config, Recovery, RtoRule, bbr};

/// the paper
pub const SOURCE: Source = Source {
    name: "bbr-2016",
    title: "Cardwell, Cheng, Gunn, Hassas Yeganeh and Jacobson, BBR: Congestion-Based Congestion Control, ACM Queue 14(5), 2016",
    link: "https://doi.org/10.1145/3012426.3022184",
    notes: include_str!("bbr-2016.md"),
};

/// version 1
pub const fn bbr(seed: u64) -> Algorithm {
    Algorithm::Bbr(Bbr::new(bbr::Config {
        high_gain: 2_885,
        pacing_margin: 10,
        bw_rounds: 10,
        min_rtt_window: Duration::from_s(10),
        probe_rtt: Duration::from_ms(200),
        quanta: 3,
        seed,
    }))
}

/// TCP as Linux has it by default since the paper, as far as margay can say it
pub const TCP: Config = Config {
    mss: 1_448,
    header_size: 52,
    initial_window: 10,
    recovery: Recovery::Rack,
    rto_rule: RtoRule::Linux,
    timer_margin: linux_6_18::TCP.timer_margin,
    ..Config::new(Duration::from_ms(200))
};
