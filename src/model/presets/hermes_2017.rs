#![doc = include_str!("hermes-2017.md")]

use super::Source;
use crate::kernel::Duration;
use crate::model::Speed;
use crate::model::paths::hermes::{Config, Decay};

/// the paper
pub const SOURCE: Source = Source {
    name: "hermes-2017",
    title: "Zhang et al., Resilient Datacenter Load Balancing in the Wild, SIGCOMM 2017",
    link: "https://doi.org/10.1145/3098822.3098841",
    notes: include_str!("hermes-2017.md"),
};

/// of a queue as long as the one that ECN marks from
pub const HOP_DELAY: Duration = Duration::from_us(80);

/// for hosts with links of `speed`, `base_rtt` apart
pub fn hermes(base_rtt: Duration, line_rate: Speed) -> Config {
    Config {
        ecn_threshold: 400_000,
        low_rtt: base_rtt + Duration::from_us(20),
        high_rtt: base_rtt + Duration::from_ps(HOP_DELAY.as_ps() * 3 / 2),
        ecn_margin: 50_000,
        rtt_margin: HOP_DELAY,
        sent_threshold: 600_000,
        rate_threshold: 300_000,
        line_rate,
        decay: Decay {
            period: Duration::from_us(30),
            share: 200_000,
        },
        gain: 500_000,
        probe_interval: Some(Duration::from_us(500)),
        max_timeouts: 3,
        loss_threshold: 10_000,
        loss_period: Duration::from_ms(10),
        reordering_window: Duration::from_ms(1),
        ack_flowlet_gap: Duration::from_us(300),
    }
}
