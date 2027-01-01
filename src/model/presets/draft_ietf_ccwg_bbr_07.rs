#![doc = include_str!("draft-ietf-ccwg-bbr-07.md")]

use super::Source;
use crate::kernel::Duration;
use crate::model::tcp::{Algorithm, Bbr3, bbr3};

/// the draft
pub const SOURCE: Source = Source {
    name: "draft-ietf-ccwg-bbr-07",
    title: "Cardwell, Swett and Beshay, BBR Congestion Control, draft-ietf-ccwg-bbr-07, November 2026",
    link: "https://datatracker.ietf.org/doc/draft-ietf-ccwg-bbr/07/",
    notes: include_str!("draft-ietf-ccwg-bbr-07.md"),
};

/// version 3. `presets::bbr_2016::TCP` fits it
pub const fn bbr3(seed: u64) -> Algorithm {
    Algorithm::Bbr3(Bbr3::new(bbr3::Config {
        pacing_margin: 10,
        loss_threshold: 20,
        beta: 700,
        headroom: 150,
        full_loss_count: 6,
        min_probe_wait: Duration::from_s(2),
        max_probe_wait: Duration::from_s(3),
        probe_rounds: 63,
        min_rtt_window: Duration::from_s(10),
        probe_rtt: Duration::from_ms(200),
        seed,
    }))
}
