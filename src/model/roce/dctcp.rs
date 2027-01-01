//! DCTCP's reaction to marks as a rate, as the HPCC authors' simulator has it: once a round
//! trip the rate grows by a step, or falls by the share of packets marked

use super::congestion::{CongestionControl, Feedback, Start, window};
use crate::kernel::{Duration, Time};
use crate::model::Rate;
use crate::model::checks::{SHARE, check_range, check_rates};

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub line_rate: Rate,
    pub min_rate: Rate,
    /// g
    pub gain: f64,
    /// each round trip without a mark
    pub additive_increase: Rate,
    pub window_rtt: Option<Duration>,
}

#[derive(Clone, Debug)]
pub struct Dctcp {
    config: Config,
    mss: u32,
    rate: Rate,
    alpha: f64,
    /// ACKs with a mark since the last update of alpha, and packets sent for it
    marked: u32,
    sent: u64,
    round: u64,
    /// reduced: no more until this byte is acknowledged
    reduced: Option<u64>,
}

impl Dctcp {
    #[track_caller]
    pub fn new(config: Config) -> Dctcp {
        check_rates(config.min_rate, config.line_rate);
        check_range("gain", config.gain, SHARE);
        Dctcp {
            config,
            mss: 1,
            rate: config.line_rate,
            alpha: 1.0,
            marked: 0,
            sent: 0,
            round: 0,
            reduced: None,
        }
    }
}

impl CongestionControl for Dctcp {
    type Telemetry = ();

    fn start(&mut self, start: &Start) {
        self.mss = start.mss;
    }

    fn on_ack(&mut self, ack: &Feedback<()>) {
        let mss = u64::from(self.mss);
        self.marked += u32::from(ack.marked);
        let ends_round = ack.acknowledged > self.round;
        if ends_round {
            if self.round == 0 {
                self.sent = ack.next / mss + 1;
            } else {
                let share = (f64::from(self.marked) / self.sent as f64).min(1.0);
                let gain = self.config.gain;
                self.alpha = (1.0 - gain) * self.alpha + gain * share;
                self.marked = 0;
                self.sent = (ack.next - ack.acknowledged) / mss + 1;
            }
            self.round = ack.next;
        }
        if self.reduced.is_some_and(|until| ack.acknowledged > until) {
            self.reduced = None;
        }
        if ack.marked && self.reduced.is_none() {
            let rate = self.rate.times(1.0 - self.alpha / 2.0);
            self.rate = rate.max(self.config.min_rate);
            self.reduced = Some(ack.next);
        }
        if ends_round && self.reduced.is_none() {
            self.rate = self
                .rate
                .plus(self.config.additive_increase)
                .min(self.config.line_rate);
        }
    }

    fn rate(&mut self, _: Time) -> Rate {
        self.rate
    }

    fn window(&self) -> Option<u64> {
        window(self.rate, self.config.window_rtt)
    }
}
