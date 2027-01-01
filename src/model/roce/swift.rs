//! Swift (Kumar et al., SIGCOMM 2020): the window grows while the RTT is below a target, and
//! at most once an RTT is cut in proportion to what is above it. a window below one packet is
//! one packet in several RTTs. algorithm 1 of the paper, for the fabric delay.
//! simplified: a host takes no time, so there is no window for the endpoint delay. a series of
//! timeouts does not reset the window

use super::congestion::{CongestionControl, Feedback, Start};
use crate::kernel::{Duration, Time};
use crate::model::Rate;
use crate::model::checks::{
    NOT_NEGATIVE, POSITIVE, SHARE, check_less, check_order, check_range, check_rate, check_span,
};
use crate::model::program::telemetry::{HopMetadata, TelemetryHeader};

/// windows are in packets. the paper gives no values
#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub line_rate: Rate,
    pub initial_window: f64,
    /// ai: packets an RTT
    pub additive_increase: f64,
    /// beta
    pub decrease_factor: f64,
    /// max_mdf: the largest cut, a part of the window
    pub max_decrease: f64,
    pub min_cwnd: f64,
    pub max_cwnd: f64,
    pub base_target: Duration,
    /// topology scaling: what each switch on the path adds to the target. they are counted
    /// only where they run `Telemetry`
    pub hop_target: Duration,
    pub flow_scaling: Option<FlowScaling>,
}

/// adds to the target 0 at `max_cwnd` and `range` at `min_cwnd`, by one over the root of the
/// window
#[derive(Clone, Copy, Debug)]
pub struct FlowScaling {
    pub range: Duration,
    pub min_cwnd: f64,
    pub max_cwnd: f64,
}

impl FlowScaling {
    fn of(&self, cwnd: f64) -> f64 {
        let root = |cwnd: f64| 1.0 / cwnd.sqrt();
        let range = self.range.as_ps() as f64;
        let alpha = range / (root(self.min_cwnd) - root(self.max_cwnd));
        (alpha * (root(cwnd) - root(self.max_cwnd))).clamp(0.0, range)
    }
}

/// switches on the path of a packet
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Debug)]
pub struct Hops(u32);

impl TelemetryHeader for Hops {
    #[inline(always)]
    fn add_hop(&mut self, _: u64, _: HopMetadata) {
        self.0 += 1;
    }
}

#[derive(Clone, Debug)]
pub struct Swift {
    config: Config,
    mss: u32,
    mtu: u32,
    cwnd: f64,
    /// smoothed (RFC 6298). none before the first ACK
    srtt: Option<Duration>,
    last_decrease: Option<Time>,
    acknowledged: u64,
}

impl Swift {
    #[track_caller]
    pub fn new(config: Config) -> Swift {
        check_rate("line_rate", config.line_rate);
        check_range("initial_window", config.initial_window, POSITIVE);
        check_range("additive_increase", config.additive_increase, NOT_NEGATIVE);
        check_range("decrease_factor", config.decrease_factor, NOT_NEGATIVE);
        check_range("max_decrease", config.max_decrease, SHARE);
        check_range("min_cwnd", config.min_cwnd, POSITIVE);
        check_range("max_cwnd", config.max_cwnd, POSITIVE);
        check_order(
            ("min_cwnd", config.min_cwnd),
            ("max_cwnd", config.max_cwnd),
        );
        check_span("base_target", config.base_target);
        check_span("hop_target", config.hop_target);
        if let Some(scaling) = config.flow_scaling {
            let (min, max) = ("flow_scaling.min_cwnd", "flow_scaling.max_cwnd");
            check_span("flow_scaling.range", scaling.range);
            check_range(min, scaling.min_cwnd, POSITIVE);
            check_range(max, scaling.max_cwnd, POSITIVE);
            check_less((min, scaling.min_cwnd), (max, scaling.max_cwnd));
        }
        Swift {
            config,
            mss: 1,
            mtu: 1,
            cwnd: config.initial_window,
            srtt: None,
            last_decrease: None,
            acknowledged: 0,
        }
    }

    /// in packets
    pub fn cwnd(&self) -> f64 {
        self.cwnd
    }

    /// in picoseconds
    fn target(&self, hops: u32) -> f64 {
        let Config {
            base_target,
            hop_target,
            flow_scaling,
            ..
        } = self.config;
        let path = base_target + hop_target.times(hops.into());
        path.as_ps() as f64 + flow_scaling.map_or(0.0, |scaling| scaling.of(self.cwnd))
    }

    fn can_decrease(&self, now: Time) -> bool {
        let since = self.last_decrease.zip(self.srtt);
        since.is_none_or(|(last, srtt)| now >= last + srtt)
    }

    fn decrease(&mut self, now: Time, factor: f64) {
        let cwnd = (self.cwnd * factor).max(self.config.min_cwnd);
        if cwnd < self.cwnd {
            (self.cwnd, self.last_decrease) = (cwnd, Some(now));
        }
    }
}

impl CongestionControl for Swift {
    type Telemetry = Hops;

    fn start(&mut self, start: &Start) {
        (self.mss, self.mtu) = (start.mss, start.mtu);
    }

    fn on_ack(&mut self, ack: &Feedback<Hops>) {
        let acked = ack.acknowledged.saturating_sub(self.acknowledged);
        self.acknowledged = ack.acknowledged;
        let can_decrease = self.can_decrease(ack.now);
        let srtt = self.srtt.map_or(ack.rtt, |srtt| {
            Duration::from_ps((7 * srtt.as_ps() + ack.rtt.as_ps()) / 8)
        });
        self.srtt = Some(srtt);
        let (delay, target) = (ack.rtt.as_ps() as f64, self.target(ack.telemetry.0));
        let Config {
            additive_increase,
            decrease_factor,
            max_decrease,
            max_cwnd,
            ..
        } = self.config;
        if delay < target {
            let step = additive_increase * acked as f64 / f64::from(self.mss);
            self.cwnd = (self.cwnd + step / self.cwnd.max(1.0)).min(max_cwnd);
        } else if can_decrease {
            let cut = (decrease_factor * (delay - target) / delay).min(max_decrease);
            self.decrease(ack.now, 1.0 - cut);
        }
    }

    fn on_loss(&mut self, now: Time) {
        if self.can_decrease(now) {
            self.decrease(now, 1.0 - self.config.max_decrease);
        }
    }

    fn rate(&mut self, _: Time) -> Rate {
        match self.srtt {
            Some(srtt) if self.cwnd < 1.0 => {
                let gap = srtt.as_ps() as f64 / self.cwnd;
                Rate::per(self.mtu.into(), Duration::from_ps(gap as u64))
            }
            _ => self.config.line_rate,
        }
    }

    fn window(&self) -> Option<u64> {
        Some((self.cwnd.max(1.0) as u64).saturating_mul(self.mss.into()))
    }
}
