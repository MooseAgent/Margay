//! Vegas (Brakmo and Peterson, IEEE JSAC 13(8), 1995): a flow keeps a few segments of its own
//! queued and no more. without queues its window would take the lowest RTT it has seen; what
//! it holds beyond that is queued. simplified, as Linux and ns-3 have it: slow start grows in
//! every RTT and not in every other, and losses are found as for any algorithm

use super::Cause;
use super::congestion::{Ack, CongestionControl, Window};
use crate::kernel::Duration;

/// in segments
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Config {
    /// with fewer queued the window grows by a segment per RTT, with more than `beta` it
    /// shrinks by one
    pub alpha: u32,
    pub beta: u32,
    /// with more queued slow start ends
    pub gamma: u32,
    pub rtt: Rtt,
}

/// which RTT of a window is compared with the lowest ever
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Rtt {
    /// Linux and ns-3. it sees the queue at its shortest, so that more is queued than asked.
    /// a window with two RTTs or fewer is not compared, and the next grows as Reno's
    Min,
    /// ns-2
    Mean,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Vegas {
    config: Config,
    base_rtt: Duration,
    /// of the RTTs in this window: the lowest, the sum in picoseconds, and how many
    least: Duration,
    sum: u64,
    count: u32,
    /// bytes until the window is acknowledged
    left: u64,
}

const NONE: Duration = Duration::from_ps(u64::MAX);

impl Vegas {
    #[track_caller]
    pub const fn new(config: Config) -> Vegas {
        assert!(config.alpha <= config.beta, "alpha has to be beta at most");
        Vegas {
            config,
            base_rtt: NONE,
            least: NONE,
            sum: 0,
            count: 0,
            left: 0,
        }
    }

    /// a window of `bytes` begins
    fn begin(&mut self, bytes: u64) {
        (self.least, self.sum, self.count, self.left) = (NONE, 0, 0, bytes);
    }

    pub fn base_rtt(&self) -> Option<Duration> {
        Some(self.base_rtt).filter(|rtt| *rtt < NONE)
    }
}

impl CongestionControl for Vegas {
    #[inline(always)]
    fn takes_deliveries(&self) -> bool {
        false
    }

    fn on_ack(&mut self, window: &mut Window, ack: &Ack) {
        self.base_rtt = self.base_rtt.min(ack.rtt);
        self.least = self.least.min(ack.rtt);
        self.sum = self.sum.saturating_add(ack.rtt.as_ps());
        self.count += 1;
        let Window { cwnd, ssthresh } = window;
        let slow_start = *cwnd < *ssthresh;
        self.left = self.left.saturating_sub(ack.acked);
        if self.left > 0 {
            if slow_start {
                *cwnd += ack.acked;
            }
            return;
        }
        let rtt = match self.config.rtt {
            Rtt::Min => self.least.as_ps(),
            Rtt::Mean => self.sum / u64::from(self.count),
        };
        let part = u128::from(*cwnd) * u128::from(self.base_rtt.as_ps());
        let unqueued = (part / u128::from(rtt.max(1))) as u64;
        let queued = *cwnd - unqueued;
        let segments = |count: u32| u64::from(count) * ack.mss;
        let blind = self.config.rtt == Rtt::Min && self.count <= 2;
        if slow_start {
            if !blind && queued > segments(self.config.gamma) {
                *cwnd = (*cwnd).min(unqueued + ack.mss);
                *ssthresh = *cwnd;
            } else {
                *cwnd += ack.acked;
            }
        } else if !blind && queued > segments(self.config.beta) {
            *cwnd = (*cwnd - ack.mss).max(segments(2));
            *ssthresh = (*ssthresh).min(*cwnd);
        } else if blind || queued < segments(self.config.alpha) {
            *cwnd += ack.mss;
        }
        self.begin(*cwnd);
    }

    fn reduce(&mut self, _: Cause, _: &Window, flight: u64, mss: u64) -> u64 {
        let ssthresh = (flight / 2).max(2 * mss);
        self.begin(ssthresh);
        ssthresh
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::Time;

    const MSS: u64 = 1_000;

    /// a window of ten segments at a lowest RTT of 80 us. at 100 us two of the ten are
    /// queued, which is enough. at 90 us it is one, and at 160 us five
    #[test]
    fn a_window_keeps_two_to_four_segments_queued() {
        let config = Config {
            alpha: 2,
            beta: 4,
            gamma: 1,
            rtt: Rtt::Mean,
        };
        let ack = |us, acked| Ack {
            now: Time::ZERO,
            mss: MSS,
            acked,
            srtt: Duration::ZERO,
            rtt: Duration::from_us(us),
            ece: false,
            signal: None,
        };
        for (us, after) in [(100, 10), (90, 11), (160, 9)] {
            let mut vegas = Vegas::new(config);
            let mut window = Window {
                cwnd: 10 * MSS,
                ssthresh: 5 * MSS,
            };
            // the first ACK sets the lowest RTT and begins a window
            vegas.on_ack(&mut window, &ack(80, MSS));
            assert_eq!(window.cwnd, 11 * MSS);
            window.cwnd = 10 * MSS;
            // nothing changes before the window is acknowledged
            for _ in 0..10 {
                vegas.on_ack(&mut window, &ack(us, MSS));
                assert_eq!(window.cwnd, 10 * MSS);
            }
            vegas.on_ack(&mut window, &ack(us, MSS));
            assert_eq!(window.cwnd, after * MSS, "{us}");
        }
        // slow start grows by what is acknowledged, and ends at the window without queues
        // and a segment more
        let mut vegas = Vegas::new(config);
        let mut window = Window {
            cwnd: 10 * MSS,
            ssthresh: u64::MAX,
        };
        vegas.on_ack(&mut window, &ack(80, 10 * MSS));
        assert_eq!(window.cwnd, 20 * MSS);
        vegas.on_ack(&mut window, &ack(100, 20 * MSS));
        assert_eq!((window.cwnd, window.ssthresh), (17 * MSS, 17 * MSS));
        // by the minimum RTT, a window with two samples grows whatever they say, and one with
        // three shrinks
        let least = Config {
            rtt: Rtt::Min,
            ..config
        };
        for (samples, after) in [(2, 11), (3, 9)] {
            let mut vegas = Vegas::new(least);
            let mut window = Window {
                cwnd: 9 * MSS,
                ssthresh: 5 * MSS,
            };
            vegas.on_ack(&mut window, &ack(80, MSS));
            assert_eq!(window.cwnd, 10 * MSS);
            for _ in 0..samples {
                vegas.on_ack(&mut window, &ack(160, (10 * MSS).div_ceil(samples)));
            }
            assert_eq!(window.cwnd, after * MSS, "{samples}");
        }
    }
}
