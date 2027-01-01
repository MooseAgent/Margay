#![doc = include_str!("uet-htsim-65ea315.md")]

use super::{Source, ue_1_1};
use crate::kernel::Duration;
use crate::model::paths::Spraying;
use crate::model::port::Speed;
use crate::model::uet::{Config, nscc, rccc};

/// the simulator
pub const SOURCE: Source = Source {
    name: "uet-htsim-65ea315",
    title: "uet-htsim at commit 65ea315, htsim/sim/uec.cpp and htsim/sim/datacenter/main_uec.cpp",
    link: "https://github.com/ultraethernet/uet-htsim/tree/65ea315",
    notes: include_str!("uet-htsim-65ea315.md"),
};

/// payload and header bytes of a full packet: 4,150 in all
pub const MSS: u32 = 4_086;
pub const HEADER: u32 = 64;
/// entropy values of a flow
pub const EVS: u16 = 64;
/// `UecMpMixed`, its default
pub const SPRAYING: Spraying = Spraying::Recycle;
/// propagation delay of a link
pub const DELAY: Duration = Duration::from_us(1);

/// fast increase counts an ACK whose delay is below this
pub const FAST_INCREASE_BELOW: Duration = Duration::from_us(1);
/// gain of the average delay, in parts per million
pub const DELAY_GAIN: u32 = 12_500;
/// what a sample above target without ECN-CE counts as, in parts per million of the base RTT
pub const DRAINED_DELAY: u32 = 250_000;

/// the RTO for queues of `queue` bytes at `speed`: 15 µs and the time six full queues
/// take to drain
pub const fn rto(queue: u64, speed: Speed) -> Duration {
    Duration::from_ps(15_000_000 + 6 * speed.time(queue).as_ps())
}

/// NSCC as it is there: the standard's defaults, except that the increase constants scale
/// with the payload of a packet and not with its whole size, that quick adapt keeps its
/// delay threshold with trimming, and that an ACK needs no valid RTT
pub const fn nscc(speed: Speed, base_rtt: Duration, trimming: bool) -> nscc::Config {
    let standard = ue_1_1::nscc(speed, base_rtt, MSS + HEADER, trimming);
    let payload = ue_1_1::nscc(speed, base_rtt, MSS, trimming);
    nscc::Config {
        fi: payload.fi,
        eta: payload.eta,
        alpha: payload.alpha,
        qa_threshold: Duration::from_ps(4 * standard.target_qdelay.as_ps()),
        average_for_invalid: true,
        ..standard
    }
}

/// `UecMpReps`, for an ACK per packet
pub const REPS: Spraying = Spraying::Reps {
    kept: 8,
    freeze: Duration::from_ms(10),
};

/// RCCC as it is there: a pull is for four packets of 4,096 bytes, whatever the size of one
pub const fn rccc(speed: Speed, base_rtt: Duration) -> rccc::Config {
    let unit = speed.time(256).as_ps() * 100 / ue_1_1::CREDIT_RATE;
    rccc::Config {
        grant: 16_384,
        interval: Duration::from_ps(16_384 / 256 * unit),
        share: true,
        ..ue_1_1::rccc(speed, base_rtt, MSS + HEADER)
    }
}

/// the transport as `main_uec.cpp` runs it by default, with queues of `queue` bytes
pub const fn uet(speed: Speed, base_rtt: Duration, queue: u64, trimming: bool) -> Config {
    Config {
        mss: MSS,
        header: HEADER,
        class: 1,
        rtx_class: 1,
        nscc: Some(nscc(speed, base_rtt, trimming)),
        rccc: None,
        start_psn: 0,
        // the sink counts whole packets against 16,384 bytes: every fourth full packet
        ack_gen_trigger: ue_1_1::ACK_GEN_TRIGGER - 4 * HEADER,
        ack_gen_min_pkt_add: 0,
        rto: rto(queue, speed),
        rto_doublings: 0,
        early_loss: None,
        probe_interval: rto(queue, speed),
    }
}
