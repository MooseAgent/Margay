//! TIMELY (Mittal et al., SIGCOMM 2015): the rate follows the gradient of the RTT, once a
//! round trip. algorithm 1 of the paper, with its hyperactive increase

use super::congestion::{CongestionControl, Feedback, window};
use crate::kernel::{Duration, Time};
use crate::model::Rate;
use crate::model::checks::{SHARE, check_range, check_rates};

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub line_rate: Rate,
    pub min_rate: Rate,
    /// alpha: weight of a new RTT difference
    pub gain: f64,
    /// beta
    pub decrease_factor: f64,
    /// below `low` the rate grows whatever the gradient, above `high` it falls
    pub t_low: Duration,
    pub t_high: Duration,
    /// D_minRTT: what a difference is measured against
    pub min_rtt: Duration,
    /// delta, and what takes its place after `hyperactive` increases in a row
    pub additive_increase: Rate,
    pub hyper_increase: Rate,
    pub hyper_after: u32,
    /// holds a flow to what its rate sends in this time. the paper has no window
    pub window_rtt: Option<Duration>,
}

#[derive(Clone, Debug)]
pub struct Timely {
    config: Config,
    rate: Rate,
    /// smoothed difference between RTTs, in picoseconds
    difference: f64,
    rtt: Duration,
    increases: u32,
    round: u64,
}

impl Timely {
    pub fn new(config: Config) -> Timely {
        check_rates(config.min_rate, config.line_rate);
        check_range("gain", config.gain, SHARE);
        check_range("decrease_factor", config.decrease_factor, SHARE);
        assert!(config.t_low <= config.t_high, "t_low is above t_high");
        Timely {
            config,
            rate: config.line_rate,
            difference: 0.0,
            rtt: Duration::ZERO,
            increases: 0,
            round: 0,
        }
    }
}

impl CongestionControl for Timely {
    type Telemetry = ();

    fn on_ack(&mut self, ack: &Feedback<()>) {
        if ack.acknowledged <= self.round {
            return;
        }
        let first = self.round == 0;
        self.round = ack.next;
        let before = std::mem::replace(&mut self.rtt, ack.rtt);
        if first {
            return;
        }
        let Config {
            line_rate,
            min_rate,
            gain,
            decrease_factor,
            t_low,
            t_high,
            min_rtt,
            additive_increase,
            hyper_increase,
            hyper_after,
            ..
        } = self.config;
        let ps = |time: Duration| time.as_ps() as f64;
        self.difference = (1.0 - gain) * self.difference + gain * (ps(ack.rtt) - ps(before));
        let gradient = self.difference / ps(min_rtt);
        let factor = if ack.rtt < t_low || (ack.rtt <= t_high && gradient <= 0.0) {
            None
        } else if ack.rtt > t_high {
            Some(1.0 - decrease_factor * (1.0 - ps(t_high) / ps(ack.rtt)))
        } else {
            Some((1.0 - decrease_factor * gradient).max(0.0))
        };
        match factor {
            Some(factor) => {
                self.rate = self.rate.times(factor).max(min_rate);
                self.increases = 0;
            }
            None => {
                let step = if self.increases < hyper_after {
                    additive_increase
                } else {
                    hyper_increase
                };
                self.rate = self.rate.plus(step).min(line_rate);
                self.increases += 1;
            }
        }
    }

    fn rate(&mut self, _: Time) -> Rate {
        self.rate
    }

    fn window(&self) -> Option<u64> {
        window(self.rate, self.config.window_rtt)
    }
}
