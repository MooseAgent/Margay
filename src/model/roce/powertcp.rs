//! PowerTCP (Addanki et al., NSDI 2022): the window follows the power of the bottleneck,
//! its arrival rate times what it holds, so it reacts to a queue and to its growth. from
//! telemetry, or from the RTT alone (theta-PowerTCP)

use super::congestion::{CongestionControl, Feedback, Start, window};
use crate::kernel::{Duration, Time};
use crate::model::Rate;
use crate::model::checks::{
    NOT_NEGATIVE, SHARE, check_positive, check_range, check_rates, check_wait,
};
use crate::model::program::telemetry::PathMetadata;

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub line_rate: Rate,
    pub min_rate: Rate,
    pub base_rtt: Duration,
    pub variant: Variant,
    /// gamma: weight of a new rate
    pub gain: f64,
    /// beta over the base RTT
    pub additive_increase: Rate,
    /// power is measured against this part of what the link can do
    pub target_utilization: f64,
    /// a rate of change below this counts as this
    pub min_current: f64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Variant {
    /// from in-band telemetry
    Telemetry,
    /// theta-PowerTCP: from the RTT alone
    Delay,
}

#[derive(Clone, Debug)]
pub struct PowerTcp {
    config: Config,
    rate: Rate,
    /// the rate of the last update
    reference: Rate,
    /// normalized power, averaged over a base RTT
    power: f64,
    round: u64,
    last: PathMetadata,
    /// the RTT of the last ACK, and when it came
    rtt: (Duration, Time),
    /// minimum RTT seen, where the signal is the RTT
    base_rtt: Duration,
}

impl PowerTcp {
    #[track_caller]
    pub fn new(config: Config) -> PowerTcp {
        check_rates(config.min_rate, config.line_rate);
        check_wait("base_rtt", config.base_rtt);
        check_range("gain", config.gain, SHARE);
        check_positive("target_utilization", config.target_utilization);
        check_range("min_current", config.min_current, NOT_NEGATIVE);
        PowerTcp {
            config,
            rate: config.line_rate,
            reference: config.line_rate,
            power: 1.0,
            round: 0,
            last: PathMetadata::default(),
            rtt: (config.base_rtt, Time::ZERO),
            base_rtt: config.base_rtt,
        }
    }

    /// normalized power of the link that has the most, and the time it was measured over.
    /// none with the first ACK on another path
    fn measure(&self, ack: &Feedback<PathMetadata>) -> Option<(f64, Duration)> {
        let least = self.config.min_current;
        let base = self.base_rtt.as_ps() as f64;
        if self.config.variant == Variant::Delay {
            let (before, at) = self.rtt;
            let time = ack.now - at;
            let change = ack.rtt.as_ps() as f64 - before.as_ps() as f64;
            let current = (change / time.as_ps() as f64 + 1.0).max(least);
            return Some((current * ack.rtt.as_ps() as f64 / base, time));
        }
        let mut most = (0.0, Duration::ZERO);
        // a flow's first ACK has nothing to compare with: it takes what the port did since the
        // run began, as the authors' simulator does
        let first = self.last.hops().next().is_none();
        let mut since = match first {
            true => None,
            false => Some(ack.telemetry.since(&self.last)?),
        };
        for now in ack.telemetry.hops() {
            let before = since.as_mut().and_then(Iterator::next);
            let before = before.map(|(_, hop)| (hop.time, hop.tx_bytes, hop.queue_length));
            let (at, sent, queue) = before.unwrap_or((Time::ZERO, 0, 0));
            let speed = Rate::of(now.speed()).0 as f64;
            let time = now.time - at;
            let held = u64::from(now.queue_length);
            let arrived = (now.tx_bytes + held) as f64 - (sent + u64::from(queue)) as f64;
            let current = (arrived * 8e12 / time.as_ps() as f64 / speed).max(least);
            let voltage = held as f64 * 8.0 / (speed * base * 1e-12) + 1.0;
            if current * voltage > most.0 {
                most = (current * voltage, time);
            }
        }
        Some(most)
    }
}

impl CongestionControl for PowerTcp {
    type Telemetry = PathMetadata;

    fn start(&mut self, _: &Start) {}

    fn on_ack(&mut self, ack: &Feedback<PathMetadata>) {
        let ends_round = ack.acknowledged > self.round;
        if ends_round {
            self.round = ack.next;
        }
        if self.config.variant == Variant::Delay {
            self.base_rtt = self.base_rtt.min(ack.rtt);
        }
        if let Some((power, time)) = self.measure(ack) {
            let rtt = self.base_rtt.as_ps() as f64;
            let share = (time.as_ps() as f64).min(rtt) / rtt;
            self.power = self.power * (1.0 - share) + power * share;
            let Config {
                gain,
                target_utilization,
                additive_increase,
                min_rate,
                line_rate,
                ..
            } = self.config;
            let toward = self.reference.times(target_utilization / self.power);
            let toward = toward.plus(additive_increase);
            let rate = toward.times(gain).plus(self.reference.times(1.0 - gain));
            self.rate = rate.clamp(min_rate, line_rate);
            if ends_round {
                self.reference = self.rate;
            }
        }
        (self.last, self.rtt) = (*ack.telemetry, (ack.rtt, ack.now));
    }

    fn rate(&mut self, _: Time) -> Rate {
        self.rate
    }

    fn window(&self) -> Option<u64> {
        window(self.rate, Some(self.base_rtt))
    }
}
