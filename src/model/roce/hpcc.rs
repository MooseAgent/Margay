//! HPCC (Li et al., SIGCOMM 2019): each ACK tells how full every link of the path is, and
//! the sender steers the fullest to `utilization`. algorithm 1 of the paper, in the form of
//! one rate for the path. what a link did is the difference between two ACKs, so the first
//! one on another path only begins again

use super::congestion::{CongestionControl, Feedback, Start, window};
use crate::kernel::{Duration, Time};
use crate::model::Rate;
use crate::model::checks::{POSITIVE, check_range, check_rates, check_wait};
use crate::model::program::telemetry::PathMetadata;

#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// of the NIC: where a flow begins, and its greatest rate
    pub line_rate: Rate,
    pub min_rate: Rate,
    pub base_rtt: Duration,
    /// eta: 0.95 in the paper
    pub target_utilization: f64,
    /// maxStage: this many additive increases in a row, then a multiplicative one
    pub max_stage: u32,
    /// what each update adds, W_AI over the base RTT
    pub additive_increase: Rate,
}

#[derive(Clone, Debug)]
pub struct Hpcc {
    config: Config,
    rate: Rate,
    /// W^c over the base RTT: the rate of the last update, from which every ACK of the round
    /// trip that follows is worked out
    reference: Rate,
    /// U: utilization of the fullest link, averaged over a base RTT
    utilization: f64,
    stage: u32,
    /// the round trip ends with the ACK of this byte
    round: u64,
    last: PathMetadata,
}

impl Hpcc {
    #[track_caller]
    pub fn new(config: Config) -> Hpcc {
        check_rates(config.min_rate, config.line_rate);
        check_wait("base_rtt", config.base_rtt);
        check_range("target_utilization", config.target_utilization, POSITIVE);
        Hpcc {
            config,
            rate: config.line_rate,
            reference: config.line_rate,
            utilization: 1.0,
            stage: 0,
            round: 0,
            last: PathMetadata::default(),
        }
    }

    /// the most any link of the path sent and held since the last ACK, as a part of what it
    /// sends in a base RTT, and the time between the two
    fn measure(&self, path: &PathMetadata) -> Option<(f64, Duration)> {
        let Config {
            line_rate,
            base_rtt,
            ..
        } = self.config;
        let held_at_line = line_rate.bytes(base_rtt) as f64;
        let mut most = (0.0, Duration::ZERO);
        for (now, before) in path.since(&self.last)? {
            let speed = Rate::of(now.speed()).0 as f64;
            let time = now.time - before.time;
            let sent = (now.tx_bytes - before.tx_bytes) as f64 * 8e12 / time.as_ps() as f64;
            let queue = f64::from(now.queue_length.min(before.queue_length));
            let queue = queue * line_rate.0 as f64 / speed;
            let used = sent / speed + queue / held_at_line;
            if used > most.0 {
                most = (used, time);
            }
        }
        Some(most)
    }
}

impl CongestionControl for Hpcc {
    type Telemetry = PathMetadata;

    fn start(&mut self, _: &Start) {}

    fn on_ack(&mut self, ack: &Feedback<PathMetadata>) {
        let ends_round = ack.acknowledged > self.round;
        if let Some((used, time)) = self.measure(ack.telemetry) {
            let rtt = self.config.base_rtt.as_ps() as f64;
            let share = (time.as_ps() as f64).min(rtt) / rtt;
            self.utilization = self.utilization * (1.0 - share) + used * share;
            let over = self.utilization / self.config.target_utilization;
            let multiply = over >= 1.0 || self.stage >= self.config.max_stage;
            let rate = match multiply {
                true => self.reference.times(1.0 / over),
                false => self.reference,
            };
            let Config {
                min_rate,
                line_rate,
                additive_increase,
                ..
            } = self.config;
            self.rate = rate.plus(additive_increase).clamp(min_rate, line_rate);
            if ends_round {
                self.reference = self.rate;
                self.stage = if multiply { 0 } else { self.stage + 1 };
            }
        }
        self.last = *ack.telemetry;
        if ends_round {
            self.round = ack.next;
        }
    }

    fn rate(&mut self, _: Time) -> Rate {
        self.rate
    }

    fn window(&self) -> Option<u64> {
        window(self.rate, Some(self.config.base_rtt))
    }
}
