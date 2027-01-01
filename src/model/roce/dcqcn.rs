//! DCQCN (Zhu et al., SIGCOMM 2015): a marked packet makes the receiver send a CNP, and a
//! CNP cuts the rate. between CNPs a timer, and a count of bytes, bring it back.
//! the paper's sender cuts as a CNP comes. the one in the HPCC authors' simulator, which
//! they took from a NIC, looks every few microseconds whether one has come

use super::congestion::{CongestionControl, Feedback, Start, window};
use crate::kernel::{Duration, Time};
use crate::model::Rate;
use crate::model::checks::{SHARE, check_range, check_rates, check_wait};

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub line_rate: Rate,
    pub min_rate: Rate,
    /// g
    pub gain: f64,
    /// alpha is updated this often: up after a CNP in the interval, down without one
    pub alpha_interval: Duration,
    pub cut: Cut,
    /// a cut makes the rate before it the target, always. without it only if the rate has
    /// grown since the cut before
    pub clamp_target: bool,
    /// the timer that raises the rate, and the bytes that do as well
    pub increase_timer: Duration,
    pub byte_counter: Option<u64>,
    /// F: this many steps of fast recovery before the target grows
    pub fast_recovery_steps: u32,
    pub additive_increase: Rate,
    pub hyper_increase: Rate,
    pub window_rtt: Option<Duration>,
}

/// when the rate is cut
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Cut {
    /// as a CNP comes, at most one in this time: the receiver sends no more
    OnCnp(Duration),
    /// at the end of each interval of this length that had one
    Every(Duration),
}

#[derive(Clone, Debug)]
pub struct Dcqcn {
    config: Config,
    rate: Rate,
    target: Rate,
    alpha: f64,
    /// set by the first CNP
    timers: Option<Timers>,
    /// a CNP has come since alpha was updated, and since the last look
    cnp: (bool, bool),
    /// steps of increase since the last cut: by the timer, by bytes
    steps: (u32, u32),
    /// bytes acknowledged when bytes last raised the rate
    counted: u64,
    /// the last CNP the receiver would have sent
    sent: Option<Time>,
}

/// when each is next due
#[derive(Clone, Copy, Debug)]
struct Timers {
    alpha: Time,
    cut: Time,
    increase: Time,
}

impl Dcqcn {
    #[track_caller]
    pub fn new(config: Config) -> Dcqcn {
        check_rates(config.min_rate, config.line_rate);
        check_range("gain", config.gain, SHARE);
        check_wait("alpha_interval", config.alpha_interval);
        if let Cut::Every(interval) = config.cut {
            check_wait("cut", interval);
        }
        check_wait("increase_timer", config.increase_timer);
        if let Some(bytes) = config.byte_counter {
            check_range("byte_counter", bytes, 1..=u64::MAX);
        }
        Dcqcn {
            config,
            rate: config.line_rate,
            target: config.line_rate,
            alpha: 1.0,
            timers: None,
            cnp: (false, false),
            steps: (0, 0),
            counted: 0,
            sent: None,
        }
    }

    pub fn alpha(&self) -> f64 {
        self.alpha
    }

    fn cut(&mut self, now: Time) {
        if self.config.clamp_target || self.steps != (0, 0) {
            self.target = self.rate;
        }
        let rate = self.rate.times(1.0 - self.alpha / 2.0);
        self.rate = rate.max(self.config.min_rate);
        self.steps = (0, 0);
        if let Some(timers) = &mut self.timers {
            timers.increase = now + self.config.increase_timer;
        }
    }

    /// one step after the timer or the bytes have counted `self.steps`
    fn increase(&mut self) {
        let Config {
            fast_recovery_steps,
            additive_increase,
            hyper_increase,
            line_rate,
            byte_counter,
            ..
        } = self.config;
        let (by_timer, by_bytes) = self.steps;
        let (most, least) = (by_timer.max(by_bytes), by_timer.min(by_bytes));
        // with a timer alone hyper increase follows one step of additive increase
        let hyper = match byte_counter {
            Some(_) => least > fast_recovery_steps,
            None => most - 1 > fast_recovery_steps,
        };
        if hyper {
            let steps = if byte_counter.is_some() {
                least - fast_recovery_steps
            } else {
                1
            };
            let more = Rate(hyper_increase.0.saturating_mul(steps.into()));
            self.target = self.target.plus(more).min(line_rate);
        } else if most > fast_recovery_steps {
            self.target = self.target.plus(additive_increase).min(line_rate);
        }
        self.rate = Rate(self.rate.0 / 2 + self.target.0 / 2);
    }

    /// does what timers did up to `now`, in their order
    fn advance(&mut self, now: Time) {
        while let Some(timers) = self.timers {
            let Timers {
                alpha,
                cut,
                increase,
            } = timers;
            if alpha.min(cut).min(increase) > now {
                return;
            }
            let timers = self.timers.as_mut().expect("set");
            if alpha <= cut && alpha <= increase {
                timers.alpha = alpha + self.config.alpha_interval;
                let gain = self.config.gain;
                self.alpha *= 1.0 - gain;
                if std::mem::take(&mut self.cnp.0) && self.config.cut.looks() {
                    self.alpha += gain;
                }
            } else if cut <= increase {
                if let Cut::Every(interval) = self.config.cut {
                    timers.cut = cut + interval;
                }
                if std::mem::take(&mut self.cnp.1) {
                    self.cut(cut);
                }
            } else {
                timers.increase = increase + self.config.increase_timer;
                self.steps.0 += 1;
                self.increase();
            }
        }
    }

    fn cnp(&mut self, now: Time) {
        let first = self.timers.is_none();
        match self.config.cut {
            Cut::Every(interval) => {
                self.cnp = (!first, true);
                if first {
                    self.timers = Some(Timers {
                        alpha: now + self.config.alpha_interval,
                        // after alpha, where both are due at once
                        cut: now + interval,
                        increase: Time::MAX,
                    });
                }
            }
            Cut::OnCnp(least) => {
                if self.sent.is_some_and(|sent| now - sent < least) {
                    return;
                }
                self.sent = Some(now);
                self.timers.get_or_insert(Timers {
                    alpha: Time::MAX,
                    cut: Time::MAX,
                    increase: Time::MAX,
                });
                self.cut(now);
                let gain = self.config.gain;
                self.alpha = (1.0 - gain) * self.alpha + gain;
                let alpha = now + self.config.alpha_interval;
                self.timers.as_mut().expect("set").alpha = alpha;
            }
        }
    }
}

impl Cut {
    /// alpha grows as it is updated, not as a CNP comes
    fn looks(self) -> bool {
        matches!(self, Cut::Every(_))
    }
}

impl CongestionControl for Dcqcn {
    type Telemetry = ();

    fn start(&mut self, _: &Start) {}

    fn on_ack(&mut self, ack: &Feedback<()>) {
        self.advance(ack.now);
        if ack.marked {
            self.cnp(ack.now);
        }
        if let Some(bytes) = self.config.byte_counter
            && self.timers.is_some()
        {
            while ack.acknowledged >= self.counted + bytes {
                self.counted += bytes;
                self.steps.1 += 1;
                self.increase();
            }
        }
    }

    fn rate(&mut self, now: Time) -> Rate {
        self.advance(now);
        self.rate
    }

    fn window(&self) -> Option<u64> {
        window(self.rate, self.config.window_rtt)
    }
}
